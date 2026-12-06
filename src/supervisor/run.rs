use std::{
    process::ExitStatus,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use tokio::sync::mpsc;

use super::{Command, Inner, state::InternalState};
use crate::config::EventKind;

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
        if self.pending_update.swap(false, Ordering::SeqCst) {
            self.set_state(InternalState::Updating).await;
            if let Err(e) = self.run_update().await {
                tracing::error!(instance = %key, error = %e, "queued update failed; retrying on next exit");
                self.pending_update.store(true, Ordering::SeqCst);
                let text = format!("{e}\nStarting the current build; retrying on the next exit.");
                self.notify(EventKind::UpdateFailed, text, None);
            }
        }
        let outcome = match self.ensure_version().await {
            Ok(()) => self.run_once(rx).await,
            Err(e) => RunOutcome::SpawnFailed(format!("cannot install a version: {e}")),
        };
        if let RunOutcome::SpawnFailed(reason) = &outcome {
            self.notify_failure(EventKind::StartFailed, reason.clone(), None);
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
            Command::CancelRestart(rtx) => {
                let _ = rtx.send(false);
                None
            }
            Command::ForceRestart(rtx) => {
                self.record_admin("force_restart").await;
                let _ = rtx.send(());
                Some(Desired::Running)
            }
            Command::Update(rtx) => {
                self.record_admin("update").await;
                let _ = rtx.send(self.update_stopped().await);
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
