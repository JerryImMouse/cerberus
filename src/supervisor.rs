//! one supervisor per server: spawns it, restarts on crash, honors admin commands.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{
        Arc, RwLock as StdRwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::{
    sync::{Mutex, broadcast, mpsc, oneshot},
    task::JoinHandle,
};

use crate::{
    config::{ServerConfig, SharedWatchdogConfig, UpdateType, WatchdogConfig},
    db::{self, incidents::Kind},
    instances::{
        InstanceHandle, InstanceProvider, InstanceSpec, LogBus, ProcessInstanceProvider,
        SilenceRegistry, new_log_broadcaster,
    },
    updates::{UpdateProvider, manifest::ManifestUpdateProvider},
};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum UpdateOutcome {
    NoUpdate,
    // running server was told to wind down; download runs on its next exit
    Notified { notification_sent: bool },
    // instance was stopped, download ran now
    Applied,
    Failed { reason: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Stopped,
    Starting,
    Running {
        pid: u32,
        version: String,
        uptime_secs: u64,
        last_ping_secs_ago: Option<u64>,
        restart_at_round_end: Option<String>,
    },
    Backoff {
        wait_secs: u64,
        failures: u32,
    },
    Stopping,
    Updating,
    // could not install or spawn; tried again after a backoff
    Failed {
        reason: String,
        retry_in_secs: u64,
        failures: u32,
    },
}

enum Command {
    Stop(oneshot::Sender<()>),
    Kill(oneshot::Sender<()>),
    Restart(String, oneshot::Sender<()>),
    // shuts down with the reason once the server is back in the lobby or empty
    RestartAtRoundEnd(String, oneshot::Sender<()>),
    CancelRestart(oneshot::Sender<bool>),
    ForceRestart(oneshot::Sender<()>),
    // never disturbs a running server, see handle_update_running
    Update(oneshot::Sender<UpdateOutcome>),
    Shutdown(oneshot::Sender<()>),
}

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
    tx: mpsc::Sender<Command>,
}

struct Inner {
    key: String,
    display_name: String,
    // swappable so reload picks up new values on the next spawn without
    // disturbing the running process
    server: StdRwLock<Arc<ServerConfig>>,
    state: Mutex<InternalState>,
    last_ping: Mutex<Option<Instant>>,
    db: SqlitePool,
    provider: Arc<dyn InstanceProvider>,
    updater: StdRwLock<Arc<dyn UpdateProvider>>,
    admin_base_url: String,
    silenced: SilenceRegistry,
    log_bus: LogBus,
    // set by `update` when a new version is found and drained on next exit
    pending_update: AtomicBool,
    // for POST /shutdown and /update on the game server
    game_client: reqwest::Client,
    // behind the *_total metrics; loaded from the db on first use
    totals: tokio::sync::OnceCell<Totals>,
}

#[derive(Default)]
struct Totals {
    starts: AtomicU64,
    crashes: AtomicU64,
    clean_exits: AtomicU64,
    heartbeat_lost: AtomicU64,
}

impl Totals {
    fn slot(&self, kind: Kind) -> Option<&AtomicU64> {
        match kind {
            Kind::Start => Some(&self.starts),
            Kind::Crashed => Some(&self.crashes),
            Kind::CleanExit => Some(&self.clean_exits),
            Kind::HeartbeatLost => Some(&self.heartbeat_lost),
            Kind::Admin | Kind::SpawnFailed => None,
        }
    }
}

enum InternalState {
    Stopped,
    Starting,
    Running {
        pid: u32,
        started_at: Instant,
        version: String,
        restart_at_round_end: Option<String>,
    },
    Backoff {
        until: Instant,
        failures: u32,
    },
    Stopping,
    Updating,
    Failed {
        reason: String,
        retry_at: Instant,
        failures: u32,
    },
}

impl Inner {
    fn server(&self) -> Arc<ServerConfig> {
        self.server
            .read()
            .expect("server config lock poisoned")
            .clone()
    }

    fn updater(&self) -> Arc<dyn UpdateProvider> {
        self.updater.read().expect("updater lock poisoned").clone()
    }

    // counts every kind in one query the first time; after that, record()
    // keeps the totals current without touching the db. A failed load is
    // retried on the next call.
    async fn totals(&self) -> Result<&Totals, db::DatabaseError> {
        self.totals
            .get_or_try_init(|| async {
                let counts = db::incidents::counts_by_kind(&self.db, &self.key).await?;
                let totals = Totals::default();
                for kind in [
                    Kind::Start,
                    Kind::Crashed,
                    Kind::CleanExit,
                    Kind::HeartbeatLost,
                ] {
                    let n = counts.get(kind.as_str()).copied().unwrap_or(0);
                    totals
                        .slot(kind)
                        .expect("tracked kind")
                        .store(n, Ordering::Relaxed);
                }
                Ok(totals)
            })
            .await
    }

    async fn record(&self, kind: Kind, detail: Option<&str>) {
        // load before inserting, so the new row isn't counted by the load and the bump
        let totals = self.totals().await;
        db::incidents::record(&self.db, &self.key, kind, detail).await;
        match totals {
            Ok(t) => {
                if let Some(slot) = t.slot(kind) {
                    slot.fetch_add(1, Ordering::Relaxed);
                }
            }
            // not loaded yet; the row is in the db, so the next load counts it
            Err(e) => {
                tracing::warn!(instance = %self.key, error = %e, "incident totals unavailable")
            }
        }
    }
}

fn build_updater(server: &ServerConfig) -> Arc<dyn UpdateProvider> {
    match &server.update.update_type {
        UpdateType::Manifest(m) => Arc::new(ManifestUpdateProvider::new(
            m.manifest_url.clone(),
            m.authentication.clone(),
        )),
    }
}

const RESTART_REASON: &str = "Restart requested by operator";

struct Providers {
    instance: Arc<dyn InstanceProvider>,
    update: Arc<dyn UpdateProvider>,
}

impl Supervisor {
    pub fn spawn(
        key: String,
        server: Arc<ServerConfig>,
        db: SqlitePool,
        admin_base_url: String,
        silenced: SilenceRegistry,
        log_bus: LogBus,
    ) -> Self {
        let providers = Providers {
            instance: Arc::new(ProcessInstanceProvider::new(
                silenced.clone(),
                log_bus.clone(),
            )),
            update: build_updater(&server),
        };
        Self::spawn_with(
            key,
            server,
            db,
            admin_base_url,
            silenced,
            log_bus,
            providers,
        )
    }

