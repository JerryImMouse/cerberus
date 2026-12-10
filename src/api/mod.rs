use std::{net::SocketAddr, str::FromStr, sync::Arc};

use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, Request, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::{
    config::SharedWatchdogConfig,
    supervisor::{Builds, Rollback, Status, Supervisor, SupervisorError, UpdateOutcome, Watchdog},
};

#[derive(Clone)]
pub struct AppState {
    pub watchdog: Arc<Watchdog>,
    pub admin_token: Option<String>,
}

pub fn router(state: AppState) -> Router {
    let admin = Router::new()
        .route("/instances", get(list_instances))
        .route("/instances/{key}/status", get(instance_status))
        .route("/instances/{key}/start", post(start_instance))
        .route("/instances/{key}/stop", post(stop_instance))
        .route("/instances/{key}/restart", post(restart_instance))
        .route(
            "/instances/{key}/restart-at-round-end",
            post(restart_at_round_end_instance),
        )
        .route(
            "/instances/{key}/cancel-restart",
            post(cancel_restart_instance),
        )
        .route(
            "/instances/{key}/stop-at-round-end",
            post(stop_at_round_end_instance),
        )
        .route("/instances/{key}/cancel-stop", post(cancel_stop_instance))
        .route(
            "/instances/{key}/force-restart",
            post(force_restart_instance),
        )
        .route("/instances/{key}/rollback", post(rollback_instance))
        .route("/instances/{key}/silence", post(silence_instance))
        .route("/instances/{key}/unsilence", post(unsilence_instance))
        .route("/instances/{key}/history", get(instance_history))
        .route("/instances/{key}/logs", get(instance_logs))
        .route("/reload", post(reload_config))
        .route("/shutdown", post(shutdown_now))
        .route("/shutdown-at-round-end", post(shutdown_at_round_end))
        .route("/cancel-shutdown", post(cancel_shutdown))
        .route("/stop-all-at-round-end", post(stop_all_at_round_end))
        .route("/cancel-stop-all", post(cancel_stop_all))
        .route("/notifications/test", post(test_notifications))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_admin));

    // update accepts either admin bearer (from the CLI) or basic key:apiToken
    // (from Robust.Cdn's NotifyWatchdogUpdateJob). Same handler either way.
    let update = Router::new()
        .route("/instances/{key}/update", post(update_instance))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_admin_or_instance_basic,
        ));

    let game = Router::new()
        .route("/server_api/{key}/ping", post(ping_instance))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_instance_basic,
        ));

    Router::new()
        .route("/health", get(health))
        .route("/metrics", get(metrics))
        .merge(admin)
        .merge(update)
        .merge(game)
        .with_state(state)
}

/// Takes the admin port. The daemon does this before it starts any server:
/// game servers send their heartbeats here, so without it every one of them
/// would be killed for missing heartbeats over and over.
pub async fn bind(cfg: &SharedWatchdogConfig) -> std::io::Result<tokio::net::TcpListener> {
    let bind = &cfg.admin.bind;
    let addr = SocketAddr::from_str(bind).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("[admin] bind = {bind:?} is not an ip:port: {e}"),
        )
    })?;
    tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| std::io::Error::new(e.kind(), format!("cannot listen on {addr}: {e}")))
}

pub async fn serve(
    listener: tokio::net::TcpListener,
    cfg: SharedWatchdogConfig,
    watchdog: Arc<Watchdog>,
    shutdown: CancellationToken,
) -> std::io::Result<()> {
    let addr = listener.local_addr()?;
    tracing::info!(bind = %addr, "admin API listening");

    let state = AppState {
        watchdog,
        admin_token: cfg.admin.token.clone(),
    };
    if state.admin_token.is_none() {
        tracing::warn!("no [admin].token set; admin API will refuse every request");
    }
    for warning in exposure_warnings(addr, state.admin_token.as_deref()) {
        tracing::warn!("{warning}");
    }

    axum::serve(listener, router(state))
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await
}

