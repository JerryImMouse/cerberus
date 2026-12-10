//! one supervisor per server: spawns it, restarts on crash, honors admin commands.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex, RwLock as StdRwLock,
        atomic::{AtomicBool, AtomicU32},
    },
    time::{Duration, Instant},
};

use sqlx::SqlitePool;
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::{
    config::ServerConfig,
    db::incidents::Kind,
    instances::{InstanceProvider, LogBus, ProcessInstanceProvider, SilenceRegistry},
    notify::Notifier,
    updates::UpdateProvider,
};

mod alerts;
mod game;
mod hang;
mod run;
mod running;
mod schedule;
mod spec;
mod state;
mod update;
mod watchdog;

#[cfg(test)]
mod tests;

pub use game::Game;
pub use spec::{INSTANCE_ROOT, instance_bin_dir, instance_dir};
pub use state::Status;
pub use update::{Builds, Rollback, UpdateOutcome};
pub use watchdog::{ReloadReport, Watchdog};

use state::InternalState;

const RESTART_REASON: &str = "Restart requested by operator";
const STOP_REASON: &str = "Stop requested by operator";

// a stop waiting for the round to end; it outlives the process, so a server
// that exits or crashes before then stays down instead of coming back
#[derive(Clone)]
struct PendingStop {
    reason: StopReason,
    // stop anyway once this passes, round or not
    deadline: Option<Instant>,
}

/// What players are told when a stop at the end of the round happens.
#[derive(Clone)]
pub enum StopReason {
    Fixed(String),
    /// Worded when the server actually stops, from its own key, so it can
    /// say which other servers are still playing.
    Later {
        label: String,
        text: Arc<dyn Fn(&str) -> String + Send + Sync>,
    },
}

impl StopReason {
    fn text(&self, key: &str) -> String {
        match self {
            Self::Fixed(s) => s.clone(),
            Self::Later { text, .. } => text(key),
        }
    }

    // for status and logs, before the stop happens
    fn label(&self) -> &str {
        match self {
            Self::Fixed(s) => s,
            Self::Later { label, .. } => label,
        }
    }
}

enum Command {
    Start(oneshot::Sender<()>),
    Stop(oneshot::Sender<()>),
    Kill(oneshot::Sender<()>),
    Restart(String, oneshot::Sender<()>),
    // shuts down with the reason once the server is back in the lobby or empty
    RestartAtRoundEnd(String, oneshot::Sender<()>),
    CancelRestart(oneshot::Sender<bool>),
    // stops for good once the round is over, or at the deadline
    StopAtRoundEnd(PendingStop, oneshot::Sender<()>),
    CancelStop(oneshot::Sender<bool>),
    ForceRestart(oneshot::Sender<()>),
    Update {
        polled: bool,
        rtx: oneshot::Sender<UpdateOutcome>,
    },
    Rollback(oneshot::Sender<Result<Rollback, String>>),
    Shutdown(oneshot::Sender<()>),
}

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("supervisor task is not running")]
    TaskGone,
    #[error("api.port is not set, so the round cannot be watched")]
    NoApiPort,
    #[error("cannot roll back: {0}")]
    Rollback(String),
}

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
    tx: mpsc::Sender<Command>,
}

struct Inner {
    key: String,
    // swappable so reload picks up new values on the next spawn without
    // disturbing the running process
    server: StdRwLock<Arc<ServerConfig>>,
    state: Mutex<InternalState>,
    last_ping: Mutex<Option<Instant>>,
    db: SqlitePool,
    provider: Arc<dyn InstanceProvider>,
    updater: StdRwLock<Arc<dyn UpdateProvider>>,
    admin_base_url: String,
    instance_root: PathBuf,
    silenced: SilenceRegistry,
    log_bus: LogBus,
    // set by `update` when a new version is found and drained on next exit
    pending_update: AtomicBool,
    stop_at_round_end: StdMutex<Option<PendingStop>>,
    // failures of a freshly installed build that hasn't yet stayed up for
    // healthy_after_secs; None once it has, or when there is nothing to roll back to
    probation: StdMutex<Option<u32>>,
    // the api.token the running process was started with; a reload doesn't
    // reach the process, so it keeps using this one until its next start
    process_token: StdMutex<Option<String>>,
    // the api.port it was started with: it listens where its own config said
    // at start, whatever a reload says since
    process_port: StdMutex<Option<u16>>,
    // cancels the download of the install in progress, if any
    install_cancel: StdMutex<CancellationToken>,
    notifier: Notifier,
    // failures reported since the server last stayed up for healthy_after_secs
    alerted: AtomicU32,
    game_client: reqwest::Client,
    game: game::GameSlot,
    // the last failure a check_every_mins update reported
    poll_failure: StdMutex<Option<String>>,
}