    fn spawn_with(
        key: String,
        server: Arc<ServerConfig>,
        db: SqlitePool,
        admin_base_url: String,
        silenced: SilenceRegistry,
        log_bus: LogBus,
        providers: Providers,
    ) -> Self {
        let game_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .build()
            .expect("build reqwest client");
        let inner = Arc::new(Inner {
            key: key.clone(),
            display_name: server.name.clone(),
            server: StdRwLock::new(server),
            state: Mutex::new(InternalState::Stopped),
            last_ping: Mutex::new(None),
            db,
            provider: providers.instance,
            updater: StdRwLock::new(providers.update),
            admin_base_url,
            silenced,
            log_bus,
            pending_update: AtomicBool::new(false),
            game_client,
            totals: tokio::sync::OnceCell::new(),
        });

        let (tx, rx) = mpsc::channel(16);
        let task_inner = inner.clone();
        tokio::spawn(run(task_inner, rx));

        Self { inner, tx }
    }

    pub fn key(&self) -> &str {
        &self.inner.key
    }
    pub fn display_name(&self) -> &str {
        &self.inner.display_name
    }
    pub fn api_token(&self) -> String {
        self.inner.server().api.token.clone()
    }
    pub fn db(&self) -> &SqlitePool {
        &self.inner.db
    }

    pub fn apply_config(&self, new: ServerConfig) {
        let new_arc = Arc::new(new);
        let updater = build_updater(&new_arc);
        *self
            .inner
            .server
            .write()
            .expect("server config lock poisoned") = new_arc;
        *self.inner.updater.write().expect("updater lock poisoned") = updater;
    }

    pub fn set_silent(&self, silent: bool) {
        let mut set = self
            .inner
            .silenced
            .write()
            .expect("silence registry poisoned");
        if silent {
            set.insert(self.inner.key.clone());
        } else {
            set.remove(&self.inner.key);
        }
    }

    pub fn subscribe_logs(&self) -> Option<broadcast::Receiver<String>> {
        let guard = self.inner.log_bus.read().ok()?;
        Some(guard.get(&self.inner.key)?.subscribe())
    }

    pub fn is_silent(&self) -> bool {
        self.inner
            .silenced
            .read()
            .map(|s| s.contains(&self.inner.key))
            .unwrap_or(false)
    }

    /// All-time count of `kind` for this instance, as shown by the *_total
    /// metrics. Only start, crashed, clean_exit and heartbeat_lost are kept;
    /// other kinds return None, as does a database error.
    pub async fn incident_total(&self, kind: Kind) -> Option<u64> {
        let totals = self.inner.totals().await.ok()?;
        Some(totals.slot(kind)?.load(Ordering::Relaxed))
    }

    pub async fn record_ping(&self) {
        *self.inner.last_ping.lock().await = Some(Instant::now());
    }

    pub async fn status(&self) -> Status {
        let state = self.inner.state.lock().await;
        let last_ping = *self.inner.last_ping.lock().await;
        snapshot(&state, last_ping)
    }

    pub async fn stop(&self) -> Result<(), SupervisorError> {
        self.send(Command::Stop).await
    }
    pub async fn kill(&self) -> Result<(), SupervisorError> {
        self.send(Command::Kill).await
    }
    pub async fn restart(&self, reason: Option<String>) -> Result<(), SupervisorError> {
        let reason = reason.unwrap_or_else(|| RESTART_REASON.to_string());
        self.send(|rtx| Command::Restart(reason, rtx)).await
    }
    pub async fn restart_at_round_end(
        &self,
        reason: Option<String>,
    ) -> Result<(), SupervisorError> {
        if self.inner.server().api.port.is_none() {
            return Err(SupervisorError::NoApiPort);
        }
        let reason = reason.unwrap_or_else(|| RESTART_REASON.to_string());
        self.send(|rtx| Command::RestartAtRoundEnd(reason, rtx))
            .await
    }
    pub async fn cancel_restart(&self) -> Result<bool, SupervisorError> {
        let (rtx, rrx) = oneshot::channel();
        self.tx
            .send(Command::CancelRestart(rtx))
            .await
            .map_err(|_| SupervisorError::TaskGone)?;
        rrx.await.map_err(|_| SupervisorError::TaskGone)
    }
    pub async fn force_restart(&self) -> Result<(), SupervisorError> {
        self.send(Command::ForceRestart).await
    }
    pub async fn shutdown(&self) -> Result<(), SupervisorError> {
        self.send(Command::Shutdown).await
    }

    pub async fn update(&self) -> Result<UpdateOutcome, SupervisorError> {
        let (rtx, rrx) = oneshot::channel();
        self.tx
            .send(Command::Update(rtx))
            .await
            .map_err(|_| SupervisorError::TaskGone)?;
        rrx.await.map_err(|_| SupervisorError::TaskGone)
    }

    async fn send<F>(&self, make: F) -> Result<(), SupervisorError>
    where
        F: FnOnce(oneshot::Sender<()>) -> Command,
    {
        let (rtx, rrx) = oneshot::channel();
        self.tx
            .send(make(rtx))
            .await
            .map_err(|_| SupervisorError::TaskGone)?;
        rrx.await.map_err(|_| SupervisorError::TaskGone)?;
        Ok(())
    }
}