// tokens shipped in cerberus.toml and the README
const PLACEHOLDER_TOKENS: &[&str] = &["change-me-admin-token", "some-random-string"];
const MIN_TOKEN_LEN: usize = 16;

// Startup warnings for an admin API that is easier to reach than it looks.
// Only warnings: binding to the network is legitimate (Docker, a remote CLI,
// Robust.Cdn on another host), and the 1.x default stays 0.0.0.0:5000.
fn exposure_warnings(addr: SocketAddr, token: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if !addr.ip().is_loopback() {
        out.push(format!(
            "admin API listens on {addr}, reachable from the network over plain HTTP, \
             so the admin token crosses it unencrypted. If only local game servers and \
             the CLI use it, set [admin].bind = \"127.0.0.1:{}\"; otherwise put it behind \
             a TLS reverse proxy",
            addr.port()
        ));
    }
    if let Some(token) = token {
        if PLACEHOLDER_TOKENS.contains(&token) {
            out.push(
                "[admin].token is the example value from the docs; anyone who knows it \
                 controls every server. Generate one with `openssl rand -hex 32`"
                    .to_string(),
            );
        } else if token.len() < MIN_TOKEN_LEN {
            out.push(format!(
                "[admin].token is shorter than {MIN_TOKEN_LEN} characters and easy to guess. \
                 Generate one with `openssl rand -hex 32`"
            ));
        }
    }
    out
}

async fn health() -> &'static str {
    "ok"
}

// name, type and help of every metric, in the order they're described
const METRICS: &[(&str, &str, &str)] = &[
    (
        "cerberus_build_info",
        "gauge",
        "Build metadata; value is always 1.",
    ),
    (
        "cerberus_instance_up",
        "gauge",
        "1 if the instance's supervisor is in state=running.",
    ),
    (
        "cerberus_instance_uptime_seconds",
        "gauge",
        "Seconds since the current process started; 0 if not running.",
    ),
    (
        "cerberus_instance_last_ping_seconds",
        "gauge",
        "Seconds since the last heartbeat from this instance; -1 if never seen.",
    ),
    (
        "cerberus_instance_backoff_seconds",
        "gauge",
        "Seconds until the next start attempt after a crash or failed start; 0 otherwise.",
    ),
    (
        "cerberus_instance_failures",
        "gauge",
        "Consecutive spawn/heartbeat failures counting toward backoff.",
    ),
    (
        "cerberus_instance_silenced",
        "gauge",
        "1 if the instance's stdout/stderr is currently dropped.",
    ),
    (
        "cerberus_instance_starts_total",
        "counter",
        "Successful process spawns; each restart increments.",
    ),
    (
        "cerberus_instance_crashes_total",
        "counter",
        "Non-clean exits (non-zero status or unexpected signal).",
    ),
    (
        "cerberus_instance_clean_exits_total",
        "counter",
        "Clean exits (status 0), e.g. in-game admin shutdown.",
    ),
    (
        "cerberus_instance_heartbeat_lost_total",
        "counter",
        "Times heartbeat timeout forced a restart.",
    ),
    (
        "cerberus_instance_rollbacks_total",
        "counter",
        "Switches back to the previous build, by an operator or automatically.",
    ),
    (
        "cerberus_instance_state",
        "gauge",
        "1 for the state the instance is in, 0 for the others.",
    ),
    (
        "cerberus_instance_info",
        "gauge",
        "Name and installed version of each instance; value is always 1.",
    ),
    (
        "cerberus_instance_players",
        "gauge",
        "Players on the server, from its own /status; absent when it doesn't answer.",
    ),
    (
        "cerberus_instance_round_id",
        "gauge",
        "The current round's id, from the server's /status; absent when unknown.",
    ),
];