impl Inner {
    fn server(&self) -> Arc<ServerConfig> {
        self.server
            .read()
            .expect("server config lock poisoned")
            .clone()
    }

    fn process_token(&self) -> Option<String> {
        self.process_token
            .lock()
            .expect("process token lock poisoned")
            .clone()
    }

    // what the game server expects in WatchdogToken: the token it got at start
    fn game_token(&self) -> String {
        self.process_token()
            .unwrap_or_else(|| self.server().api.token.clone())
    }

    // where the game server's API is: the port it was started with, or
    // the configured one when it was started without
    fn game_port(&self) -> Option<u16> {
        let started_with = *self
            .process_port
            .lock()
            .expect("process port lock poisoned");
        started_with.or(self.server().api.port)
    }

    fn pending_stop(&self) -> Option<PendingStop> {
        self.stop_at_round_end
            .lock()
            .expect("pending stop lock poisoned")
            .clone()
    }

    // returns the request it replaced
    fn set_pending_stop(&self, stop: Option<PendingStop>) -> Option<PendingStop> {
        std::mem::replace(
            &mut *self
                .stop_at_round_end
                .lock()
                .expect("pending stop lock poisoned"),
            stop,
        )
    }

    fn updater(&self) -> Arc<dyn UpdateProvider> {
        self.updater.read().expect("updater lock poisoned").clone()
    }

    async fn set_state(&self, s: InternalState) {
        *self.state.lock().await = s;
    }

    async fn record(&self, kind: Kind, detail: Option<&str>) {
        self.record_with_output(kind, detail, None).await;
    }

    async fn record_with_output(&self, kind: Kind, detail: Option<&str>, output: Option<&str>) {
        crate::db::incidents::record_with_output(&self.db, &self.key, kind, detail, output).await;
    }

    async fn record_admin(&self, action: &str) {
        self.record(Kind::Admin, Some(action)).await;
    }
}

struct Providers {
    instance: Arc<dyn InstanceProvider>,
    update: Arc<dyn UpdateProvider>,
    instance_root: PathBuf,
    notifier: Notifier,
}

impl Supervisor {
    pub fn spawn(
        key: String,
        server: Arc<ServerConfig>,
        db: SqlitePool,
        admin_base_url: String,
        silenced: SilenceRegistry,
        log_bus: LogBus,
        notifier: Notifier,
    ) -> Self {
        let providers = Providers {
            instance: Arc::new(ProcessInstanceProvider::new(
                silenced.clone(),
                log_bus.clone(),
            )),
            update: update::build_updater(&server),
            instance_root: PathBuf::from(INSTANCE_ROOT),
            notifier,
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
            key,
            server: StdRwLock::new(server),
            state: Mutex::new(InternalState::Stopped),
            last_ping: Mutex::new(None),
            db,
            provider: providers.instance,
            updater: StdRwLock::new(providers.update),
            admin_base_url,
            instance_root: providers.instance_root,
            silenced,
            log_bus,
            pending_update: AtomicBool::new(false),
            stop_at_round_end: StdMutex::new(None),
            probation: StdMutex::new(None),
            process_token: StdMutex::new(None),
            process_port: StdMutex::new(None),
            install_cancel: StdMutex::new(CancellationToken::new()),
            notifier: providers.notifier,
            alerted: AtomicU32::new(0),
            game_client,
            game: Default::default(),
            poll_failure: StdMutex::new(None),
        });

        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(run::run(inner.clone(), rx));
        tokio::spawn(update::poll(Arc::downgrade(&inner), tx.downgrade()));

