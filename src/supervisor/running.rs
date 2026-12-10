use std::{
    io,
    process::ExitStatus,
    time::{Duration, Instant},
};

use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use super::{
    Command, Inner, UpdateOutcome, alerts::human, run::RunOutcome, schedule, spec,
    state::InternalState,
};
use crate::{
    config::EventKind,
    db::incidents::Kind,
    instances::{InstanceHandle, OutputTail},
};

const SHUTDOWN_GRACE: Duration = Duration::from_secs(15);

const HEARTBEAT_CHECK: Duration = Duration::from_secs(5);

const SHUTDOWN_REASON: &str = "Watchdog shutting down";

const ROLLBACK_REASON: &str = "Rolling back to the previous build";

const SCHEDULED_REASON: &str = "Scheduled restart";

// a server up for less than this skips a scheduled restart: it just started anyway
const SCHEDULED_MIN_UPTIME: Duration = Duration::from_secs(60 * 60);

pub(super) struct Process {
    pub(super) started_at: Instant,
    pub(super) pid: u32,
    pub(super) tmpdir: Option<String>,
    // stopped not answering: a graceful stop would only wait for nothing
    pub(super) hung: bool,
    wait: JoinHandle<io::Result<ExitStatus>>,
    stop: CancellationToken,
    kill: CancellationToken,
    output: std::sync::Arc<OutputTail>,
}