async fn metrics(State(state): State<AppState>) -> impl IntoResponse {
    use crate::db::incidents::Kind;
    use crate::supervisor::Status;
    use std::fmt::Write as _;

    let mut buf = String::with_capacity(2048);
    for (name, kind, help) in METRICS {
        let _ = writeln!(buf, "# HELP {name} {help}\n# TYPE {name} {kind}");
        if *name == "cerberus_build_info" {
            let _ = writeln!(buf, "{name}{{version=\"{}\"}} 1", env!("CARGO_PKG_VERSION"));
        }
    }

    for (key, sup) in state.watchdog.iter() {
        let label = format!("key=\"{}\"", escape(key));
        let status = sup.status().await;
        let current = status_name(&status);
        for state in STATES {
            let _ = writeln!(
                buf,
                "cerberus_instance_state{{{label},state=\"{state}\"}} {}",
                u8::from(state == current)
            );
        }
        let version = sup.builds().await.current.unwrap_or_default();
        let _ = writeln!(
            buf,
            "cerberus_instance_info{{{label},name=\"{}\",version=\"{}\"}} 1",
            escape(&sup.display_name()),
            escape(&version)
        );
        let (up, uptime, last_ping, backoff_s, failures) = match &status {
            Status::Running {
                uptime_secs,
                last_ping_secs_ago,
                ..
            } => (
                1,
                *uptime_secs as i64,
                last_ping_secs_ago.map(|s| s as i64).unwrap_or(-1),
                0,
                0,
            ),
            Status::Backoff {
                wait_secs,
                failures,
            } => (0, 0, -1, *wait_secs as i64, *failures as i64),
            Status::Failed {
                retry_in_secs,
                failures,
                ..
            } => (0, 0, -1, *retry_in_secs as i64, *failures as i64),
            Status::Starting | Status::Updating | Status::Stopping => (0, 0, -1, 0, 0),
            Status::Stopped => (0, 0, -1, 0, 0),
        };

        if let Status::Running {
            game: Some(game), ..
        } = &status
        {
            let _ = writeln!(buf, "cerberus_instance_players{{{label}}} {}", game.players);
            if let Some(id) = game.round_id {
                let _ = writeln!(buf, "cerberus_instance_round_id{{{label}}} {id}");
            }
        }
        let _ = writeln!(buf, "cerberus_instance_up{{{label}}} {up}");
        let _ = writeln!(buf, "cerberus_instance_uptime_seconds{{{label}}} {uptime}");
        let _ = writeln!(
            buf,
            "cerberus_instance_last_ping_seconds{{{label}}} {last_ping}"
        );
        let _ = writeln!(
            buf,
            "cerberus_instance_backoff_seconds{{{label}}} {backoff_s}"
        );
        let _ = writeln!(buf, "cerberus_instance_failures{{{label}}} {failures}");
        let _ = writeln!(
            buf,
            "cerberus_instance_silenced{{{label}}} {}",
            if sup.is_silent() { 1 } else { 0 }
        );

        let counts = crate::db::incidents::counts_by_kind(sup.db(), key)
            .await
            .unwrap_or_default();
        let total = |kind: Kind| counts.get(kind.as_str()).copied().unwrap_or(0);
        let starts = total(Kind::Start);
        let crashes = total(Kind::Crashed);
        let clean_exits = total(Kind::CleanExit);
        let hb_lost = total(Kind::HeartbeatLost);
        let rollbacks = total(Kind::Rollback);
        let _ = writeln!(buf, "cerberus_instance_starts_total{{{label}}} {starts}");
        let _ = writeln!(buf, "cerberus_instance_crashes_total{{{label}}} {crashes}");
        let _ = writeln!(
            buf,
            "cerberus_instance_clean_exits_total{{{label}}} {clean_exits}"
        );
        let _ = writeln!(
            buf,
            "cerberus_instance_heartbeat_lost_total{{{label}}} {hb_lost}"
        );
        let _ = writeln!(
            buf,
            "cerberus_instance_rollbacks_total{{{label}}} {rollbacks}"
        );
    }

    (
        [("Content-Type", "text/plain; version=0.0.4; charset=utf-8")],
        buf,
    )
}

// every state Status can report, as it names them in JSON
const STATES: [&str; 7] = [
    "stopped", "starting", "running", "backoff", "stopping", "updating", "failed",
];

