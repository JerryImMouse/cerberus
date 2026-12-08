use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock},
    time::{Duration, Instant},
};

use serde::Serialize;
use sqlx::SqlitePool;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{Status, StopReason, Supervisor, SupervisorError};
use crate::{
    config::{SharedWatchdogConfig, WatchdogConfig},
    instances::{LogBus, SilenceRegistry, new_log_broadcaster},
    notify::Notifier,
};

pub struct Watchdog {
    supervisors: HashMap<String, Supervisor>,
    silenced: SilenceRegistry,
    // kept alive here so it outlives supervisors during shutdown
    #[allow(dead_code)]
    log_bus: LogBus,
    config_path: PathBuf,
    closing: CancellationToken,
    notifier: Notifier,
    // cancelled when the daemon should exit, as if it got SIGTERM
    exit: CancellationToken,
    drain: StdMutex<Option<Drain>>,
}

const DRAIN_CHECK: Duration = Duration::from_secs(1);

// a group stop at the end of the round: `stop --all --at-round-end`, or
// `shutdown --at-round-end`, which exits once every server is down
struct Drain {
    exit: bool,
    // None words the message per server, naming who is still playing
    reason: Option<String>,
    deadline: Option<Instant>,
    // servers this drain stopped or is stopping, started again on a called-off shutdown
    stopped: HashSet<String>,
    // key -> display name of the servers not down yet
    playing: Playing,
    // one stop request per server at a time; a busy supervisor answers late
    in_flight: HashMap<String, JoinHandle<()>>,
    cancel: CancellationToken,
}

type Playing = Arc<StdMutex<BTreeMap<String, String>>>;

const GROUP_LABEL: &str = "Shutting down for maintenance";

/// What players of a server stopped by a group stop see, given the names of
/// the servers still playing.
pub fn group_stop_message(still_playing: &[String]) -> String {
    match still_playing {
        [] => format!("{GROUP_LABEL}. We'll be back in a few minutes."),
        [one] => format!("{GROUP_LABEL}. We'll be back once the round is over on {one}."),
        [rest @ .., last] => format!(
            "{GROUP_LABEL}. We'll be back once the rounds are over on {} and {last}.",
            rest.join(", ")
        ),
    }
}

// waits for the stop requests already sent, so none lands after a cancel
async fn settle(mut drain: Drain) -> Drain {
    for (_, handle) in drain.in_flight.drain() {
        let _ = handle.await;
    }
    drain
}