fn snapshot(s: &InternalState, last_ping: Option<Instant>) -> Status {
    match s {
        InternalState::Stopped => Status::Stopped,
        InternalState::Starting => Status::Starting,
        InternalState::Running {
            pid,
            started_at,
            version,
            restart_at_round_end,
        } => Status::Running {
            pid: *pid,
            version: version.clone(),
            uptime_secs: started_at.elapsed().as_secs(),
            last_ping_secs_ago: last_ping.map(|t| t.elapsed().as_secs()),
            restart_at_round_end: restart_at_round_end.clone(),
        },
        InternalState::Backoff { until, failures } => Status::Backoff {
            wait_secs: until.saturating_duration_since(Instant::now()).as_secs(),
            failures: *failures,
        },
        InternalState::Stopping => Status::Stopping,
        InternalState::Updating => Status::Updating,
        InternalState::Failed {
            reason,
            retry_at,
            failures,
        } => Status::Failed {
            reason: reason.clone(),
            retry_in_secs: retry_at.saturating_duration_since(Instant::now()).as_secs(),
            failures: *failures,
        },
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("supervisor task is not running")]
    TaskGone,
    #[error("api.port is not set, so the round cannot be watched")]
    NoApiPort,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Desired {
    Running,
    Stopped,
    Shutdown,
}

enum RunOutcome {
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

async fn run(inner: Arc<Inner>, mut rx: mpsc::Receiver<Command>) {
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
                    if let Some(d) = apply_command_while_stopped(&inner, cmd).await {
                        desired = d;
                    }
                }
                None => break,
            },
            Desired::Running => {
                if inner.pending_update.swap(false, Ordering::SeqCst) {
                    set_state(&inner, InternalState::Updating).await;
                    if let Err(e) = run_update(&inner).await {
                        tracing::error!(instance = %key, error = %e, "queued update failed");
                    }
                }
                let outcome = match ensure_version(&inner).await {
                    Ok(()) => run_once(&inner, &mut rx).await,
                    Err(e) => RunOutcome::SpawnFailed(format!("cannot install a version: {e}")),
                };
                match outcome {
                    RunOutcome::Shutdown => desired = Desired::Shutdown,
                    RunOutcome::StoppedByCommand => desired = Desired::Stopped,
                    RunOutcome::Restart | RunOutcome::ForceRestart => failures = 0,
                    RunOutcome::CleanExit { uptime } => {
                        tracing::info!(instance = %key, uptime_secs = uptime.as_secs(), "clean exit, restarting");
                        failures = 0;
                    }
                    RunOutcome::Crashed { uptime, status } => {
                        let wait = next_backoff(&inner, &mut failures, uptime);
                        tracing::warn!(
                            instance = %key, uptime_secs = uptime.as_secs(),
                            failures, wait_secs = wait.as_secs(),
                            ?status, "instance down; backing off"
                        );
                        if let Some(d) = back_off(&inner, wait, failures, &mut rx).await {
                            desired = d;
                        }
                    }
                    RunOutcome::HeartbeatLost { uptime } => {
                        let wait = next_backoff(&inner, &mut failures, uptime);
                        tracing::error!(
                            instance = %key, uptime_secs = uptime.as_secs(),
                            failures, wait_secs = wait.as_secs(),
                            "heartbeat lost; force-restarting after backoff"
                        );
                        if let Some(d) = back_off(&inner, wait, failures, &mut rx).await {
                            desired = d;
                        }
                    }
                    RunOutcome::SpawnFailed(reason) => {
                        // nothing ran, so this never counts as a healthy run
                        let wait = next_backoff(&inner, &mut failures, Duration::ZERO);
                        tracing::error!(
                            instance = %key, %reason, failures, wait_secs = wait.as_secs(),
                            "cannot start; retrying after backoff"
                        );
                        let retry_at = Instant::now() + wait;
                        set_state(
                            &inner,
                            InternalState::Failed {
                                reason,
                                retry_at,
                                failures,
                            },
                        )
                        .await;
                        if let Some(d) = wait_until(&inner, retry_at, &mut rx).await {
                            desired = d;
                        }
                    }
                }
            }
        }
    }

    set_state(&inner, InternalState::Stopped).await;
    tracing::info!(instance = %key, "supervisor stopped");
}

async fn apply_command_while_stopped(inner: &Arc<Inner>, cmd: Command) -> Option<Desired> {
    match cmd {
        Command::Stop(rtx) => {
            record_admin(inner, "stop").await;
            set_state(inner, InternalState::Stopped).await;
            let _ = rtx.send(());
            Some(Desired::Stopped)
        }
        Command::Kill(rtx) => {
            record_admin(inner, "kill").await;
            set_state(inner, InternalState::Stopped).await;
            let _ = rtx.send(());
            Some(Desired::Stopped)
        }
        Command::Restart(_, rtx) => {
            record_admin(inner, "restart").await;
            let _ = rtx.send(());
            Some(Desired::Running)
        }
        Command::RestartAtRoundEnd(_, rtx) => {
            record_admin(inner, "restart_at_round_end").await;
            let _ = rtx.send(());
            Some(Desired::Running)
        }
        Command::CancelRestart(rtx) => {
            let _ = rtx.send(false);
            None
        }
        Command::ForceRestart(rtx) => {
            record_admin(inner, "force_restart").await;
            let _ = rtx.send(());
            Some(Desired::Running)
        }
        Command::Update(rtx) => {
            record_admin(inner, "update").await;
            let outcome = handle_update_stopped(inner).await;
            let _ = rtx.send(outcome);
            // an update never decides whether the server runs: a stopped
            // server stays stopped, a failed or backing-off one keeps retrying
            None
        }
        Command::Shutdown(rtx) => {
            record_admin(inner, "shutdown").await;
            let _ = rtx.send(());
            Some(Desired::Shutdown)
        }
    }
}

async fn record_admin(inner: &Arc<Inner>, action: &str) {
    inner.record(Kind::Admin, Some(action)).await;
}

// how long we let the server exit cleanly after POST /shutdown before SIGKILL
const SHUTDOWN_GRACE: Duration = Duration::from_secs(15);

// Ask the server to shut down over HTTP and SIGKILL it if it doesn't exit in
// time. Without a working /shutdown (no api.port, or the call failed), send
// SIGTERM instead: the instance provider waits its own grace period and only
// then SIGKILLs.
async fn graceful_or_kill(
    inner: &Arc<Inner>,
    wait: &mut std::pin::Pin<&mut tokio::task::JoinHandle<std::io::Result<ExitStatus>>>,
    stop: &tokio_util::sync::CancellationToken,
    kill: &tokio_util::sync::CancellationToken,
    reason: &str,
) {
    if !send_shutdown_notification(inner, reason).await {
        tracing::info!(instance = %inner.key, "no graceful /shutdown; sending SIGTERM");
        stop.cancel();
        let _ = wait.as_mut().await;
        return;
    }
    tokio::select! {
        _ = wait.as_mut() => {}
        _ = tokio::time::sleep(SHUTDOWN_GRACE) => {
            tracing::warn!(instance = %inner.key, "graceful shutdown timed out; killing");
            kill.cancel();
            let _ = wait.as_mut().await;
        }
    }
}

async fn handle_update_running(inner: &Arc<Inner>) -> UpdateOutcome {
    let current = match current_version(inner).await {
        Ok(v) => v,
        Err(e) => return UpdateOutcome::Failed { reason: e },
    };
    match inner.updater().check_for_updates(current).await {
        Ok(true) => {}
        Ok(false) => return UpdateOutcome::NoUpdate,
        Err(e) => return update_check_failed(inner, e),
    }
    inner.pending_update.store(true, Ordering::SeqCst);
    let sent = send_update_notification(inner).await;
    UpdateOutcome::Notified {
        notification_sent: sent,
    }
}