        Self { inner, tx }
    }

    pub fn key(&self) -> &str {
        &self.inner.key
    }
    pub fn display_name(&self) -> String {
        self.inner.server().name.clone()
    }
    /// When `restart_schedule` next asks for a restart, in the daemon's local time.
    pub fn next_scheduled_restart(&self) -> Option<chrono::DateTime<chrono::Local>> {
        let cron = schedule::parse(self.inner.server().restart_schedule.as_deref()?)?;
        schedule::next(&cron, &chrono::Local::now())
    }
    pub fn api_token(&self) -> String {
        self.inner.server().api.token.clone()
    }
    /// Tokens a game server request may carry: the configured one, and the
    /// one the running process was started with if a reload has changed it.
    pub fn accepted_tokens(&self) -> Vec<String> {
        let mut tokens = vec![self.api_token()];
        if let Some(started_with) = self.inner.process_token()
            && started_with != tokens[0]
        {
            tokens.push(started_with);
        }
        tokens
    }
    pub fn db(&self) -> &SqlitePool {
        &self.inner.db
    }

    pub fn apply_config(&self, new: ServerConfig) {
        let new = Arc::new(new);
        let updater = update::build_updater(&new);
        *self
            .inner
            .server
            .write()
            .expect("server config lock poisoned") = new;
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

    /// All-time count of `kind` for this instance; None on a database error.
    pub async fn incident_total(&self, kind: Kind) -> Option<u64> {
        let counts = crate::db::incidents::counts_by_kind(&self.inner.db, &self.inner.key)
            .await
            .ok()?;
        Some(counts.get(kind.as_str()).copied().unwrap_or(0))
    }

    pub async fn record_ping(&self) {
        *self.inner.last_ping.lock().await = Some(Instant::now());
    }

    pub async fn status(&self) -> Status {
        let state = self.inner.state.lock().await;
        let last_ping = *self.inner.last_ping.lock().await;
        let game = self.inner.game.lock().expect("game lock poisoned").clone();
        state.snapshot(last_ping, game)
    }

    /// Starts a server that isn't running; a running one is left alone.
    pub async fn start(&self) -> Result<(), SupervisorError> {
        self.request(Command::Start).await
    }
    pub async fn stop(&self) -> Result<(), SupervisorError> {
        self.request(Command::Stop).await
    }
    pub async fn kill(&self) -> Result<(), SupervisorError> {
        self.request(Command::Kill).await
    }
    pub async fn restart(&self, reason: Option<String>) -> Result<(), SupervisorError> {
        let reason = reason.unwrap_or_else(|| RESTART_REASON.to_string());
        self.request(|rtx| Command::Restart(reason, rtx)).await
    }
    pub async fn restart_at_round_end(
        &self,
        reason: Option<String>,
    ) -> Result<(), SupervisorError> {
        if self.inner.game_port().is_none() {
            return Err(SupervisorError::NoApiPort);
        }
        let reason = reason.unwrap_or_else(|| RESTART_REASON.to_string());
        self.request(|rtx| Command::RestartAtRoundEnd(reason, rtx))
            .await
    }
    pub async fn cancel_restart(&self) -> Result<bool, SupervisorError> {
        self.request(Command::CancelRestart).await
    }
    /// Stops the server once its round is over and keeps it stopped. With a
    /// timeout, it stops then even if the round is still going. A server
    /// that isn't running is stopped at once.
    pub async fn stop_at_round_end(
        &self,
        reason: Option<String>,
        timeout: Option<Duration>,
    ) -> Result<(), SupervisorError> {
        let reason = StopReason::Fixed(reason.unwrap_or_else(|| STOP_REASON.to_string()));
        self.stop_at_round_end_with(reason, timeout).await
    }
    pub async fn stop_at_round_end_with(
        &self,
        reason: StopReason,
        timeout: Option<Duration>,
    ) -> Result<(), SupervisorError> {
        if self.inner.game_port().is_none() {
            return Err(SupervisorError::NoApiPort);
        }
        let stop = PendingStop {
            reason,
            deadline: timeout.map(|t| Instant::now() + t),
        };
        self.request(|rtx| Command::StopAtRoundEnd(stop, rtx)).await
    }
    pub async fn cancel_stop(&self) -> Result<bool, SupervisorError> {
        self.request(Command::CancelStop).await
    }
    /// The reason of a stop waiting for the round to end, if there is one.
    pub fn pending_stop(&self) -> Option<String> {
        self.inner
            .pending_stop()
            .map(|s| s.reason.label().to_string())
    }
    pub async fn force_restart(&self) -> Result<(), SupervisorError> {
        self.request(Command::ForceRestart).await
    }
    pub async fn shutdown(&self) -> Result<(), SupervisorError> {
        // an install in progress would hold the command up until it's done
        self.inner
            .install_cancel
            .lock()
            .expect("install cancel lock poisoned")
            .cancel();
        self.request(Command::Shutdown).await
    }
    pub async fn update(&self) -> Result<UpdateOutcome, SupervisorError> {
        self.request(|rtx| Command::Update { polled: false, rtx })
            .await
    }
    pub async fn rollback(&self) -> Result<Rollback, SupervisorError> {
        self.request(Command::Rollback)
            .await?
            .map_err(SupervisorError::Rollback)
    }

    pub async fn builds(&self) -> Builds {
        self.inner.builds().await.unwrap_or_else(|e| {
            tracing::warn!(instance = %self.inner.key, error = %e, "cannot read builds");
            Builds::default()
        })
    }

    async fn request<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, SupervisorError> {
        let (rtx, rrx) = oneshot::channel();
        self.tx
            .send(make(rtx))
            .await
            .map_err(|_| SupervisorError::TaskGone)?;
        rrx.await.map_err(|_| SupervisorError::TaskGone)
    }
}