fn status_name(status: &Status) -> &'static str {
    match status {
        Status::Stopped => "stopped",
        Status::Starting => "starting",
        Status::Running { .. } => "running",
        Status::Backoff { .. } => "backoff",
        Status::Stopping => "stopping",
        Status::Updating => "updating",
        Status::Failed { .. } => "failed",
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _ => out.push(c),
        }
    }
    out
}

async fn require_admin(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> Response {
    let Some(expected) = state.admin_token.as_deref() else {
        return (StatusCode::UNAUTHORIZED, "admin token not configured").into_response();
    };
    let presented = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let ok = presented.is_some_and(|p| constant_time_eq(p.as_bytes(), expected.as_bytes()));
    if !ok {
        return (StatusCode::UNAUTHORIZED, "bad admin token").into_response();
    }
    next.run(req).await
}

async fn require_instance_basic(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> Response {
    match check_basic(
        &state,
        req.uri().path(),
        "/server_api/",
        auth_header(&headers),
    ) {
        Ok(()) => next.run(req).await,
        Err(res) => res,
    }
}

// try admin bearer first; on fail fall back to basic key:apiToken.
// used by /instances/{key}/update so both the CLI and Robust.Cdn's
// NotifyWatchdogUpdateJob can hit the same handler.
async fn require_admin_or_instance_basic(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> Response {
    let raw = auth_header(&headers);
    if let Some(presented) = raw.strip_prefix("Bearer ") {
        if let Some(expected) = state.admin_token.as_deref()
            && constant_time_eq(presented.as_bytes(), expected.as_bytes())
        {
            return next.run(req).await;
        }
        return (StatusCode::UNAUTHORIZED, "bad admin token").into_response();
    }
    if !raw.starts_with("Basic ") {
        return (StatusCode::UNAUTHORIZED, "missing auth").into_response();
    }
    match check_basic(&state, req.uri().path(), "/instances/", raw) {
        Ok(()) => next.run(req).await,
        Err(res) => res,
    }
}

fn auth_header(headers: &HeaderMap) -> &str {
    headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

// Basic auth as SS14.Watchdog does it: the key in the path after `prefix`
// is the user, and its api.token the password
fn check_basic(state: &AppState, path: &str, prefix: &str, raw: &str) -> Result<(), Response> {
    let Some(url_key) = path
        .strip_prefix(prefix)
        .and_then(|rest| rest.split('/').next())
    else {
        return Err((StatusCode::BAD_REQUEST, "no instance key").into_response());
    };
    let Some((user, pass)) = parse_basic(raw) else {
        return Err(unauthorized_basic());
    };
    if user != url_key {
        return Err((StatusCode::FORBIDDEN, "key mismatch").into_response());
    }
    let Some(sup) = state.watchdog.get(url_key) else {
        return Err((StatusCode::NOT_FOUND, "unknown instance").into_response());
    };
    if !token_accepted(&pass, &sup.accepted_tokens()) {
        return Err(unauthorized_basic());
    }
    Ok(())
}

fn parse_basic(header: &str) -> Option<(String, String)> {
    use base64::Engine as _;
    let encoded = header.strip_prefix("Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let s = std::str::from_utf8(&decoded).ok()?;
    let (u, p) = s.split_once(':')?;
    Some((u.to_string(), p.to_string()))
}

fn unauthorized_basic() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [("WWW-Authenticate", "Basic realm=\"ss14watchdog\"")],
        "bad basic credentials",
    )
        .into_response()
}

// checks every token, so the time taken doesn't tell which one matched
fn token_accepted(presented: &str, accepted: &[String]) -> bool {
    accepted.iter().fold(false, |ok, token| {
        constant_time_eq(presented.as_bytes(), token.as_bytes()) | ok
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut acc = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        acc |= x ^ y;
    }
    acc == 0
}

// the supervisor of the `{key}` in the path; an unknown key is a 404
struct Sup(Supervisor);

impl FromRequestParts<AppState> for Sup {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let Path(key) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        state
            .watchdog
            .get(&key)
            .cloned()
            .map(Sup)
            .ok_or_else(not_found)
    }
}

type Done = Result<StatusCode, Response>;

fn done(res: Result<(), SupervisorError>) -> Done {
    res.map(|()| StatusCode::NO_CONTENT).map_err(sup_err)
}

// a cancel that found nothing to cancel is a 409 saying so
fn cancelled(res: Result<bool, SupervisorError>, nothing: &'static str) -> Done {
    match res.map_err(sup_err)? {
        true => Ok(StatusCode::NO_CONTENT),
        false => Err((StatusCode::CONFLICT, nothing).into_response()),
    }
}

#[derive(Serialize)]
struct InstanceEntry {
    key: String,
    name: String,
    #[serde(flatten)]
    status: Status,
    builds: Builds,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_scheduled_restart: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_at_round_end: Option<String>,
}

impl InstanceEntry {
    async fn of(sup: &Supervisor) -> Self {
        Self {
            key: sup.key().to_string(),
            name: sup.display_name(),
            status: sup.status().await,
            builds: sup.builds().await,
            next_scheduled_restart: sup
                .next_scheduled_restart()
                .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, false)),
            stop_at_round_end: sup.pending_stop(),
        }
    }
}

async fn list_instances(State(state): State<AppState>) -> Json<Vec<InstanceEntry>> {
    let mut out = Vec::new();
    for (_, sup) in state.watchdog.iter() {
        out.push(InstanceEntry::of(sup).await);
    }
    Json(out)
}

async fn instance_status(Sup(sup): Sup) -> Json<InstanceEntry> {
    Json(InstanceEntry::of(&sup).await)
}

#[derive(serde::Deserialize)]
struct RestartRequest {
    reason: Option<String>,
}

fn reason(body: Option<Json<RestartRequest>>) -> Option<String> {
    body.and_then(|Json(b)| b.reason)
}

#[derive(serde::Deserialize, Default)]
struct RoundEndStopRequest {
    reason: Option<String>,
    // stop anyway after this long, round or not
    timeout_secs: Option<u64>,
}

impl RoundEndStopRequest {
    fn from(body: Option<Json<Self>>) -> (Option<String>, Option<std::time::Duration>) {
        let body = body.map(|Json(b)| b).unwrap_or_default();
        (
            body.reason,
            body.timeout_secs.map(std::time::Duration::from_secs),
        )
    }
}

async fn start_instance(Sup(sup): Sup) -> Done {
    done(sup.start().await)
}

async fn stop_instance(Sup(sup): Sup) -> Done {
    done(sup.stop().await)
}

async fn restart_instance(Sup(sup): Sup, body: Option<Json<RestartRequest>>) -> Done {
    done(sup.restart(reason(body)).await)
}

async fn restart_at_round_end_instance(Sup(sup): Sup, body: Option<Json<RestartRequest>>) -> Done {
    done(sup.restart_at_round_end(reason(body)).await)
}

async fn cancel_restart_instance(Sup(sup): Sup) -> Done {
    cancelled(sup.cancel_restart().await, "no restart pending")
}

async fn stop_at_round_end_instance(
    Sup(sup): Sup,
    body: Option<Json<RoundEndStopRequest>>,
) -> Done {
    let (reason, timeout) = RoundEndStopRequest::from(body);
    done(sup.stop_at_round_end(reason, timeout).await)
}

async fn cancel_stop_instance(Sup(sup): Sup) -> Done {
    cancelled(sup.cancel_stop().await, "no stop pending")
}

async fn force_restart_instance(Sup(sup): Sup) -> Done {
    done(sup.force_restart().await)
}

async fn update_instance(Sup(sup): Sup) -> Result<Json<UpdateOutcome>, Response> {
    sup.update().await.map(Json).map_err(sup_err)
}

async fn rollback_instance(Sup(sup): Sup) -> Result<Json<Rollback>, Response> {
    sup.rollback().await.map(Json).map_err(sup_err)
}

async fn silence_instance(Sup(sup): Sup) -> StatusCode {
    sup.set_silent(true);
    StatusCode::NO_CONTENT
}

async fn unsilence_instance(Sup(sup): Sup) -> StatusCode {
    sup.set_silent(false);
    StatusCode::NO_CONTENT
}

async fn ping_instance(Sup(sup): Sup) -> StatusCode {
    sup.record_ping().await;
    StatusCode::NO_CONTENT
}

async fn shutdown_now(State(state): State<AppState>) -> StatusCode {
    tracing::info!("shutdown requested over the admin API");
    state.watchdog.request_exit();
    StatusCode::ACCEPTED
}

fn drain_started(started: bool) -> Done {
    if !started {
        return Err((
            StatusCode::CONFLICT,
            "a stop or shutdown at the end of the round is already under way",
        )
            .into_response());
    }
    Ok(StatusCode::ACCEPTED)
}

async fn shutdown_at_round_end(
    State(state): State<AppState>,
    body: Option<Json<RoundEndStopRequest>>,
) -> Done {
    let (reason, timeout) = RoundEndStopRequest::from(body);
    drain_started(state.watchdog.shutdown_at_round_end(reason, timeout))
}

async fn stop_all_at_round_end(
    State(state): State<AppState>,
    body: Option<Json<RoundEndStopRequest>>,
) -> Done {
    let (reason, timeout) = RoundEndStopRequest::from(body);
    drain_started(state.watchdog.stop_all_at_round_end(reason, timeout))
}

async fn cancel_stop_all(State(state): State<AppState>) -> Done {
    cancelled(
        Ok(state.watchdog.cancel_stop_all().await),
        "no stop of every server pending",
    )
}

async fn cancel_shutdown(State(state): State<AppState>) -> Done {
    cancelled(
        Ok(state.watchdog.cancel_shutdown().await),
        "no shutdown pending",
    )
}

#[derive(serde::Deserialize)]
struct HistoryQuery {
    #[serde(default = "default_history_limit")]
    limit: i64,
}

fn default_history_limit() -> i64 {
    50
}

async fn instance_history(
    Sup(sup): Sup,
    axum::extract::Query(q): axum::extract::Query<HistoryQuery>,
) -> Result<Json<Vec<crate::db::incidents::Incident>>, Response> {
    let limit = q.limit.clamp(1, 1000);
    crate::db::incidents::list_recent(sup.db(), sup.key(), limit)
        .await
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response())
}