async fn handle_update_stopped(inner: &Arc<Inner>) -> UpdateOutcome {
    let current = match current_version(inner).await {
        Ok(v) => v,
        Err(e) => return UpdateOutcome::Failed { reason: e },
    };
    match inner.updater().check_for_updates(current).await {
        Ok(true) => {}
        Ok(false) => return UpdateOutcome::NoUpdate,
        Err(e) => return update_check_failed(inner, e),
    }
    let prev = std::mem::replace(&mut *inner.state.lock().await, InternalState::Updating);
    let outcome = match run_update(inner).await {
        Ok(true) => UpdateOutcome::Applied,
        // the manifest changed between the check and the download
        Ok(false) => UpdateOutcome::NoUpdate,
        Err(e) => {
            tracing::error!(instance = %inner.key, error = %e, "update failed");
            UpdateOutcome::Failed { reason: e }
        }
    };
    // leave Updating; the caller decides whether the server comes back up
    set_state(inner, prev).await;
    outcome
}

fn update_check_failed(inner: &Arc<Inner>, e: crate::updates::UpdateError) -> UpdateOutcome {
    tracing::error!(instance = %inner.key, error = %e, "update check failed");
    UpdateOutcome::Failed {
        reason: format!("update check failed: {e}"),
    }
}

// header name and PascalCase body field are what ss14 expects
async fn send_shutdown_notification(inner: &Arc<Inner>, reason: &str) -> bool {
    let cfg = inner.server();
    let Some(port) = cfg.api.port else {
        tracing::debug!(instance = %inner.key, "no api.port; skipping graceful /shutdown");
        return false;
    };
    let url = format!("http://127.0.0.1:{port}/shutdown");
    let body = serde_json::json!({ "Reason": reason });
    match inner
        .game_client
        .post(&url)
        .header("WatchdogToken", cfg.api.token.clone())
        .json(&body)
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => true,
        Ok(res) => {
            tracing::warn!(instance = %inner.key, status = %res.status(), "server rejected /shutdown");
            false
        }
        Err(e) => {
            tracing::debug!(instance = %inner.key, error = %e, "/shutdown POST failed");
            false
        }
    }
}

async fn send_update_notification(inner: &Arc<Inner>) -> bool {
    let cfg = inner.server();
    let Some(port) = cfg.api.port else {
        tracing::debug!(instance = %inner.key, "no api.port; skipping /update notification");
        return false;
    };
    let url = format!("http://127.0.0.1:{port}/update");
    match inner
        .game_client
        .post(&url)
        .header("WatchdogToken", cfg.api.token.clone())
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => true,
        Ok(res) => {
            tracing::warn!(instance = %inner.key, status = %res.status(), "server rejected /update");
            false
        }
        Err(e) => {
            tracing::debug!(instance = %inner.key, error = %e, "/update POST failed");
            false
        }
    }
}

// bumps the failure count, starting over if the last run lasted long enough to count as healthy
fn next_backoff(inner: &Arc<Inner>, failures: &mut u32, uptime: Duration) -> Duration {
    let cfg = inner.server();
    if uptime >= Duration::from_secs(cfg.healthy_after_secs) {
        *failures = 0;
    }
    *failures = failures.saturating_add(1);
    backoff(cfg.restart_min_secs, cfg.restart_max_secs, *failures)
}

async fn back_off(
    inner: &Arc<Inner>,
    wait: Duration,
    failures: u32,
    rx: &mut mpsc::Receiver<Command>,
) -> Option<Desired> {
    let until = Instant::now() + wait;
    set_state(inner, InternalState::Backoff { until, failures }).await;
    wait_until(inner, until, rx).await
}