impl Process {
    pub(super) fn last_output(&self) -> Option<String> {
        let lines = self.output.snapshot();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

impl Process {
    pub(super) async fn kill(&mut self) {
        self.kill.cancel();
        let _ = (&mut self.wait).await;
    }
}

impl Inner {
    pub(super) async fn run_once(&self, rx: &mut mpsc::Receiver<Command>) -> RunOutcome {
        self.set_state(InternalState::Starting).await;
        *self.last_ping.lock().await = None;

        let mut proc = match self.start().await {
            Ok(proc) => proc,
            Err(reason) => return RunOutcome::SpawnFailed(reason),
        };
        let _watching = self.watch_game();

        // snapshot heartbeat_timeout: a mid-run reload never shifts the goalposts on a running process
        let timeout_secs = self.server().heartbeat_timeout;
        let healthy_after = Duration::from_secs(self.server().healthy_after_secs);
        let mut ticker = tokio::time::interval(HEARTBEAT_CHECK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // wall clock, since the schedule is in local time; read live so a reload applies
        let mut last_tick = chrono::Local::now();

        loop {
            tokio::select! {
                biased;
                cmd = rx.recv() => {
                    let outcome = match cmd {
                        Some(cmd) => self.handle_running_command(cmd, &mut proc).await,
                        None => {
                            self.set_state(InternalState::Stopping).await;
                            self.graceful_or_kill(&mut proc, SHUTDOWN_REASON).await;
                            Some(RunOutcome::Shutdown)
                        }
                    };
                    if let Some(outcome) = outcome {
                        return outcome;
                    }
                }
                join = &mut proc.wait => return self.exited(join, &proc).await,
                _ = ticker.tick() => {
                    if proc.started_at.elapsed() >= healthy_after {
                        self.passed_probation();
                        self.notify_healthy(proc.started_at.elapsed());
                    }
                    let now = chrono::Local::now();
                    let cron = self.server().restart_schedule.as_deref().and_then(schedule::parse);
                    if cron.is_some_and(|c| schedule::due(&c, &last_tick, &now)) {
                        self.schedule_restart(proc.started_at.elapsed()).await;
                    }
                    last_tick = now;
                    if self.stop_if_due(&mut proc).await {
                        return RunOutcome::StoppedByCommand;
                    }
                    if self.restart_if_round_over(&mut proc).await {
                        return RunOutcome::Restart;
                    }
                    let since_ping = self.last_ping.lock().await.map(|t| t.elapsed());
                    if heartbeat_missed(timeout_secs, proc.started_at.elapsed(), since_ping) {
                        return self.hung(&mut proc, rx, timeout_secs).await;
                    }
                }
            }
        }
    }

    async fn start(&self) -> Result<Process, String> {
        let version = match self.current_version().await {
            Ok(Some(v)) => v,
            Ok(None) => return Err("no version installed".to_string()),
            Err(e) => return Err(format!("db error: {e}")),
        };

        let spec = self.build_spec(&version);
        let tmpdir = spec.env.get("TMPDIR").cloned();
        let token = spec.env.get(spec::TOKEN_ENV).cloned();
        let port = self.server().api.port;
        let handle = match self.provider.spawn(spec).await {
            Ok(h) => h,
            Err(e) => {
                let reason = e.to_string();
                self.record(Kind::SpawnFailed, Some(&reason)).await;
                return Err(reason);
            }
        };
        let started_at = Instant::now();
        let InstanceHandle {
            pid,
            wait,
            stop,
            kill,
            output,
            ..
        } = handle;
        self.set_state(InternalState::Running {
            pid,
            started_at,
            version: version.clone(),
            restart_at_round_end: None,
        })
        .await;
        *self
            .process_token
            .lock()
            .expect("process token lock poisoned") = token;
        *self
            .process_port
            .lock()
            .expect("process port lock poisoned") = port;
        self.record(Kind::Start, Some(&format!("pid={pid} version={version}")))
            .await;
        Ok(Process {
            started_at,
            pid,
            tmpdir,
            hung: false,
            wait,
            stop,
            kill,
            output,
        })
    }

    // None keeps the server running
    pub(super) async fn handle_running_command(
        &self,
        cmd: Command,
        proc: &mut Process,
    ) -> Option<RunOutcome> {
        match cmd {
            Command::Start(rtx) => {
                let _ = rtx.send(());
                None
            }
            Command::Stop(rtx) => {
                self.record_admin("stop").await;
                self.set_state(InternalState::Stopping).await;
                self.graceful_or_kill(proc, "Stop requested by operator")
                    .await;
                self.set_state(InternalState::Stopped).await;
                let _ = rtx.send(());
                Some(RunOutcome::StoppedByCommand)
            }
            Command::Kill(rtx) => {
                self.record_admin("kill").await;
                self.set_state(InternalState::Stopping).await;
                proc.kill().await;
                self.set_state(InternalState::Stopped).await;
                let _ = rtx.send(());
                Some(RunOutcome::StoppedByCommand)
            }
            Command::Restart(reason, rtx) => {
                self.record_admin("restart").await;
                self.set_state(InternalState::Stopping).await;
                self.graceful_or_kill(proc, &reason).await;
                let _ = rtx.send(());
                Some(RunOutcome::Restart)
            }
            Command::RestartAtRoundEnd(reason, rtx) => {
                self.record_admin("restart_at_round_end").await;
                self.set_restart_at_round_end(Some(reason)).await;
                let restarted = self.restart_if_round_over(proc).await;
                let _ = rtx.send(());
                restarted.then_some(RunOutcome::Restart)
            }
            Command::CancelRestart(rtx) => {
                let cancelled = self.set_restart_at_round_end(None).await.is_some();
                if cancelled {
                    self.record_admin("cancel_restart").await;
                }
                let _ = rtx.send(cancelled);
                None
            }
            Command::StopAtRoundEnd(stop, rtx) => {
                self.record_admin("stop_at_round_end").await;
                self.set_pending_stop(Some(stop));
                let stopped = self.stop_if_due(proc).await;
                let _ = rtx.send(());
                stopped.then_some(RunOutcome::StoppedByCommand)
            }
            Command::CancelStop(rtx) => {
                let cancelled = self.set_pending_stop(None).is_some();
                if cancelled {
                    self.record_admin("cancel_stop").await;
                }
                let _ = rtx.send(cancelled);
                None
            }
            Command::ForceRestart(rtx) => {
                self.record_admin("force_restart").await;
                self.set_state(InternalState::Stopping).await;
                proc.kill().await;
                let _ = rtx.send(());
                Some(RunOutcome::ForceRestart)
            }
            Command::Update { polled, rtx } => {
                // the server was already told; once is enough
                if polled
                    && self
                        .pending_update
                        .load(std::sync::atomic::Ordering::SeqCst)
                {
                    let _ = rtx.send(UpdateOutcome::NoUpdate);
                    return None;
                }
                if !polled {
                    self.record_admin("update").await;
                }
                let _ = rtx.send(self.update_running().await);
                None
            }
            Command::Rollback(rtx) => {
                let plan = match self.plan_rollback().await {
                    Ok(plan) => plan,
                    Err(e) => {
                        let _ = rtx.send(Err(e));
                        return None;
                    }
                };
                self.set_state(InternalState::Stopping).await;
                self.graceful_or_kill(proc, ROLLBACK_REASON).await;
                let _ = rtx.send(self.roll_back(plan, "operator").await);
                Some(RunOutcome::Restart)
            }
            Command::Shutdown(rtx) => {
                self.record_admin("shutdown").await;
                self.set_state(InternalState::Stopping).await;
                self.graceful_or_kill(proc, SHUTDOWN_REASON).await;
                let _ = rtx.send(());
                Some(RunOutcome::Shutdown)
            }
        }
    }

    // the process ended on its own; our own stop and kill paths never get here
    async fn exited(
        &self,
        join: Result<io::Result<ExitStatus>, tokio::task::JoinError>,
        proc: &Process,
    ) -> RunOutcome {
        let status = match join {
            Ok(Ok(s)) => Some(s),
            Ok(Err(e)) => {
                tracing::error!(instance = %self.key, error = %e, "instance io error");
                None
            }
            Err(e) => {
                tracing::error!(instance = %self.key, error = %e, "supervisor join error");
                None
            }
        };
        let uptime = proc.started_at.elapsed();
        let detail = match &status {
            Some(s) => format!("status={s} uptime_s={}", uptime.as_secs()),
            None => format!("io_error uptime_s={}", uptime.as_secs()),
        };
        if matches!(&status, Some(s) if s.success()) {
            self.record(Kind::CleanExit, Some(&detail)).await;
            RunOutcome::CleanExit { uptime }
        } else {
            let output = proc.last_output();
            self.record_with_output(Kind::Crashed, Some(&detail), output.as_deref())
                .await;
            let how = match &status {
                Some(s) => format!("Exited with {s}"),
                None => "Lost track of the process".to_string(),
            };
            let text = format!("{how} after {}.", human(uptime));
            self.notify_failure(EventKind::Crashed, text, output);
            RunOutcome::Crashed { uptime, status }
        }
    }

    // Ask the server to shut down over HTTP and SIGKILL it if it doesn't exit in
    // time. Without a working /shutdown (no api.port, or the call failed), send
    // SIGTERM instead: the instance provider waits its own grace period and only
    // then SIGKILLs.
    async fn graceful_or_kill(&self, proc: &mut Process, reason: &str) {
        if proc.hung {
            proc.kill().await;
            return;
        }
        if !self.send_shutdown_notification(reason).await {
            tracing::info!(instance = %self.key, "no graceful /shutdown; sending SIGTERM");
            proc.stop.cancel();
            let _ = (&mut proc.wait).await;
            return;
        }
        tokio::select! {
            _ = &mut proc.wait => {}
            _ = tokio::time::sleep(SHUTDOWN_GRACE) => {
                tracing::warn!(instance = %self.key, "graceful shutdown timed out; killing");
                proc.kill().await;
            }
        }
    }

    // carries out a pending stop once the round is over or its deadline passed
    async fn stop_if_due(&self, proc: &mut Process) -> bool {
        let Some(stop) = self.pending_stop() else {
            return false;
        };
        let late = stop.deadline.is_some_and(|d| Instant::now() >= d);
        if !late && !self.round_over().await {
            return false;
        }
        let reason = stop.reason.text(&self.key);
        if late {
            tracing::warn!(instance = %self.key, %reason,
                "round still going at the stop timeout; stopping now");
        } else {
            tracing::info!(instance = %self.key, %reason, "round over; stopping");
        }
        self.set_state(InternalState::Stopping).await;
        self.graceful_or_kill(proc, &reason).await;
        self.set_state(InternalState::Stopped).await;
        true
    }

    async fn restart_if_round_over(&self, proc: &mut Process) -> bool {
        let Some(reason) = self.pending_restart_at_round_end().await else {
            return false;
        };
        if !self.round_over().await {
            return false;
        }
        tracing::info!(instance = %self.key, %reason, "round over; restarting");
        self.set_state(InternalState::Stopping).await;
        self.graceful_or_kill(proc, &reason).await;
        true
    }

    async fn schedule_restart(&self, uptime: Duration) {
        if uptime < SCHEDULED_MIN_UPTIME {
            tracing::info!(instance = %self.key, uptime_s = uptime.as_secs(),
                "skipping the scheduled restart; the server started recently");
            return;
        }
        if self.pending_restart_at_round_end().await.is_some() {
            return; // already restarting at the end of this round
        }
        tracing::info!(instance = %self.key, "scheduled restart at the end of the round");
        self.record_admin("scheduled_restart").await;
        self.set_restart_at_round_end(Some(SCHEDULED_REASON.to_string()))
            .await;
    }

    async fn pending_restart_at_round_end(&self) -> Option<String> {
        match &*self.state.lock().await {
            InternalState::Running {
                restart_at_round_end,
                ..
            } => restart_at_round_end.clone(),
            _ => None,
        }
    }

    // returns the request it replaced
    async fn set_restart_at_round_end(&self, reason: Option<String>) -> Option<String> {
        match &mut *self.state.lock().await {
            InternalState::Running {
                restart_at_round_end,
                ..
            } => std::mem::replace(restart_at_round_end, reason),
            _ => None,
        }
    }
}

// a server that never pinged gets max(timeout, 30s) to boot first
fn heartbeat_missed(timeout_secs: u64, uptime: Duration, since_ping: Option<Duration>) -> bool {
    if timeout_secs == 0 {
        return false;
    }
    match since_ping {
        Some(t) => t >= Duration::from_secs(timeout_secs),
        None => uptime >= Duration::from_secs(timeout_secs.max(30)),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn heartbeat_rules() {
        let ago = Duration::from_secs;
        assert!(!heartbeat_missed(0, ago(1000), None));
        // booting: no ping yet, still inside the 30s floor
        assert!(!heartbeat_missed(10, ago(20), None));
        assert!(heartbeat_missed(10, ago(31), None));
        assert!(!heartbeat_missed(60, ago(45), None));
        assert!(!heartbeat_missed(10, ago(1000), Some(ago(5))));
        assert!(heartbeat_missed(10, ago(1000), Some(ago(11))));
        // a ping inside the boot window still counts against the plain timeout
        assert!(heartbeat_missed(10, ago(20), Some(ago(15))));
    }
}