async fn instance_logs(
    State(state): State<AppState>,
    Sup(sup): Sup,
) -> Result<
    axum::response::sse::Sse<
        impl futures_util::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>,
    >,
    Response,
> {
    use axum::response::sse::{Event, KeepAlive, Sse};
    use futures_util::StreamExt;
    use tokio::sync::broadcast::error::RecvError;

    let rx = sup.subscribe_logs().ok_or_else(not_found)?;
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        match rx.recv().await {
            Ok(line) => Some((Ok(Event::default().data(line)), rx)),
            Err(RecvError::Lagged(n)) => {
                Some((Ok(Event::default().data(format!("[lagged {n}]"))), rx))
            }
            Err(RecvError::Closed) => None,
        }
    })
    .take_until(state.watchdog.closing().cancelled_owned());
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

async fn reload_config(
    State(state): State<AppState>,
) -> Result<Json<crate::supervisor::ReloadReport>, Response> {
    let watchdog = state.watchdog.clone();
    let result = tokio::task::spawn_blocking(move || watchdog.reload())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response())?;
    result
        .map(Json)
        .map_err(|e| (StatusCode::BAD_REQUEST, e).into_response())
}

#[derive(Serialize)]
struct Delivery {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

async fn test_notifications(
    State(state): State<AppState>,
) -> Json<std::collections::BTreeMap<String, Delivery>> {
    let results = state.watchdog.notifier().test().await;
    Json(
        results
            .into_iter()
            .map(|(name, res)| {
                let delivery = Delivery {
                    ok: res.is_ok(),
                    error: res.err(),
                };
                (name, delivery)
            })
            .collect(),
    )
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "unknown instance").into_response()
}