// handles commands until `until`. Only a command that changes the desired
// state ends the wait early; anything else (an update check, a status
// change that doesn't apply) leaves the remaining wait intact.
async fn wait_until(
    inner: &Arc<Inner>,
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
                if let Some(d) = apply_command_while_stopped(inner, cmd).await {
                    return Some(d);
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

async fn run_once(inner: &Arc<Inner>, rx: &mut mpsc::Receiver<Command>) -> RunOutcome {
    set_state(inner, InternalState::Starting).await;
    *inner.last_ping.lock().await = None;

    let version = match current_version(inner).await {
        Ok(Some(v)) => v,
        Ok(None) => return RunOutcome::SpawnFailed("no version installed".to_string()),
        Err(e) => return RunOutcome::SpawnFailed(format!("db error: {e}")),
    };

    let spec = build_spec(inner, &version);
    let handle = match inner.provider.spawn(spec).await {
        Ok(h) => h,
        Err(e) => {
            let reason = e.to_string();
            inner.record(Kind::SpawnFailed, Some(&reason)).await;
            return RunOutcome::SpawnFailed(reason);
        }
    };
    let started_at = Instant::now();
    let pid = handle.pid;
    set_state(
        inner,
        InternalState::Running {
            pid,
            started_at,
            version: version.clone(),
            restart_at_round_end: None,
        },
    )
    .await;
    inner
        .record(Kind::Start, Some(&format!("pid={pid} version={version}")))
        .await;

    // snapshot heartbeat_timeout: a mid-run reload never shifts the goalposts on a running process
    let timeout_secs = inner.server().heartbeat_timeout;
    let mut ticker = tokio::time::interval(Duration::from_secs(5));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let InstanceHandle {
        wait, stop, kill, ..
    } = handle;
    tokio::pin!(wait);

    loop {
        tokio::select! {
            biased;
            cmd = rx.recv() => {
                let Some(cmd) = cmd else {
                    set_state(inner, InternalState::Stopping).await;
                    graceful_or_kill(inner, &mut wait, &stop, &kill, "Watchdog shutting down").await;
                    return RunOutcome::Shutdown;
                };
                match cmd {
                    Command::Stop(rtx) => {
                        record_admin(inner, "stop").await;
                        set_state(inner, InternalState::Stopping).await;
                        graceful_or_kill(inner, &mut wait, &stop, &kill, "Stop requested by operator").await;
                        set_state(inner, InternalState::Stopped).await;
                        let _ = rtx.send(());
                        return RunOutcome::StoppedByCommand;
                    }
                    Command::Kill(rtx) => {
                        record_admin(inner, "kill").await;
                        set_state(inner, InternalState::Stopping).await;
                        kill.cancel();
                        let _ = (&mut wait).await;
                        set_state(inner, InternalState::Stopped).await;
                        let _ = rtx.send(());
                        return RunOutcome::StoppedByCommand;
                    }
                    Command::Restart(reason, rtx) => {
                        record_admin(inner, "restart").await;
                        set_state(inner, InternalState::Stopping).await;
                        graceful_or_kill(inner, &mut wait, &stop, &kill, &reason).await;
                        let _ = rtx.send(());
                        return RunOutcome::Restart;
                    }
                    Command::RestartAtRoundEnd(reason, rtx) => {
                        record_admin(inner, "restart_at_round_end").await;
                        set_restart_at_round_end(inner, Some(reason)).await;
                        let restarted = restart_if_round_over(inner, &mut wait, &stop, &kill).await;
                        let _ = rtx.send(());
                        if restarted {
                            return RunOutcome::Restart;
                        }
                        continue;
                    }
                    Command::CancelRestart(rtx) => {
                        let cancelled = set_restart_at_round_end(inner, None).await.is_some();
                        if cancelled {
                            record_admin(inner, "cancel_restart").await;
                        }
                        let _ = rtx.send(cancelled);
                        continue;
                    }
                    Command::ForceRestart(rtx) => {
                        record_admin(inner, "force_restart").await;
                        set_state(inner, InternalState::Stopping).await;
                        kill.cancel();
                        let _ = (&mut wait).await;
                        let _ = rtx.send(());
                        return RunOutcome::ForceRestart;
                    }
                    Command::Update(rtx) => {
                        record_admin(inner, "update").await;
                        let outcome = handle_update_running(inner).await;
                        let _ = rtx.send(outcome);
                        continue;
                    }
                    Command::Shutdown(rtx) => {
                        record_admin(inner, "shutdown").await;
                        set_state(inner, InternalState::Stopping).await;
                        graceful_or_kill(inner, &mut wait, &stop, &kill, "Watchdog shutting down").await;
                        let _ = rtx.send(());
                        return RunOutcome::Shutdown;
                    }
                }
            }
            join = &mut wait => {
                let status = match join {
                    Ok(Ok(s)) => Some(s),
                    Ok(Err(e)) => {
                        tracing::error!(instance = %inner.key, error = %e, "instance io error");
                        None
                    }
                    Err(e) => {
                        tracing::error!(instance = %inner.key, error = %e, "supervisor join error");
                        None
                    }
                };
                let uptime = started_at.elapsed();
                let clean = matches!(&status, Some(s) if s.success());
                let detail = match &status {
                    Some(s) => format!("status={s} uptime_s={}", uptime.as_secs()),
                    None => format!("io_error uptime_s={}", uptime.as_secs()),
                };
                let kind = if clean { Kind::CleanExit } else { Kind::Crashed };
                inner.record(kind, Some(&detail)).await;
                if clean {
                    return RunOutcome::CleanExit { uptime };
                }
                return RunOutcome::Crashed { uptime, status };
            }
            _ = ticker.tick() => {
                if restart_if_round_over(inner, &mut wait, &stop, &kill).await {
                    return RunOutcome::Restart;
                }
                if timeout_secs == 0 { continue; }
                let last = *inner.last_ping.lock().await;
                // give the process a chance to boot before demanding a heartbeat
                let boot_grace = Duration::from_secs(timeout_secs.max(30));
                if started_at.elapsed() < boot_grace && last.is_none() {
                    continue;
                }
                let missed = match last {
                    Some(t) => t.elapsed() >= Duration::from_secs(timeout_secs),
                    None => started_at.elapsed() >= boot_grace,
                };
                if missed {
                    let uptime = started_at.elapsed();
                    inner.record(Kind::HeartbeatLost, Some(&format!("uptime_s={}", uptime.as_secs()))).await;
                    set_state(inner, InternalState::Stopping).await;
                    kill.cancel();
                    let _ = (&mut wait).await;
                    return RunOutcome::HeartbeatLost { uptime };
                }
            }
        }
    }
}

async fn restart_if_round_over(
    inner: &Arc<Inner>,
    wait: &mut std::pin::Pin<&mut tokio::task::JoinHandle<std::io::Result<ExitStatus>>>,
    stop: &tokio_util::sync::CancellationToken,
    kill: &tokio_util::sync::CancellationToken,
) -> bool {
    let Some(reason) = pending_restart_at_round_end(inner).await else {
        return false;
    };
    if !round_over(inner).await {
        return false;
    }
    tracing::info!(instance = %inner.key, %reason, "round over; restarting");
    set_state(inner, InternalState::Stopping).await;
    graceful_or_kill(inner, wait, stop, kill, &reason).await;
    true
}

async fn pending_restart_at_round_end(inner: &Arc<Inner>) -> Option<String> {
    match &*inner.state.lock().await {
        InternalState::Running {
            restart_at_round_end,
            ..
        } => restart_at_round_end.clone(),
        _ => None,
    }
}

// returns the request it replaced
async fn set_restart_at_round_end(inner: &Arc<Inner>, reason: Option<String>) -> Option<String> {
    match &mut *inner.state.lock().await {
        InternalState::Running {
            restart_at_round_end,
            ..
        } => std::mem::replace(restart_at_round_end, reason),
        _ => None,
    }
}

async fn round_over(inner: &Arc<Inner>) -> bool {
    let Some(port) = inner.server().api.port else {
        return false;
    };
    match fetch_game_status(&inner.game_client, port).await {
        Ok(status) => status.round_over(),
        Err(e) => {
            tracing::debug!(instance = %inner.key, error = %e, "/status poll failed");
            false
        }
    }
}

#[derive(Deserialize)]
struct GameStatus {
    players: u64,
    run_level: u64,
}

impl GameStatus {
    // run_level 0 is the pre-round lobby
    fn round_over(&self) -> bool {
        self.run_level == 0 || self.players == 0
    }
}

async fn fetch_game_status(
    client: &reqwest::Client,
    port: u16,
) -> Result<GameStatus, reqwest::Error> {
    client
        .get(format!("http://127.0.0.1:{port}/status"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
}

async fn set_state(inner: &Arc<Inner>, s: InternalState) {
    *inner.state.lock().await = s;
}

async fn current_version(inner: &Arc<Inner>) -> Result<Option<String>, String> {
    match db::server::find_by_key(&inner.db, &inner.key).await {
        Ok(row) => Ok(row.and_then(|s| s.version)),
        Err(e) => Err(e.to_string()),
    }
}

async fn ensure_version(inner: &Arc<Inner>) -> Result<(), String> {
    match current_version(inner).await? {
        Some(_) => Ok(()),
        None => run_update(inner).await.map(|_| ()),
    }
}

// Ok(true) when a new version was installed, Ok(false) when already current
async fn run_update(inner: &Arc<Inner>) -> Result<bool, String> {
    let current = current_version(inner).await?;
    // the provider creates the instance dir along with its staging dir
    let path = instance_bin_dir(&inner.key);
    let installed = inner
        .updater()
        .run_update(current.clone(), path)
        .await
        .map_err(|e| e.to_string())?;
    let Some(new_version) = installed else {
        return match current {
            Some(_) => Ok(false),
            None => Err("no version installed and the manifest has no builds".to_string()),
        };
    };
    let db = &inner.db;
    let res = if current.is_some() {
        db::server::update_version(db, &inner.key, &new_version).await
    } else {
        db::server::create(db, &inner.key, &new_version)
            .await
            .map(|_| ())
    };
    res.map_err(|e| e.to_string())?;
    Ok(true)
}

fn build_spec(inner: &Arc<Inner>, version: &str) -> InstanceSpec {
    let cfg = inner.server();
    // watchdog.token is sensitive so goes via env (ROBUST_CVAR_ maps __ -> .);
    // key and baseUrl are safe on the command line
    let mut env: HashMap<String, String> = HashMap::new();
    env.insert(
        "ROBUST_CVAR_watchdog__token".to_string(),
        cfg.api.token.clone(),
    );
    for (k, v) in &cfg.environment {
        env.insert(k.clone(), v.clone());
    }

    let mut args: Vec<String> = vec![
        "--cvar".into(),
        format!("watchdog.key={}", inner.key),
        "--cvar".into(),
        format!("watchdog.baseUrl={}", inner.admin_base_url),
        "--config-file".into(),
        "config.toml".into(),
        "--data-dir".into(),
        "data".into(),
    ];
    args.extend(cfg.arguments.iter().cloned());

    let program = PathBuf::from(cfg.run_command.as_deref().unwrap_or("bin/Robust.Server"));

    InstanceSpec {
        id: inner.key.clone(),
        version: version.to_string(),
        cwd: instance_dir(&inner.key),
        program,
        args,
        env,
        cpus: cfg.cpus.clone(),
    }
}

pub const INSTANCE_ROOT: &str = "./instances";

pub fn instance_bin_dir(key: &str) -> PathBuf {
    instance_dir(key).join("bin")
}

pub fn instance_dir(key: &str) -> PathBuf {
    PathBuf::from(INSTANCE_ROOT).join(key)
}

pub struct Watchdog {
    supervisors: HashMap<String, Supervisor>,
    silenced: SilenceRegistry,
    // kept alive here so it outlives supervisors during shutdown
    #[allow(dead_code)]
    log_bus: LogBus,
    config_path: PathBuf,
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

        let mut supervisors = HashMap::new();
        for (key, server) in &cfg.servers {
            let sup = Supervisor::spawn(
                key.clone(),
                Arc::new(clone_server_cfg(server)),
                db.clone(),
                admin_base_url.clone(),
                silenced.clone(),
                log_bus.clone(),
            );
            supervisors.insert(key.clone(), sup);
        }
        Self {
            supervisors,
            silenced,
            log_bus,
            config_path,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Supervisor> {
        self.supervisors.get(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Supervisor)> {
        self.supervisors.iter()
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
        Ok(self.reload_from(&new_cfg))
    }

    pub fn reload_from(&self, new_cfg: &WatchdogConfig) -> ReloadReport {
        let mut applied = Vec::new();
        let mut added_ignored = Vec::new();
        let mut removed_ignored = Vec::new();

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
                    sup.apply_config(clone_server_cfg(server));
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

    pub async fn shutdown_all(&self) {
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

// ServerConfig lacks Clone because of nested non-Clone fields, so we do it by hand
fn clone_server_cfg(s: &ServerConfig) -> ServerConfig {
    use crate::config::{ApiConfig, ManifestUpdateConfig, UpdateConfig, UpdateType};
    ServerConfig {
        name: s.name.clone(),
        api: ApiConfig {
            token: s.api.token.clone(),
            port: s.api.port,
        },
        update: UpdateConfig {
            update_type: match &s.update.update_type {
                UpdateType::Manifest(m) => UpdateType::Manifest(ManifestUpdateConfig {
                    manifest_url: m.manifest_url.clone(),
                    authentication: m.authentication.clone(),
                }),
            },
        },
        run_command: s.run_command.clone(),
        arguments: s.arguments.clone(),
        environment: s.environment.clone(),
        cpus: s.cpus.clone(),
        heartbeat_timeout: s.heartbeat_timeout,
        restart_min_secs: s.restart_min_secs,
        restart_max_secs: s.restart_max_secs,
        healthy_after_secs: s.healthy_after_secs,
        silent: s.silent,
        autostart: s.autostart,
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use tokio::time::sleep;

    #[test]
    fn round_over_in_lobby_or_when_empty() {
        let over = |players, run_level| GameStatus { players, run_level }.round_over();
        assert!(over(30, 0));
        assert!(over(0, 1));
        assert!(over(0, 2));
        assert!(!over(30, 1));
        assert!(!over(30, 2));
    }

    #[tokio::test]
    async fn reads_game_status() {
        let client = reqwest::Client::new();
        let in_round = stub_game_server(r#"{"name":"x","players":12,"run_level":1}"#).await;
        assert!(
            !fetch_game_status(&client, in_round)
                .await
                .unwrap()
                .round_over()
        );
        let lobby = stub_game_server(r#"{"name":"x","players":12,"run_level":0}"#).await;
        assert!(
            fetch_game_status(&client, lobby)
                .await
                .unwrap()
                .round_over()
        );
        let garbage = stub_game_server("not json").await;
        assert!(fetch_game_status(&client, garbage).await.is_err());
    }

    #[cfg(unix)]
    mod harness {
        use std::{
            os::unix::process::ExitStatusExt,
            sync::{
                Mutex as StdMutex,
                atomic::{AtomicUsize, Ordering},
            },
        };

        use super::*;
        use crate::{
            instances::IResult,
            updates::{UResult, UpdateError},
        };

        // a process that runs until it is stopped, killed or crashed
        #[derive(Default)]
        pub struct FakeInstances {
            pub spawns: AtomicUsize,
            pub broken: AtomicBool,
            // how each process ended: "sigterm", "sigkill" or "crash"
            pub ended_by: Arc<StdMutex<Vec<&'static str>>>,
            crash: StdMutex<Option<tokio_util::sync::CancellationToken>>,
        }

        impl FakeInstances {
            // makes the running process exit with status 1
            pub fn crash(&self) {
                self.crash
                    .lock()
                    .unwrap()
                    .take()
                    .expect("nothing running")
                    .cancel();
            }
        }

        #[async_trait::async_trait]
        impl InstanceProvider for FakeInstances {
            async fn spawn(&self, spec: InstanceSpec) -> IResult<InstanceHandle> {
                if self.broken.load(Ordering::SeqCst) {
                    return Err(std::io::Error::other("binary is broken").into());
                }
                let n = self.spawns.fetch_add(1, Ordering::SeqCst);
                let stop = tokio_util::sync::CancellationToken::new();
                let kill = tokio_util::sync::CancellationToken::new();
                let crash = tokio_util::sync::CancellationToken::new();
                *self.crash.lock().unwrap() = Some(crash.clone());
                let (s, k) = (stop.clone(), kill.clone());
                let ended_by = self.ended_by.clone();
                let wait = tokio::spawn(async move {
                    let (how, status) = tokio::select! {
                        biased;
                        _ = k.cancelled() => ("sigkill", ExitStatus::from_raw(9)),
                        _ = s.cancelled() => ("sigterm", ExitStatus::from_raw(15)),
                        _ = crash.cancelled() => ("crash", ExitStatus::from_raw(1 << 8)),
                    };
                    ended_by.lock().unwrap().push(how);
                    Ok(status)
                });
                Ok(InstanceHandle {
                    id: spec.id,
                    version: spec.version,
                    pid: 1000 + n as u32,
                    wait,
                    stop,
                    kill,
                })
            }
        }

        #[derive(Default)]
        pub struct FakeUpdater {
            pub latest: StdMutex<Option<String>>,
            pub manifest_down: AtomicBool,
            pub download_broken: AtomicBool,
        }

        impl FakeUpdater {
            pub fn set_latest(&self, v: &str) {
                *self.latest.lock().unwrap() = Some(v.to_string());
            }

            fn manifest(&self) -> UResult<Option<String>> {
                if self.manifest_down.load(Ordering::SeqCst) {
                    return Err(UpdateError::NoRid);
                }
                Ok(self.latest.lock().unwrap().clone())
            }
        }

        #[async_trait::async_trait]
        impl UpdateProvider for FakeUpdater {
            async fn check_for_updates(&self, current: Option<String>) -> UResult<bool> {
                let latest = self.manifest()?;
                Ok(latest.is_some() && latest != current)
            }
            async fn run_update(
                &self,
                current: Option<String>,
                _path: PathBuf,
            ) -> UResult<Option<String>> {
                let latest = self.manifest()?.filter(|l| Some(l) != current.as_ref());
                if latest.is_some() && self.download_broken.load(Ordering::SeqCst) {
                    return Err(UpdateError::HashMismatch {
                        expected: "a".into(),
                        got: "b".into(),
                    });
                }
                Ok(latest)
            }
        }

        pub struct Harness {
            pub sup: Supervisor,
            pub instances: Arc<FakeInstances>,
            pub updater: Arc<FakeUpdater>,
            _dir: tempfile::TempDir,
        }

        impl Harness {
            // `installed` seeds the db as if that version were already downloaded
            pub async fn new(extra_cfg: &str, installed: Option<&str>) -> Self {
                Self::with(extra_cfg, installed, |_, _| {}).await
            }

            // `prepare` runs on the fakes before the supervisor starts
            pub async fn with(
                extra_cfg: &str,
                installed: Option<&str>,
                prepare: impl FnOnce(&FakeInstances, &FakeUpdater),
            ) -> Self {
                let dir = tempfile::tempdir().unwrap();
                let db = db::setup(dir.path().join("db.sqlite")).await.unwrap();
                if let Some(v) = installed {
                    db::server::create(&db, "test", v).await.unwrap();
                }
                let server: ServerConfig = toml::from_str(&format!(
                    "name = \"x\"\napi.token = \"t\"\nupdate.type = \"manifest\"\n\
                     update.manifest_url = \"https://example.com/manifest\"\n{extra_cfg}"
                ))
                .unwrap();
                let instances = Arc::new(FakeInstances::default());
                let updater = Arc::new(FakeUpdater::default());
                prepare(&instances, &updater);
                let sup = Supervisor::spawn_with(
                    "test".into(),
                    Arc::new(server),
                    db,
                    "http://127.0.0.1:5000".into(),
                    Arc::new(StdRwLock::new(HashSet::new())),
                    Arc::new(StdRwLock::new(HashMap::new())),
                    Providers {
                        instance: instances.clone(),
                        update: updater.clone(),
                    },
                );
                Self {
                    sup,
                    instances,
                    updater,
                    _dir: dir,
                }
            }

            pub fn ended_by(&self) -> Vec<&'static str> {
                self.instances.ended_by.lock().unwrap().clone()
            }

            pub fn spawns(&self) -> usize {
                self.instances.spawns.load(Ordering::SeqCst)
            }

            pub async fn installed(&self) -> Option<String> {
                current_version(&self.sup.inner).await.unwrap()
            }

            pub async fn wait_for(&self, what: &str, pred: impl Fn(&Status) -> bool) {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    let status = self.sup.status().await;
                    if pred(&status) {
                        return;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for {what}; last status {status:?}"
                    );
                    sleep(Duration::from_millis(10)).await;
                }
            }
        }

        pub fn running(s: &Status) -> bool {
            matches!(s, Status::Running { .. })
        }

        pub fn stopped(s: &Status) -> bool {
            matches!(s, Status::Stopped)
        }

        pub fn backing_off(s: &Status) -> bool {
            matches!(s, Status::Backoff { .. })
        }

        pub fn failed(s: &Status) -> bool {
            matches!(s, Status::Failed { .. })
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn autostart_runs_and_stop_stops() {
        let h = harness::Harness::new("", Some("v1")).await;
        h.wait_for("running", harness::running).await;
        h.sup.stop().await.unwrap();
        assert!(harness::stopped(&h.sup.status().await));
        assert_eq!(h.spawns(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_installs_on_demand_server_without_starting_it() {
        let h = harness::Harness::new("autostart = false", Some("v1")).await;
        h.updater.set_latest("v2");
        let outcome = h.sup.update().await.unwrap();
        assert!(matches!(outcome, UpdateOutcome::Applied), "{outcome:?}");
        assert_eq!(h.installed().await.as_deref(), Some("v2"));
        assert!(harness::stopped(&h.sup.status().await));
        assert_eq!(h.spawns(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_download_is_reported_as_failed() {
        let h = harness::Harness::new("autostart = false", Some("v1")).await;
        h.updater.set_latest("v2");
        h.updater.download_broken.store(true, Ordering::SeqCst);
        let outcome = h.sup.update().await.unwrap();
        assert!(
            matches!(outcome, UpdateOutcome::Failed { .. }),
            "{outcome:?}"
        );
        assert_eq!(h.installed().await.as_deref(), Some("v1"));
        assert!(harness::stopped(&h.sup.status().await));
        assert_eq!(h.spawns(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_does_not_start_operator_stopped_server() {
        let h = harness::Harness::new("", Some("v1")).await;
        h.wait_for("running", harness::running).await;
        h.sup.stop().await.unwrap();
        h.updater.set_latest("v2");
        let outcome = h.sup.update().await.unwrap();
        assert!(matches!(outcome, UpdateOutcome::Applied), "{outcome:?}");
        assert_eq!(h.installed().await.as_deref(), Some("v2"));
        // give a wrongly-restarted supervisor time to spawn
        sleep(Duration::from_millis(100)).await;
        assert!(harness::stopped(&h.sup.status().await));
        assert_eq!(h.spawns(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commands_do_not_cut_backoff_short() {
        let h =
            harness::Harness::new("restart_min_secs = 2\nrestart_max_secs = 2", Some("v1")).await;
        h.wait_for("running", harness::running).await;
        h.instances.crash();
        h.wait_for("backoff", harness::backing_off).await;

        // neither of these changes whether the server should run
        let outcome = h.sup.update().await.unwrap();
        assert!(matches!(outcome, UpdateOutcome::NoUpdate), "{outcome:?}");
        assert!(!h.sup.cancel_restart().await.unwrap());

        sleep(Duration::from_millis(200)).await;
        assert!(harness::backing_off(&h.sup.status().await));
        assert_eq!(h.spawns(), 1);
        h.wait_for("restart after backoff", harness::running).await;
        assert_eq!(h.spawns(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn restart_during_backoff_starts_now() {
        let h =
            harness::Harness::new("restart_min_secs = 30\nrestart_max_secs = 30", Some("v1")).await;
        h.wait_for("running", harness::running).await;
        h.instances.crash();
        h.wait_for("backoff", harness::backing_off).await;
        h.sup.restart(None).await.unwrap();
        h.wait_for("running", harness::running).await;
        assert_eq!(h.spawns(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_install_retries_on_its_own() {
        // fresh server, CDN unreachable at boot
        let h = harness::Harness::with("", None, |_, u| {
            u.manifest_down.store(true, Ordering::SeqCst);
        })
        .await;
        h.wait_for("failed", harness::failed).await;
        h.updater.set_latest("v1");
        h.updater.manifest_down.store(false, Ordering::SeqCst);
        h.wait_for("running without operator help", harness::running)
            .await;
        assert_eq!(h.installed().await.as_deref(), Some("v1"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_spawn_retries_on_its_own() {
        let h = harness::Harness::with("", Some("v1"), |i, _| {
            i.broken.store(true, Ordering::SeqCst);
        })
        .await;
        h.wait_for("failed", harness::failed).await;
        let Status::Failed { failures, .. } = h.sup.status().await else {
            unreachable!()
        };
        assert_eq!(failures, 1);
        h.instances.broken.store(false, Ordering::SeqCst);
        h.wait_for("running without operator help", harness::running)
            .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn incident_totals_include_history_and_track_new_incidents() {
        let h = harness::Harness::new("autostart = false", Some("v1")).await;
        // history from before this daemon started
        for kind in [Kind::Start, Kind::Crashed, Kind::Crashed] {
            db::incidents::record(h.sup.db(), "test", kind, None).await;
        }
        assert_eq!(h.sup.incident_total(Kind::Start).await, Some(1));
        assert_eq!(h.sup.incident_total(Kind::Crashed).await, Some(2));
        assert_eq!(h.sup.incident_total(Kind::Admin).await, None);

        h.sup.restart(None).await.unwrap();
        h.wait_for("running", harness::running).await;
        h.instances.crash();
        h.wait_for("backoff", harness::backing_off).await;
        assert_eq!(h.sup.incident_total(Kind::Start).await, Some(2));
        assert_eq!(h.sup.incident_total(Kind::Crashed).await, Some(3));

        // same numbers the old per-scrape COUNT(*) gave
        let counts = db::incidents::counts_by_kind(h.sup.db(), "test")
            .await
            .unwrap();
        assert_eq!(counts["start"], 2);
        assert_eq!(counts["crashed"], 3);

        // and they come from memory, not the db
        sqlx::query("DELETE FROM incidents")
            .execute(h.sup.db())
            .await
            .unwrap();
        assert_eq!(h.sup.incident_total(Kind::Crashed).await, Some(3));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_api_port_stop_and_restart_send_sigterm() {
        // the harness config has no api.port, so there is no /shutdown to call
        let h = harness::Harness::new("", Some("v1")).await;
        h.wait_for("running", harness::running).await;
        h.sup.restart(None).await.unwrap();
        h.wait_for("running again", harness::running).await;
        h.sup.stop().await.unwrap();
        assert_eq!(h.ended_by(), ["sigterm", "sigterm"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn kill_and_force_restart_still_sigkill() {
        let h = harness::Harness::new("", Some("v1")).await;
        h.wait_for("running", harness::running).await;
        h.sup.force_restart().await.unwrap();
        h.wait_for("running again", harness::running).await;
        h.sup.kill().await.unwrap();
        assert_eq!(h.ended_by(), ["sigkill", "sigkill"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unreachable_manifest_is_reported_as_failed() {
        for extra in ["autostart = false", ""] {
            let h = harness::Harness::new(extra, Some("v1")).await;
            if extra.is_empty() {
                h.wait_for("running", harness::running).await;
            }
            h.updater.manifest_down.store(true, Ordering::SeqCst);
            let outcome = h.sup.update().await.unwrap();
            assert!(
                matches!(outcome, UpdateOutcome::Failed { .. }),
                "{extra:?}: {outcome:?}"
            );
        }
    }

    async fn stub_game_server(body: &'static str) -> u16 {
        let app =
            axum::Router::new().route("/status", axum::routing::get(move || async move { body }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        port
    }
}
