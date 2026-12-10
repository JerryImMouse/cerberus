use std::{
    process::ExitStatus,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{Command, Inner, Rollback, UpdateOutcome, state::InternalState};
use crate::config::EventKind;

const BUSY_INSTALLING: &str = "a build is being installed; try again when it's done";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Desired {
    Running,
    Stopped,
    Shutdown,
}

pub(super) enum RunOutcome {
    Crashed {
        uptime: Duration,
        status: Option<ExitStatus>,
    },
    // clean exit (status 0) - restart without backoff or failure bump
    CleanExit {
        uptime: Duration,
    },
    HeartbeatLost {
        uptime: Duration,
    },
    StoppedByCommand,
    Restart,
    ForceRestart,
    Shutdown,
    SpawnFailed(String),
}

pub(super) async fn run(inner: Arc<Inner>, mut rx: mpsc::Receiver<Command>) {
    let key = inner.key.clone();
    tracing::info!(instance = %key, "supervisor started");
    let mut desired = if inner.server().autostart {
        Desired::Running
    } else {
        Desired::Stopped
    };
    let mut failures: u32 = 0;

    loop {
        match desired {
            Desired::Shutdown => break,
            Desired::Stopped => match rx.recv().await {
                Some(cmd) => {
                    if let Some(d) = inner.handle_idle_command(cmd).await {
                        desired = d;
                    }
                }
                None => break,
            },
            Desired::Running => {
                if let Some(d) = inner.run_and_recover(&mut failures, &mut rx).await {
                    desired = d;
                }
            }
        }
    }

    inner.set_state(InternalState::Stopped).await;
    tracing::info!(instance = %key, "supervisor stopped");
}

impl Inner {
    async fn run_and_recover(
        &self,
        failures: &mut u32,
        rx: &mut mpsc::Receiver<Command>,
    ) -> Option<Desired> {
        let key = &self.key;
        let outcome = match self.prepare_or_stop(rx).await {
            Ok(Some(stopped)) => return Some(stopped),
            Ok(None) => self.run_once(rx).await,
            Err(e) => RunOutcome::SpawnFailed(format!("cannot install a version: {e}")),
        };
        if let RunOutcome::SpawnFailed(reason) = &outcome {
            self.notify_failure(EventKind::StartFailed, reason.clone(), None);
        }
        // a server due to stop at the round end stays down however it went
        // down: an exit, a crash or a restart all end the round anyway
        if let Some(stop) = self.set_pending_stop(None)
            && !matches!(outcome, RunOutcome::Shutdown)
        {
            if !matches!(outcome, RunOutcome::StoppedByCommand) {
                tracing::info!(instance = %key, reason = %stop.reason.label(),
                    "went down with a stop pending; staying down");
            }
            self.set_state(InternalState::Stopped).await;
            return Some(Desired::Stopped);
        }
        match outcome {
            RunOutcome::Shutdown => Some(Desired::Shutdown),
            RunOutcome::StoppedByCommand => Some(Desired::Stopped),
            RunOutcome::Restart | RunOutcome::ForceRestart => {
                *failures = 0;
                None
            }
            RunOutcome::CleanExit { uptime } => {
                tracing::info!(instance = %key, uptime_secs = uptime.as_secs(), "clean exit, restarting");
                *failures = 0;
                None
            }
            RunOutcome::Crashed { .. }
            | RunOutcome::HeartbeatLost { .. }
            | RunOutcome::SpawnFailed(_)
                if self.auto_rollback().await =>
            {
                *failures = 0;
                None
            }
            RunOutcome::Crashed { uptime, status } => {
                let wait = self.next_backoff(failures, uptime);
                tracing::warn!(
                    instance = %key, uptime_secs = uptime.as_secs(),
                    failures, wait_secs = wait.as_secs(),
                    ?status, "instance down; backing off"
                );
                self.back_off(wait, *failures, rx).await
            }
            RunOutcome::HeartbeatLost { uptime } => {
                let wait = self.next_backoff(failures, uptime);
                tracing::error!(
                    instance = %key, uptime_secs = uptime.as_secs(),
                    failures, wait_secs = wait.as_secs(),
                    "heartbeat lost; force-restarting after backoff"
                );
                self.back_off(wait, *failures, rx).await
            }
            RunOutcome::SpawnFailed(reason) => {
                // nothing ran, so this never counts as a healthy run
                let wait = self.next_backoff(failures, Duration::ZERO);
                tracing::error!(
                    instance = %key, %reason, failures, wait_secs = wait.as_secs(),
                    "cannot start; retrying after backoff"
                );
                let retry_at = Instant::now() + wait;
                let failures = *failures;
                self.set_state(InternalState::Failed {
                    reason,
                    retry_at,
                    failures,
                })
                .await;
                self.wait_until(retry_at, rx).await
            }
        }
    }

    // installs what this start needs while still answering commands, so a
    // stop never waits for a download. Some(_) when a command ended it.
    async fn prepare_or_stop(
        &self,
        rx: &mut mpsc::Receiver<Command>,
    ) -> Result<Option<Desired>, String> {
        let cancel = CancellationToken::new();
        *self
            .install_cancel
            .lock()
            .expect("install cancel lock poisoned") = cancel.clone();
        let prepare = self.prepare();
        tokio::pin!(prepare);
        let mut stop = None;
        let mut replies = Vec::new();
        let mut rx_open = true;
        let prepared = loop {
            tokio::select! {
                res = &mut prepare => break res,
                cmd = rx.recv(), if rx_open => {
                    let wants = match cmd {
                        Some(cmd) => self.handle_installing_command(cmd, &mut replies).await,
                        None => {
                            rx_open = false;
                            Some(Desired::Shutdown)
                        }
                    };
                    if let Some(wants) = wants {
                        cancel.cancel();
                        if stop != Some(Desired::Shutdown) {
                            stop = Some(wants);
                        }
                    }
                }
            }
        };
        // a later idle `update` installs with a token nobody has cancelled
        *self
            .install_cancel
            .lock()
            .expect("install cancel lock poisoned") = CancellationToken::new();
        if let Some(stop) = stop {
            self.set_state(InternalState::Stopped).await;
            for reply in replies {
                let _ = reply.send(());
            }
            return Ok(Some(stop));
        }
        prepared.map(|()| None)
    }

    async fn prepare(&self) -> Result<(), String> {
        if self.pending_update.swap(false, Ordering::SeqCst)
            && let Err(e) = self.run_update().await
        {
            self.pending_update.store(true, Ordering::SeqCst);
            if !self.install_cancelled() {
                tracing::error!(instance = %self.key, error = %e, "queued update failed; retrying on next exit");
                let text = format!("{e}\nStarting the current build; retrying on the next exit.");
                self.notify(EventKind::UpdateFailed, text, None);
            }
        }
        self.ensure_version().await
    }

    // stop, kill and shutdown are answered once the install has wound down
    async fn handle_installing_command(
        &self,
        cmd: Command,
        replies: &mut Vec<oneshot::Sender<()>>,
    ) -> Option<Desired> {
        match cmd {
            Command::Stop(rtx) => {
                self.record_admin("stop").await;
                replies.push(rtx);
                Some(Desired::Stopped)
            }
            // no round is being played while a build installs
            Command::StopAtRoundEnd(_, rtx) => {
                self.record_admin("stop_at_round_end").await;
                replies.push(rtx);
                Some(Desired::Stopped)
            }
            Command::Kill(rtx) => {
                self.record_admin("kill").await;
                replies.push(rtx);
                Some(Desired::Stopped)
            }
            Command::Shutdown(rtx) => {
                self.record_admin("shutdown").await;
                replies.push(rtx);
                Some(Desired::Shutdown)
            }
            // it is about to start anyway
            Command::Start(rtx)
            | Command::Restart(_, rtx)
            | Command::RestartAtRoundEnd(_, rtx)
            | Command::ForceRestart(rtx) => {
                let _ = rtx.send(());
                None
            }
            Command::CancelRestart(rtx) | Command::CancelStop(rtx) => {
                let _ = rtx.send(false);
                None
            }
            Command::Update { rtx, .. } => {
                let _ = rtx.send(UpdateOutcome::Failed {
                    reason: BUSY_INSTALLING.into(),
                });
                None
            }
            Command::Rollback(rtx) => {
                let _ = rtx.send(Err::<Rollback, _>(BUSY_INSTALLING.into()));
                None
            }
        }
    }

    // idle = no process: stopped, backing off or waiting to retry a failed start
    pub(super) async fn handle_idle_command(&self, cmd: Command) -> Option<Desired> {
        match cmd {
            Command::Start(rtx) => {
                self.record_admin("start").await;
                let _ = rtx.send(());
                Some(Desired::Running)
            }
            Command::Stop(rtx) => {
                self.record_admin("stop").await;
                self.set_state(InternalState::Stopped).await;
                let _ = rtx.send(());
                Some(Desired::Stopped)
            }
            // no round is being played without a process
            Command::StopAtRoundEnd(_, rtx) => {
                self.record_admin("stop_at_round_end").await;
                self.set_state(InternalState::Stopped).await;
                let _ = rtx.send(());
                Some(Desired::Stopped)
            }
            Command::Kill(rtx) => {
                self.record_admin("kill").await;
                self.set_state(InternalState::Stopped).await;
                let _ = rtx.send(());
                Some(Desired::Stopped)
            }
            Command::Restart(_, rtx) => {
                self.record_admin("restart").await;
                let _ = rtx.send(());
                Some(Desired::Running)
            }
            Command::RestartAtRoundEnd(_, rtx) => {
                self.record_admin("restart_at_round_end").await;
                let _ = rtx.send(());
                Some(Desired::Running)
            }
            Command::CancelRestart(rtx) | Command::CancelStop(rtx) => {
                let _ = rtx.send(false);
                None
            }
            Command::ForceRestart(rtx) => {
                self.record_admin("force_restart").await;
                let _ = rtx.send(());
                Some(Desired::Running)
            }
            Command::Update { polled, rtx } => {
                if !polled {
                    self.record_admin("update").await;
                }
                let _ = rtx.send(self.update_stopped(polled).await);
                // an update never decides whether the server runs: a stopped
                // server stays stopped, a failed or backing-off one keeps retrying
                None
            }
            Command::Rollback(rtx) => {
                let rolled = match self.plan_rollback().await {
                    Ok(plan) => self.roll_back(plan, "operator").await,
                    Err(e) => Err(e),
                };
                let _ = rtx.send(rolled);
                // like an update, it never decides whether the server runs
                None
            }
            Command::Shutdown(rtx) => {
                self.record_admin("shutdown").await;
                let _ = rtx.send(());
                Some(Desired::Shutdown)
            }
        }
    }

    // bumps the failure count, starting over if the last run lasted long enough to count as healthy
    fn next_backoff(&self, failures: &mut u32, uptime: Duration) -> Duration {
        let cfg = self.server();
        if uptime >= Duration::from_secs(cfg.healthy_after_secs) {
            *failures = 0;
        }
        *failures = failures.saturating_add(1);
        backoff(cfg.restart_min_secs, cfg.restart_max_secs, *failures)
    }

    async fn back_off(
        &self,
        wait: Duration,
        failures: u32,
        rx: &mut mpsc::Receiver<Command>,
    ) -> Option<Desired> {
        let until = Instant::now() + wait;
        self.set_state(InternalState::Backoff { until, failures })
            .await;
        self.wait_until(until, rx).await
    }

    // handles commands until `until`. Only a command that changes the desired
    // state ends the wait early; anything else (an update check, a status
    // change that doesn't apply) leaves the remaining wait intact.
    async fn wait_until(
        &self,
        until: Instant,
        rx: &mut mpsc::Receiver<Command>,
    ) -> Option<Desired> {
        let deadline = tokio::time::Instant::from_std(until);
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => return None,
                cmd = rx.recv() => {
                    let Some(cmd) = cmd else {
                        return Some(Desired::Shutdown);
                    };
                    if let Some(d) = self.handle_idle_command(cmd).await {
                        return Some(d);
                    }
                }
            }
        }
    }
}

fn backoff(min_secs: u64, max_secs: u64, failures: u32) -> Duration {
    let exp = 1u64
        .checked_shl(failures.saturating_sub(1).min(20))
        .unwrap_or(u64::MAX);
    let secs = min_secs.saturating_mul(exp).min(max_secs.max(min_secs));
    Duration::from_secs(secs.max(1))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_ceiling() {
        let secs = |failures| backoff(2, 60, failures).as_secs();
        assert_eq!([1, 2, 3, 4, 5, 6, 7].map(secs), [2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(secs(u32::MAX), 60);
        // never zero, so a crash loop can't spin
        assert_eq!(backoff(0, 0, 1).as_secs(), 1);
    }
}