fn sup_err(e: SupervisorError) -> Response {
    let status = match e {
        SupervisorError::TaskGone => StatusCode::SERVICE_UNAVAILABLE,
        SupervisorError::NoApiPort | SupervisorError::Rollback(_) => StatusCode::CONFLICT,
    };
    (status, e.to_string()).into_response()
}

#[cfg(test)]
mod test {
    use super::*;

    const GOOD: &str = "4f1c9e0b7d2a6e83c5b1f0a9d8e7c6b5";

    fn warnings(bind: &str, token: Option<&str>) -> Vec<String> {
        exposure_warnings(bind.parse().unwrap(), token)
    }

    #[test]
    fn loopback_with_strong_token_is_quiet() {
        assert!(warnings("127.0.0.1:5000", Some(GOOD)).is_empty());
        assert!(warnings("[::1]:5000", Some(GOOD)).is_empty());
    }

    #[test]
    fn network_bind_warns_and_suggests_loopback() {
        for bind in ["0.0.0.0:5000", "[::]:5000", "192.168.1.10:5000"] {
            let w = warnings(bind, Some(GOOD));
            assert_eq!(w.len(), 1, "{bind}: {w:?}");
            assert!(w[0].contains("127.0.0.1:5000"), "{w:?}");
        }
    }