fn group_reason(playing: Playing) -> StopReason {
    StopReason::Later {
        label: GROUP_LABEL.to_string(),
        text: Arc::new(move |key| {
            let mut playing = playing.lock().expect("drain list poisoned");
            // it's going down now; whoever stops after it no longer waits on it
            playing.remove(key);
            group_stop_message(&playing.values().cloned().collect::<Vec<_>>())
        }),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ReloadReport {
    pub applied: Vec<String>,
    pub added_ignored: Vec<String>,
    pub removed_ignored: Vec<String>,
    pub silenced: Vec<String>,
}

impl Watchdog {
    pub fn new(
        cfg: SharedWatchdogConfig,
        db: SqlitePool,
        admin_base_url: String,
        config_path: PathBuf,
    ) -> Self {
        let silenced: SilenceRegistry = Arc::new(StdRwLock::new(HashSet::new()));
        let log_bus: LogBus = Arc::new(StdRwLock::new(HashMap::new()));
        {
            let mut set = silenced.write().expect("silence registry poisoned");
            let mut buses = log_bus.write().expect("log bus poisoned");
            for (key, server) in &cfg.servers {
                if server.silent {
                    set.insert(key.clone());
                }
                buses.insert(key.clone(), new_log_broadcaster());
            }
        }

        let notifier = Notifier::new(&cfg.notifications);
        let supervisors = cfg
            .servers
            .iter()
            .map(|(key, server)| {
                let sup = Supervisor::spawn(
                    key.clone(),
                    Arc::new(server.clone()),
                    db.clone(),
                    admin_base_url.clone(),
                    silenced.clone(),
                    log_bus.clone(),
                    notifier.clone(),
                );
                (key.clone(), sup)
            })
            .collect();
        Self {
            supervisors,
            silenced,
            log_bus,
            config_path,
            closing: CancellationToken::new(),
            notifier,
            exit: CancellationToken::new(),
            drain: StdMutex::new(None),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Supervisor> {
        self.supervisors.get(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Supervisor)> {
        self.supervisors.iter()
    }

    /// Cancelled once shutdown starts, so endless responses like the log
    /// tail can end and let the API server stop.
    pub fn closing(&self) -> CancellationToken {
        self.closing.clone()
    }

    pub fn notifier(&self) -> &Notifier {
        &self.notifier
    }

    pub fn silenced_keys(&self) -> Vec<String> {
        self.silenced
            .read()
            .map(|s| {
                let mut v: Vec<String> = s.iter().cloned().collect();
                v.sort();
                v
            })
            .unwrap_or_default()
    }

    pub fn reload(&self) -> Result<ReloadReport, String> {
        let raw = std::fs::read_to_string(&self.config_path)
            .map_err(|e| format!("read {}: {e}", self.config_path.display()))?;
        let new_cfg: WatchdogConfig = toml::from_str(&raw).map_err(|e| e.to_string())?;
        new_cfg.validate()?;
        Ok(self.reload_from(&new_cfg))
    }

    pub fn reload_from(&self, new_cfg: &WatchdogConfig) -> ReloadReport {
        let mut applied = Vec::new();
        let mut added_ignored = Vec::new();
        let mut removed_ignored = Vec::new();

        for warning in new_cfg.warnings() {
            tracing::warn!("{warning}");
        }
        self.notifier.reload(&new_cfg.notifications);

        // config is source of truth for silence; runtime toggles are wiped by reload
        {
            let mut set = self.silenced.write().expect("silence registry poisoned");
            set.clear();
            for (key, server) in &new_cfg.servers {
                if server.silent {
                    set.insert(key.clone());
                }
            }
        }

        for (key, server) in &new_cfg.servers {
            match self.supervisors.get(key) {
                Some(sup) => {
                    sup.apply_config(server.clone());
                    applied.push(key.clone());
                }
                None => added_ignored.push(key.clone()),
            }
        }
        for key in self.supervisors.keys() {
            if !new_cfg.servers.contains_key(key) {
                removed_ignored.push(key.clone());
            }
        }

        applied.sort();
        added_ignored.sort();
        removed_ignored.sort();

        if !added_ignored.is_empty() {
            tracing::warn!(?added_ignored, "reload: new servers require daemon restart");
        }
        if !removed_ignored.is_empty() {
            tracing::warn!(
                ?removed_ignored,
                "reload: removed servers still running until daemon restart"
            );
        }
        tracing::info!(?applied, "reload applied");

        ReloadReport {
            applied,
            added_ignored,
            removed_ignored,
            silenced: self.silenced_keys(),
        }
    }

    /// Cancelled when an admin asked the daemon to exit.
    pub fn exit_requested(&self) -> CancellationToken {
        self.exit.clone()
    }

    /// Exits gracefully now, the way SIGTERM does.
    pub fn request_exit(&self) {
        self.exit.cancel();
    }

    /// Stops every server at the end of its round, then exits. See `stop_all_at_round_end`.
    pub fn shutdown_at_round_end(
        self: &Arc<Self>,
        reason: Option<String>,
        timeout: Option<Duration>,
    ) -> bool {
        self.start_drain(true, reason, timeout)
    }

    /// Stops every server at the end of its round and keeps them stopped.
    /// Servers that aren't running stop at once, and so do servers without
    /// `api.port`, whose round can't be watched. Without a reason, players
    /// are told which servers are still playing. Returns false if a group
    /// stop is already under way; that one goes on unchanged.
    pub fn stop_all_at_round_end(
        self: &Arc<Self>,
        reason: Option<String>,
        timeout: Option<Duration>,
    ) -> bool {
        self.start_drain(false, reason, timeout)
    }

    fn start_drain(
        self: &Arc<Self>,
        exit: bool,
        reason: Option<String>,
        timeout: Option<Duration>,
    ) -> bool {
        let cancel = CancellationToken::new();
        {
            let mut drain = self.drain.lock().expect("drain lock poisoned");
            if drain.is_some() {
                return false;
            }
            *drain = Some(Drain {
                exit,
                reason,
                deadline: timeout.map(|t| Instant::now() + t),
                stopped: HashSet::new(),
                playing: Arc::default(),
                in_flight: HashMap::new(),
                cancel: cancel.clone(),
            });
        }
        if exit {
            tracing::info!(?timeout, "shutting down at the end of every round");
        } else {
            tracing::info!(?timeout, "stopping every server at the end of its round");
        }
        let this = self.clone();
        tokio::spawn(async move { this.drain_loop(cancel).await });
        true
    }

    /// Calls off `shutdown_at_round_end`: pending stops are dropped and the
    /// servers it already stopped start again. False if none was under way.
    pub async fn cancel_shutdown(&self) -> bool {
        let Some(drain) = self.take_drain(true) else {
            return false;
        };
        tracing::info!("shutdown at the end of the round called off");
        let drain = settle(drain).await;
        for key in &drain.stopped {
            let Some(sup) = self.supervisors.get(key) else {
                continue;
            };
            let _ = sup.cancel_stop().await;
            if matches!(sup.status().await, Status::Stopped)
                && let Err(e) = sup.start().await
            {
                tracing::warn!(key = %key, error = %e, "restart after a called-off shutdown");
            }
        }
        true
    }

    /// Calls off `stop_all_at_round_end`: pending stops are dropped, and
    /// servers already stopped stay stopped. False if none was under way.
    pub async fn cancel_stop_all(&self) -> bool {
        let Some(drain) = self.take_drain(false) else {
            return false;
        };
        tracing::info!("stop at the end of the round called off");
        let drain = settle(drain).await;
        for key in &drain.stopped {
            if let Some(sup) = self.supervisors.get(key) {
                let _ = sup.cancel_stop().await;
            }
        }
        true
    }

    fn take_drain(&self, exit: bool) -> Option<Drain> {
        let mut drain = self.drain.lock().expect("drain lock poisoned");
        if drain.as_ref().is_some_and(|d| d.exit == exit) {
            let drain = drain.take()?;
            drain.cancel.cancel();
            return Some(drain);
        }
        None
    }

    // Asks every server that is still up to stop at the end of its round,
    // again on each pass, so one started or restarted meanwhile is caught
    // too, and ends once they're all stopped.
    async fn drain_loop(&self, cancel: CancellationToken) {
        loop {
            // the servers are being shut down anyway
            if self.closing.is_cancelled() {
                return;
            }
            let Some((exit, reason, deadline, playing)) = self
                .drain
                .lock()
                .expect("drain lock poisoned")
                .as_ref()
                .map(|d| (d.exit, d.reason.clone(), d.deadline, d.playing.clone()))
            else {
                return;
            };
            let mut all_stopped = true;
            for (key, sup) in &self.supervisors {
                if matches!(sup.status().await, Status::Stopped) {
                    playing.lock().expect("drain list poisoned").remove(key);
                    continue;
                }
                all_stopped = false;
                if sup.pending_stop().is_some() {
                    continue;
                }
                // under the lock a cancel takes, so it either sees this
                // request and waits for it, or this pass sees the cancel
                let mut drain = self.drain.lock().expect("drain lock poisoned");
                let Some(d) = drain.as_mut().filter(|d| !d.cancel.is_cancelled()) else {
                    return;
                };
                if d.in_flight.get(key).is_some_and(|h| !h.is_finished()) {
                    continue;
                }
                d.stopped.insert(key.clone());
                playing
                    .lock()
                    .expect("drain list poisoned")
                    .insert(key.clone(), sup.display_name());
                let reason = match &reason {
                    Some(r) => StopReason::Fixed(r.clone()),
                    None => group_reason(playing.clone()),
                };
                let timeout = deadline.map(|d| d.saturating_duration_since(Instant::now()));
                let sup = sup.clone();
                // a stop that is due at once takes up to its grace period
                let handle = tokio::spawn(async move {
                    match sup.stop_at_round_end_with(reason, timeout).await {
                        Err(SupervisorError::NoApiPort) => {
                            tracing::info!(key = %sup.key(),
                                "no api.port to watch the round; stopping now");
                            let _ = sup.stop().await;
                        }
                        Err(e) => tracing::warn!(key = %sup.key(), error = %e, "drain stop"),
                        Ok(()) => {}
                    }
                });
                d.in_flight.insert(key.clone(), handle);
            }
            if all_stopped {
                if exit {
                    tracing::info!("every server stopped; exiting");
                    self.exit.cancel();
                } else {
                    tracing::info!("every server stopped at the end of its round");
                    let mut drain = self.drain.lock().expect("drain lock poisoned");
                    if drain.as_ref().is_some_and(|d| !d.cancel.is_cancelled()) {
                        *drain = None;
                    }
                }
                return;
            }
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(DRAIN_CHECK) => {}
            }
        }
    }

    pub async fn shutdown_all(&self) {
        self.closing.cancel();
        let handles: Vec<JoinHandle<()>> = self
            .supervisors
            .values()
            .map(|s| {
                let s = s.clone();
                tokio::spawn(async move {
                    if let Err(e) = s.shutdown().await {
                        tracing::warn!(key = %s.key(), error = %e, "supervisor shutdown");
                    }
                })
            })
            .collect();
        for h in handles {
            let _ = h.await;
        }
    }
}

impl AsRef<Path> for Watchdog {
    fn as_ref(&self) -> &Path {
        &self.config_path
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn group_stop_message_names_who_is_still_playing() {
        let names = |n: &[&str]| n.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            group_stop_message(&[]),
            "Shutting down for maintenance. We'll be back in a few minutes."
        );
        assert_eq!(
            group_stop_message(&names(&["Main"])),
            "Shutting down for maintenance. We'll be back once the round is over on Main."
        );
        assert_eq!(
            group_stop_message(&names(&["Main", "Sandbox", "Dev"])),
            "Shutting down for maintenance. We'll be back once the rounds are over on \
             Main, Sandbox and Dev."
        );
    }

    #[test]
    fn the_last_server_to_stop_is_told_it_is_back_soon() {
        let playing: Playing = Arc::default();
        for (key, name) in [("main", "Main"), ("sandbox", "Sandbox")] {
            playing
                .lock()
                .unwrap()
                .insert(key.to_string(), name.to_string());
        }
        let reason = group_reason(playing.clone());
        assert_eq!(reason.label(), GROUP_LABEL);
        assert!(reason.text("main").ends_with("round is over on Sandbox."));
        assert!(reason.text("sandbox").ends_with("back in a few minutes."));
        assert!(playing.lock().unwrap().is_empty());
    }
}