    #[test]
    fn placeholder_and_short_tokens_warn_on_any_bind() {
        for token in ["change-me-admin-token", "some-random-string", "hunter2"] {
            let w = warnings("127.0.0.1:5000", Some(token));
            assert_eq!(w.len(), 1, "{token}: {w:?}");
            assert!(w[0].contains("openssl rand"), "{w:?}");
        }
    }

    struct TestApi {
        watchdog: Arc<Watchdog>,
        port: u16,
        shutdown: CancellationToken,
        server: tokio::task::JoinHandle<std::io::Result<()>>,
        _dir: tempfile::TempDir,
    }

    async fn test_api() -> TestApi {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::setup(dir.path().join("db.sqlite"))
            .await
            .unwrap();
        let cfg: crate::config::WatchdogConfig = toml::from_str(
            r#"
            database.file = "unused"
            logging = { level = "info", overrides = {} }
            [servers.a]
            name = "a"
            api.token = "t"
            autostart = false
            update.type = "manifest"
            update.manifest_url = "https://example.com/manifest"
            "#,
        )
        .unwrap();
        let watchdog = Arc::new(Watchdog::new(
            Arc::new(cfg),
            db,
            "http://127.0.0.1:5000".into(),
            "unused".into(),
        ));
        let app = router(AppState {
            watchdog: watchdog.clone(),
            admin_token: Some(GOOD.into()),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shutdown = CancellationToken::new();
        let stop = shutdown.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move { stop.cancelled().await })
                .await
        });
        TestApi {
            watchdog,
            port,
            shutdown,
            server,
            _dir: dir,
        }
    }

    #[tokio::test]
    async fn rollback_route_and_builds_in_status() {
        let api = test_api().await;
        let client = reqwest::Client::new();
        let res = client
            .post(format!(
                "http://127.0.0.1:{}/instances/a/rollback",
                api.port
            ))
            .bearer_auth(GOOD)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CONFLICT);
        assert!(res.text().await.unwrap().contains("no previous build"));

        let status: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/instances/a/status", api.port))
            .bearer_auth(GOOD)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let builds = &status["builds"];
        for field in ["current", "previous", "skipped", "pinned"] {
            assert!(builds.get(field).is_some(), "builds.{field} in {status}");
        }
    }

    #[test]
    fn state_names_match_the_status_json() {
        let cases = [
            Status::Stopped,
            Status::Starting,
            Status::Running {
                pid: 1,
                version: "v".into(),
                uptime_secs: 0,
                last_ping_secs_ago: None,
                restart_at_round_end: None,
                game: None,
            },
            Status::Backoff {
                wait_secs: 0,
                failures: 0,
            },
            Status::Stopping,
            Status::Updating,
            Status::Failed {
                reason: String::new(),
                retry_in_secs: 0,
                failures: 0,
            },
        ];
        for status in cases {
            let json = serde_json::to_value(&status).unwrap();
            assert_eq!(json["state"], status_name(&status));
            assert!(STATES.contains(&status_name(&status)));
        }
    }

    #[tokio::test]
    async fn unknown_routes_are_404_and_new_routes_need_the_admin_token() {
        let api = test_api().await;
        let client = reqwest::Client::new();
        let url = |path: &str| format!("http://127.0.0.1:{}{path}", api.port);
        // an older daemon answered 400 here, which the CLI couldn't tell from a real error
        let res = client
            .post(url("/no-such-route"))
            .bearer_auth(GOOD)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        for path in [
            "/shutdown",
            "/shutdown-at-round-end",
            "/cancel-shutdown",
            "/stop-all-at-round-end",
            "/cancel-stop-all",
            "/instances/a/stop-at-round-end",
            "/instances/a/cancel-stop",
        ] {
            let res = client.post(url(path)).send().await.unwrap();
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{path}");
            let res = client
                .post(url(path))
                .bearer_auth("wrong")
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
        // nothing is running, so there is nothing to call off
        let res = client
            .post(url("/cancel-stop-all"))
            .bearer_auth(GOOD)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn bind_fails_on_a_taken_port_or_a_bad_address() {
        let cfg = |bind: &str| -> SharedWatchdogConfig {
            Arc::new(
                toml::from_str(&format!(
                    "database.file = \"unused\"\nlogging.level = \"info\"\n\
                     admin.bind = \"{bind}\"\n[servers]\n"
                ))
                .unwrap(),
            )
        };
        let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = taken.local_addr().unwrap().port();
        let err = bind(&cfg(&format!("127.0.0.1:{port}"))).await.unwrap_err();
        assert!(
            err.to_string().contains(&format!("127.0.0.1:{port}")),
            "{err}"
        );
        let err = bind(&cfg("localhost:5000")).await.unwrap_err();
        assert!(err.to_string().contains("not an ip:port"), "{err}");
        drop(taken);
        assert!(bind(&cfg(&format!("127.0.0.1:{port}"))).await.is_ok());
    }

    #[tokio::test]
    async fn metrics_tell_the_state_and_version() {
        let api = test_api().await;
        let text = reqwest::get(format!("http://127.0.0.1:{}/metrics", api.port))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            text.contains("cerberus_instance_state{key=\"a\",state=\"stopped\"} 1"),
            "{text}"
        );
        assert!(
            text.contains("cerberus_instance_state{key=\"a\",state=\"running\"} 0"),
            "{text}"
        );
        assert_eq!(
            text.matches("cerberus_instance_state{key=\"a\"").count(),
            STATES.len()
        );
        assert!(
            text.contains("cerberus_instance_info{key=\"a\",name=\"a\",version=\"\"} 1"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn notification_test_reports_each_notifier() {
        let api = test_api().await;
        let res = reqwest::Client::new()
            .post(format!("http://127.0.0.1:{}/notifications/test", api.port))
            .bearer_auth(GOOD)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.json::<serde_json::Value>().await.unwrap(),
            serde_json::json!({})
        );
    }

    #[tokio::test]
    async fn shutdown_does_not_wait_for_log_tails() {
        let TestApi {
            watchdog,
            port,
            shutdown,
            server,
            _dir,
        } = test_api().await;

        let tail = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/instances/a/logs"))
            .bearer_auth(GOOD)
            .send()
            .await
            .unwrap();
        assert!(tail.status().is_success());

        // the same order as daemon()
        watchdog.shutdown_all().await;
        shutdown.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("api server kept waiting for an open `logs -f`")
            .unwrap()
            .unwrap();
        drop(tail);
    }

    #[test]
    fn missing_token_adds_nothing_here() {
        // serve() already says a missing token refuses every request
        assert!(warnings("127.0.0.1:5000", None).is_empty());
    }
}
