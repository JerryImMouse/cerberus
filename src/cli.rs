use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::Shell;
use reqwest::header::AUTHORIZATION;
use serde::Deserialize;
use serde_json::Value;

use crate::config;

#[derive(Parser)]
#[command(
    name = "cerberus",
    version,
    about = "Cerberus \u{2014} SS14 server watchdog + control CLI"
)]
pub struct Cli {
    #[arg(short, long, default_value = config::DEFAULT_PATH, global = true)]
    pub config: String,

    // one-shot override of the endpoint (api+token). ignores CLI config.
    #[arg(long, global = true, requires = "token")]
    pub api: Option<String>,

    #[arg(long, global = true, requires = "api")]
    pub token: Option<String>,

    // pick a named daemon from the CLI config
    #[arg(short = 'd', long, global = true)]
    pub daemon: Option<String>,

    #[arg(long, global = true)]
    pub cli_config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    #[cfg(feature = "daemon")]
    Daemon,
    List,
    Status {
        target: String,
    },
    Start {
        target: String,
    },
    Stop {
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        target: Option<String>,
        /// Every server on the daemon
        #[arg(long)]
        all: bool,
        /// Wait for the round to end, then stop
        #[arg(long)]
        at_round_end: bool,
        /// Shutdown message players see
        #[arg(long, requires = "at_round_end")]
        reason: Option<String>,
        /// Stop anyway after this long, like 30m or 2h
        #[arg(long, requires = "at_round_end", value_parser = parse_duration)]
        timeout: Option<Duration>,
        /// Keep running until the servers have stopped
        #[arg(long, requires = "at_round_end")]
        wait: bool,
    },
    CancelStop {
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        target: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Stop every server and exit the daemon
    Shutdown {
        /// Stop each server at the end of its round, then exit
        #[arg(long)]
        at_round_end: bool,
        /// Shutdown message players see
        #[arg(long, requires = "at_round_end")]
        reason: Option<String>,
        /// Stop the servers still playing after this long, like 30m or 2h
        #[arg(long, requires = "at_round_end", value_parser = parse_duration)]
        timeout: Option<Duration>,
        /// Keep running until the daemon has exited
        #[arg(long)]
        wait: bool,
        /// Call off a shutdown at the end of the round
        #[arg(long, conflicts_with_all = ["at_round_end", "wait"])]
        cancel: bool,
    },
    Restart {
        target: String,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        at_round_end: bool,
    },
    CancelRestart {
        target: String,
    },
    ForceRestart {
        target: String,
    },
    Update {
        target: String,
    },
    Rollback {
        target: String,
    },
    // reload is a daemon-level op, not per-instance
    Reload,
    TestNotify,
    Silence {
        target: String,
    },
    Unsilence {
        target: String,
    },
    History {
        target: String,
        #[arg(short = 'n', long, default_value_t = 50)]
        limit: i64,
        #[arg(short = 'o', long)]
        output: bool,
    },
    Logs {
        target: String,
        #[arg(short = 'f', long, default_value_t = true)]
        follow: bool,
    },
    Completions {
        shell: Shell,
    },
}

impl Cli {
    pub async fn dispatch(mut self) -> Result<(), Box<dyn std::error::Error>> {
        let cmd = self.command.take().unwrap_or_else(default_command);

        #[cfg(feature = "daemon")]
        if matches!(cmd, Command::Daemon) {
            let cfg = config::from_file(&self.config)?;
            let path = PathBuf::from(&self.config);
            return crate::daemon(cfg, path).await;
        }

        if let Command::Completions { shell } = cmd {
            let mut cmd = Cli::command();
            let name = cmd.get_name().to_string();
            clap_complete::generate(shell, &mut cmd, name, &mut std::io::stdout());
            return Ok(());
        }

        let ctx = self.resolve_daemons()?;
        match cmd {
            #[cfg(feature = "daemon")]
            Command::Daemon => unreachable!("handled above"),
            Command::Completions { .. } => unreachable!("handled above"),

            Command::List => list_all(&ctx).await?,
            Command::Reload => {
                let (name, client) = ctx.pick_single()?;
                let body: Value = client
                    .request(reqwest::Method::POST, "/reload", None)
                    .await?;
                if ctx.has_multiple() {
                    println!("[{name}]");
                }
                println!("{}", serde_json::to_string_pretty(&body)?);
            }

            Command::TestNotify => {
                let (_, client) = ctx.pick_single()?;
                let body: Value = client
                    .request(reqwest::Method::POST, "/notifications/test", None)
                    .await?;
                let results = body.as_object().cloned().unwrap_or_default();
                if results.is_empty() {
                    println!("no notifications configured");
                }
                let mut failed = 0;
                for (name, result) in &results {
                    match result.get("error").and_then(Value::as_str) {
                        Some(error) => {
                            failed += 1;
                            println!("{name}: failed: {error}");
                        }
                        None => println!("{name}: sent"),
                    }
                }
                if failed > 0 {
                    return Err(format!("{failed} notifier(s) failed").into());
                }
            }
            Command::Status { target } => {
                let (client, key) = ctx.resolve(&target)?;
                let body: Value = client
                    .request(
                        reqwest::Method::GET,
                        &format!("/instances/{key}/status"),
                        None,
                    )
                    .await?;
                println!("{}", serde_json::to_string_pretty(&body)?);
            }
            Command::Start { target } => {
                let (client, key) = ctx.resolve(&target)?;
                client.post_ok(&format!("/instances/{key}/start")).await?
            }
            Command::Stop {
                target,
                all: _, // no target means all
                at_round_end,
                reason,
                timeout,
                wait,
            } => {
                let Some(target) = target else {
                    let (_, client) = ctx.pick_single()?;
                    let keys = running_keys(client).await?;
                    if keys.is_empty() {
                        println!("nothing is running");
                        return Ok(());
                    }
                    if !at_round_end {
                        stop_now(client, &keys).await?;
                        return Ok(());
                    }
                    client
                        .request(
                            reqwest::Method::POST,
                            "/stop-all-at-round-end",
                            Some(round_end_body(reason, timeout)),
                        )
                        .await?;
                    println!("every server stops at the end of its round");
                    if wait {
                        wait_stopped(client, &keys).await?;
                    }
                    return Ok(());
                };
                let (client, key) = ctx.resolve(&target)?;
                if !at_round_end {
                    client.post_ok(&format!("/instances/{key}/stop")).await?;
                    return Ok(());
                }
                // a separate route, so an older daemon answers 404 instead of stopping now
                client
                    .request(
                        reqwest::Method::POST,
                        &format!("/instances/{key}/stop-at-round-end"),
                        Some(round_end_body(reason, timeout)),
                    )
                    .await?;
                if wait {
                    wait_stopped(client, &[key]).await?;
                } else {
                    println!("ok");
                }
            }
            Command::CancelStop { target, .. } => {
                let Some(target) = target else {
                    let (_, client) = ctx.pick_single()?;
                    match client.post_status("/cancel-stop-all", None).await? {
                        (st, _) if st.is_success() => {
                            println!("stop at the end of the round called off");
                            return Ok(());
                        }
                        (st, text) if unsupported(st, &text) => {
                            return Err("the daemon doesn't have this command; it is older \
                                        than this CLI"
                                .into());
                        }
                        _ => {}
                    }
                    // no group stop: call off whatever single stops are pending
                    let mut cancelled = 0;
                    for key in running_keys(client).await? {
                        let path = format!("/instances/{key}/cancel-stop");
                        if client.post_status(&path, None).await?.0.is_success() {
                            println!("{key}: stop called off");
                            cancelled += 1;
                        }
                    }
                    if cancelled == 0 {
                        println!("no stop pending");
                    }
                    return Ok(());
                };
                let (client, key) = ctx.resolve(&target)?;
                client
                    .post_ok(&format!("/instances/{key}/cancel-stop"))
                    .await?
            }
            Command::Shutdown {
                at_round_end,
                reason,
                timeout,
                wait,
                cancel,
            } => {
                let (_, client) = ctx.pick_single()?;
                if cancel {
                    client.post_ok("/cancel-shutdown").await?;
                    return Ok(());
                }
                if at_round_end {
                    client
                        .request(
                            reqwest::Method::POST,
                            "/shutdown-at-round-end",
                            Some(round_end_body(reason, timeout)),
                        )
                        .await?;
                    println!("each server stops at the end of its round, then cerberus exits");
                } else {
                    client
                        .request(reqwest::Method::POST, "/shutdown", None)
                        .await?;
                    println!("cerberus is shutting down");
                }
                if wait {
                    wait_exited(client).await?;
                }
            }
            Command::Restart {
                target,
                reason,
                at_round_end,
            } => {
                let (client, key) = ctx.resolve(&target)?;
                // a separate route, so an older daemon answers 404 instead of restarting now
                let route = if at_round_end {
                    "restart-at-round-end"
                } else {
                    "restart"
                };
                let body = reason.map(|r| serde_json::json!({ "reason": r }));
                client
                    .request(
                        reqwest::Method::POST,
                        &format!("/instances/{key}/{route}"),
                        body,
                    )
                    .await?;
                println!("ok");
            }
            Command::CancelRestart { target } => {
                let (client, key) = ctx.resolve(&target)?;
                client
                    .post_ok(&format!("/instances/{key}/cancel-restart"))
                    .await?
            }
            Command::ForceRestart { target } => {
                let (client, key) = ctx.resolve(&target)?;
                client
                    .post_ok(&format!("/instances/{key}/force-restart"))
                    .await?
            }
            Command::Update { target } => {
                let (client, key) = ctx.resolve(&target)?;
                let body: Value = client
                    .request(
                        reqwest::Method::POST,
                        &format!("/instances/{key}/update"),
                        None,
                    )
                    .await?;
                print_update_outcome(&body);
            }
            Command::Rollback { target } => {
                let (client, key) = ctx.resolve(&target)?;
                let body: Value = client
                    .request(
                        reqwest::Method::POST,
                        &format!("/instances/{key}/rollback"),
                        None,
                    )
                    .await?;
                let version = |k: &str| {
                    body.get(k)
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                        .to_string()
                };
                println!(
                    "rolled back from {} to {}; updates skip {} from now on",
                    version("from"),
                    version("to"),
                    version("from")
                );
            }
            Command::Silence { target } => {
                let (client, key) = ctx.resolve(&target)?;
                client.post_ok(&format!("/instances/{key}/silence")).await?
            }
            Command::Unsilence { target } => {
                let (client, key) = ctx.resolve(&target)?;
                client
                    .post_ok(&format!("/instances/{key}/unsilence"))
                    .await?
            }
            Command::History {
                target,
                limit,
                output,
            } => {
                let (client, key) = ctx.resolve(&target)?;
                let path = format!("/instances/{key}/history?limit={limit}");
                let body: Value = client.request(reqwest::Method::GET, &path, None).await?;
                print_history(&body, output);
            }
            Command::Logs { target, follow: _ } => {
                let (client, key) = ctx.resolve(&target)?;
                client.stream_sse(&format!("/instances/{key}/logs")).await?;
            }
        }
        Ok(())
    }

    fn resolve_daemons(&self) -> Result<DaemonCtx, Box<dyn std::error::Error>> {
        // explicit --api/--token wins; everything else is one adhoc daemon
        if let (Some(api), Some(token)) = (self.api.as_deref(), self.token.as_deref()) {
            let mut daemons = BTreeMap::new();
            daemons.insert(
                "default".to_string(),
                HttpClient::new(api.to_string(), token.to_string()),
            );
            return Ok(DaemonCtx {
                daemons,
                selected: Some("default".to_string()),
                restricted: true,
            });
        }

        let user_cli = load_user_cli_config(self.cli_config.as_deref())?;
        let daemon_cfg = load_daemon_config_lenient(&self.config);

        let mut daemons: BTreeMap<String, HttpClient> = BTreeMap::new();

        // legacy top-level api/token becomes an implicit "default" entry
        if let (Some(api), Some(token)) = (&user_cli.api, &user_cli.token) {
            daemons.insert(
                "default".to_string(),
                HttpClient::new(api.clone(), token.clone()),
            );
        }
        for (name, d) in &user_cli.daemons {
            daemons.insert(
                name.clone(),
                HttpClient::new(d.api.clone(), d.token.clone()),
            );
        }

        // last-resort fallback: local daemon config on disk. only if we have
        // nothing else: a bare `cerberus list` on a host running a daemon
        // Just Works without any CLI config.
        if daemons.is_empty()
            && let Some(c) = &daemon_cfg
            && let Some(token) = c.admin.token.clone()
        {
            daemons.insert(
                "default".to_string(),
                HttpClient::new(local_base_url(&c.admin.bind), token),
            );
        }

        if daemons.is_empty() {
            return Err(
                "no daemons configured; pass --api/--token, or set [daemons.<name>] \
                 (or api/token) in ~/.config/cerberus/cli.toml"
                    .into(),
            );
        }

        // pick the "default" daemon for single-target commands with no prefix
        let (selected, restricted) = if let Some(d) = &self.daemon {
            if !daemons.contains_key(d) {
                return Err(format!(
                    "no daemon named {d:?}; known: {}",
                    daemons.keys().cloned().collect::<Vec<_>>().join(", ")
                )
                .into());
            }
            (Some(d.clone()), true)
        } else if let Some(d) = &user_cli.default {
            if !daemons.contains_key(d) {
                return Err(
                    format!("default = {d:?} in CLI config, but no such daemon defined").into(),
                );
            }
            (Some(d.clone()), false)
        } else if daemons.len() == 1 {
            (Some(daemons.keys().next().unwrap().clone()), true)
        } else if daemons.contains_key("default") {
            (Some("default".to_string()), false)
        } else {
            (None, false)
        };

        Ok(DaemonCtx {
            daemons,
            selected,
            restricted,
        })
    }
}

struct DaemonCtx {
    daemons: BTreeMap<String, HttpClient>,
    // name of the daemon a bare `key` target resolves to; None when
    // multiple daemons are configured and no default was picked, forcing
    // the operator to write `daemon/key`
    selected: Option<String>,
    // set when --daemon or --api narrowed the scope to a single daemon;
    // `list` then filters instead of aggregating across all configured ones
    restricted: bool,
}

impl DaemonCtx {
    fn has_multiple(&self) -> bool {
        self.daemons.len() > 1
    }

    // for reload etc., needs exactly one daemon
    fn pick_single(&self) -> Result<(&str, &HttpClient), Box<dyn std::error::Error>> {
        let name = self.selected.as_deref().ok_or_else(|| {
            format!(
                "multiple daemons configured ({}); pick one with --daemon <name> or set default = ...",
                self.names_joined()
            )
        })?;
        let client = self.daemons.get(name).expect("selected must exist");
        Ok((name, client))
    }

    // target is either `daemon/key` or `key` (uses selected daemon)
    fn resolve(&self, target: &str) -> Result<(&HttpClient, String), Box<dyn std::error::Error>> {
        if let Some((d, k)) = target.split_once('/') {
            let client = self
                .daemons
                .get(d)
                .ok_or_else(|| format!("no daemon named {d:?}; known: {}", self.names_joined()))?;
            return Ok((client, k.to_string()));
        }
        let name = self.selected.as_deref().ok_or_else(|| {
            format!(
                "multiple daemons configured ({}); write target as `<daemon>/{target}` \
                 or pass --daemon <name>",
                self.names_joined()
            )
        })?;
        let client = self.daemons.get(name).expect("selected must exist");
        Ok((client, target.to_string()))
    }

    fn names_joined(&self) -> String {
        self.daemons.keys().cloned().collect::<Vec<_>>().join(", ")
    }
}

// hits every configured daemon in parallel, merges results, prefixes each
// key with its daemon name so operators see `local/syndicate`, `prod/beta`
async fn list_all(ctx: &DaemonCtx) -> Result<(), Box<dyn std::error::Error>> {
    // when --daemon or --api narrowed the scope, only hit that one; otherwise
    // aggregate across every configured daemon
    let targets: Vec<(&String, &HttpClient)> = if ctx.restricted {
        let name = ctx.selected.as_ref().expect("restricted implies selected");
        vec![(name, ctx.daemons.get(name).expect("selected must exist"))]
    } else {
        ctx.daemons.iter().collect()
    };

    let mut tasks = Vec::new();
    for (name, client) in &targets {
        let name = (*name).clone();
        let client = (*client).clone();
        tasks.push(tokio::spawn(async move {
            let res = client
                .request(reqwest::Method::GET, "/instances", None)
                .await
                .map_err(|e| e.to_string());
            (name, res)
        }));
    }

    let mut merged: Vec<Value> = Vec::new();
    let show_daemon = targets.len() > 1;
    for t in tasks {
        let (name, res) = t.await?;
        match res {
            Ok(Value::Array(rows)) => {
                for mut row in rows {
                    if show_daemon && let Some(obj) = row.as_object_mut() {
                        obj.insert("daemon".to_string(), Value::String(name.clone()));
                        if let Some(Value::String(k)) = obj.get("key").cloned() {
                            obj.insert("key".to_string(), Value::String(format!("{name}/{k}")));
                        }
                    }
                    merged.push(row);
                }
            }
            Ok(other) => {
                eprintln!("[{name}] unexpected response shape: {other}");
            }
            Err(e) => {
                eprintln!("[{name}] {e}");
            }
        }
    }

    println!("{}", serde_json::to_string_pretty(&Value::Array(merged))?);
    Ok(())
}

fn round_end_body(reason: Option<String>, timeout: Option<Duration>) -> Value {
    serde_json::json!({
        "reason": reason,
        "timeout_secs": timeout.map(|t| t.as_secs()),
    })
}

const WAIT_POLL: Duration = Duration::from_secs(2);

// key -> state, from one daemon
async fn instance_states(
    client: &HttpClient,
) -> Result<BTreeMap<String, String>, Box<dyn std::error::Error>> {
    let rows = client
        .request(reqwest::Method::GET, "/instances", None)
        .await?;
    let field = |row: &Value, name: &str| {
        row.get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Ok(rows
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| (field(row, "key"), field(row, "state")))
                .collect()
        })
        .unwrap_or_default())
}

// everything not already stopped
async fn running_keys(client: &HttpClient) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    Ok(instance_states(client)
        .await?
        .into_iter()
        .filter(|(_, state)| state != "stopped")
        .map(|(key, _)| key)
        .collect())
}

// stops them all at once; a graceful stop can take a while per server
async fn stop_now(client: &HttpClient, keys: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let tasks: Vec<_> = keys
        .iter()
        .map(|key| {
            let (client, key) = (client.clone(), key.clone());
            tokio::spawn(async move {
                let res = client
                    .request(
                        reqwest::Method::POST,
                        &format!("/instances/{key}/stop"),
                        None,
                    )
                    .await
                    .map_err(|e| e.to_string());
                (key, res)
            })
        })
        .collect();
    let mut failed = 0;
    for task in tasks {
        match task.await? {
            (key, Ok(_)) => println!("{key}: stopped"),
            (key, Err(e)) => {
                failed += 1;
                println!("{key}: {e}");
            }
        }
    }
    if failed > 0 {
        return Err(format!("{failed} server(s) failed to stop").into());
    }
    Ok(())
}

async fn wait_stopped(
    client: &HttpClient,
    keys: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut waiting: BTreeSet<String> = keys.iter().cloned().collect();
    eprintln!("waiting for the round to end (Ctrl-C stops waiting, not the stop)");
    loop {
        let states = instance_states(client).await?;
        waiting.retain(|key| {
            let stopped = states.get(key).is_none_or(|s| s == "stopped");
            if stopped {
                println!("{key}: stopped");
            }
            !stopped
        });
        if waiting.is_empty() {
            return Ok(());
        }
        tokio::time::sleep(WAIT_POLL).await;
    }
}

// until the daemon stops answering, reporting servers as they stop
async fn wait_exited(client: &HttpClient) -> Result<(), Box<dyn std::error::Error>> {
    eprintln!("waiting for cerberus to exit (Ctrl-C stops waiting, not the shutdown)");
    let mut stopped = BTreeSet::new();
    loop {
        match instance_states(client).await {
            Ok(states) => {
                for (key, state) in states {
                    if state == "stopped" && stopped.insert(key.clone()) {
                        println!("{key}: stopped");
                    }
                }
            }
            Err(e) if is_gone(e.as_ref()) => {
                println!("cerberus exited; every server is down");
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        tokio::time::sleep(WAIT_POLL).await;
    }
}

// A route the daemon doesn't have: 404 with no body, or the 400 that
// daemons up to 1.2 answered for any unknown path.
fn unsupported(status: reqwest::StatusCode, text: &str) -> bool {
    (status == reqwest::StatusCode::NOT_FOUND && text.is_empty())
        || (status == reqwest::StatusCode::BAD_REQUEST && text == "no instance key")
}

// the daemon closed its port, or went away mid-request
fn is_gone(e: &(dyn std::error::Error + 'static)) -> bool {
    e.downcast_ref::<reqwest::Error>()
        .is_some_and(|e| e.is_connect() || e.is_request())
}

/// "90s", "45m", "2h", "1h30m".
fn parse_duration(raw: &str) -> Result<Duration, String> {
    let bad = || format!("bad duration {raw:?}: use s, m, h or d, like 30m or 1h30m");
    let mut secs: u64 = 0;
    let mut num = String::new();
    for c in raw.trim().chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: u64 = num.parse().map_err(|_| bad())?;
        num.clear();
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 60 * 60,
            'd' => 24 * 60 * 60,
            _ => return Err(bad()),
        };
        secs = n
            .checked_mul(unit)
            .and_then(|s| secs.checked_add(s))
            .ok_or_else(bad)?;
    }
    if !num.is_empty() || raw.trim().is_empty() {
        return Err(bad());
    }
    Ok(Duration::from_secs(secs))
}

fn print_update_outcome(v: &Value) {
    let outcome = v.get("outcome").and_then(|v| v.as_str()).unwrap_or("");
    match outcome {
        "no_update" => println!("no update available"),
        "notified" => {
            let sent = v
                .get("notification_sent")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if sent {
                println!("update queued; server notified, will apply on next natural exit");
            } else {
                println!(
                    "update queued; server notification could NOT be delivered - the update \
                     will apply the next time the server exits for any reason"
                );
            }
        }
        "applied" => println!("update installed; will start on next spawn"),
        "failed" => {
            let reason = v
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            println!("update failed: {reason}");
        }
        _ => println!("{}", serde_json::to_string_pretty(v).unwrap_or_default()),
    }
}

fn print_history(v: &Value, with_output: bool) {
    let Some(rows) = v.as_array() else {
        println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
        return;
    };
    if rows.is_empty() {
        println!("(no history)");
        return;
    }
    println!("{:<20} {:<16} DETAIL", "TIMESTAMP", "KIND");
    for row in rows {
        let ts = row.get("ts").and_then(|v| v.as_i64()).unwrap_or(0);
        let kind = row.get("kind").and_then(|v| v.as_str()).unwrap_or("?");
        let detail = row.get("detail").and_then(|v| v.as_str()).unwrap_or("");
        println!("{:<20} {:<16} {}", format_ts(ts), kind, printable(detail));
        if with_output && let Some(output) = row.get("output").and_then(|v| v.as_str()) {
            for line in output.lines() {
                println!("    {}", printable(line));
            }
        }
    }
}

// server output must not be able to drive the terminal it is shown in
fn printable(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.chars().any(|c| c.is_control() && c != '\t') {
        return s.into();
    }
    s.chars()
        .map(|c| match c {
            '\t' => c.to_string(),
            c if c.is_control() => c.escape_unicode().to_string(),
            c => c.to_string(),
        })
        .collect::<String>()
        .into()
}

fn format_ts(ts: i64) -> String {
    let secs = ts.max(0) as u64;
    let days = (secs / 86_400) as i64;
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    let (y, mo, d) = days_to_ymd(days);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}")
}

fn days_to_ymd(mut days: i64) -> (i32, u32, u32) {
    days += 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i32 + (era * 400) as i32;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

#[cfg(feature = "daemon")]
fn default_command() -> Command {
    Command::Daemon
}

#[cfg(not(feature = "daemon"))]
fn default_command() -> Command {
    Command::List
}

/// Where a local client reaches a daemon listening on `bind`.
pub fn local_base_url(bind: &str) -> String {
    let (host, port) = bind.rsplit_once(':').unwrap_or(("127.0.0.1", "5000"));
    let host = if host == "0.0.0.0" || host == "[::]" || host.is_empty() {
        "127.0.0.1"
    } else {
        host
    };
    format!("http://{host}:{port}")
}

#[derive(Deserialize, Default, Debug)]
struct UserCliConfig {
    // legacy: single-daemon fields; treated as an implicit "default"
    api: Option<String>,
    token: Option<String>,
    // which named daemon to use when a target has no prefix
    default: Option<String>,
    #[serde(default)]
    daemons: std::collections::HashMap<String, DaemonEntry>,
}

#[derive(Deserialize, Debug, Clone)]
struct DaemonEntry {
    api: String,
    token: String,
}

fn load_user_cli_config(
    override_path: Option<&Path>,
) -> Result<UserCliConfig, Box<dyn std::error::Error>> {
    let path = match override_path {
        Some(p) => p.to_path_buf(),
        None => match default_cli_config_path() {
            Some(p) => p,
            None => return Ok(UserCliConfig::default()),
        },
    };
    match std::fs::read_to_string(&path) {
        Ok(raw) => Ok(toml::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(UserCliConfig::default()),
        Err(e) => Err(format!("{}: {e}", path.display()).into()),
    }
}

fn default_cli_config_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("cerberus/cli.toml"));
    }
    let home = std::env::var("HOME").ok()?;
    Some(PathBuf::from(home).join(".config/cerberus/cli.toml"))
}

fn load_daemon_config_lenient(path: &str) -> Option<config::SharedWatchdogConfig> {
    config::from_file(path).ok()
}

#[derive(Clone)]
struct HttpClient {
    base: String,
    token: String,
    client: reqwest::Client,
}

impl HttpClient {
    fn new(base: String, token: String) -> Self {
        Self {
            base,
            token,
            client: reqwest::Client::new(),
        }
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let url = format!("{}{}", self.base.trim_end_matches('/'), path);
        let mut req = self
            .client
            .request(method, &url)
            .header(AUTHORIZATION, format!("Bearer {}", self.token));
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req.send().await?;
        let status = res.status();
        let text = res.text().await?;
        if unsupported(status, &text) {
            return Err("the daemon doesn't have this command; it is older than this CLI".into());
        }
        if !status.is_success() {
            return Err(format!("{status}: {text}").into());
        }
        if text.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    // the status and body, for callers that handle failures themselves
    async fn post_status(
        &self,
        path: &str,
        body: Option<Value>,
    ) -> Result<(reqwest::StatusCode, String), Box<dyn std::error::Error>> {
        let url = format!("{}{}", self.base.trim_end_matches('/'), path);
        let mut req = self
            .client
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {}", self.token));
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req.send().await?;
        let status = res.status();
        Ok((status, res.text().await?))
    }

    async fn post_ok(&self, path: &str) -> Result<(), Box<dyn std::error::Error>> {
        let _ = self.request(reqwest::Method::POST, path, None).await?;
        println!("ok");
        Ok(())
    }

    async fn stream_sse(&self, path: &str) -> Result<(), Box<dyn std::error::Error>> {
        let url = format!("{}{}", self.base.trim_end_matches('/'), path);
        let res = self
            .client
            .get(&url)
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .send()
            .await?;
        let status = res.status();
        if !status.is_success() {
            let text = res.text().await.unwrap_or_default();
            return Err(format!("{status}: {text}").into());
        }
        let mut buf: Vec<u8> = Vec::new();
        let mut res = res;
        while let Some(chunk) = res.chunk().await? {
            buf.extend_from_slice(&chunk);
            while let Some(pos) = find_event_break(&buf) {
                let event: Vec<u8> = buf.drain(..pos + 2).collect();
                for line in event.split(|&b| b == b'\n') {
                    let line = strip_cr(line);
                    if let Some(rest) = line
                        .strip_prefix(b"data: ")
                        .or_else(|| line.strip_prefix(b"data:"))
                        && let Ok(s) = std::str::from_utf8(rest)
                    {
                        println!("{}", printable(s));
                    }
                }
            }
        }
        Ok(())
    }
}

fn find_event_break(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\n\n")
}

fn strip_cr(line: &[u8]) -> &[u8] {
    match line.split_last() {
        Some((&b'\r', head)) => head,
        _ => line,
    }
}

#[cfg(all(test, feature = "daemon"))]
mod test {
    use super::*;

    #[test]
    fn api_and_token_only_work_together() {
        let dir = tempfile::tempdir().unwrap();
        let cli_config = dir.path().join("cli.toml");
        std::fs::write(
            &cli_config,
            "default = \"prod\"\n[daemons.prod]\napi = \"https://prod.example:5000\"\ntoken = \"p\"\n",
        )
        .unwrap();
        let cli_config = cli_config.to_str().unwrap();
        for half in [
            ["--api", "https://staging.example:5000"],
            ["--token", "staging-token"],
        ] {
            let args = ["cerberus", "--cli-config", cli_config]
                .into_iter()
                .chain(half)
                .chain(["stop", "main"]);
            // must not fall back to the configured default daemon
            let target = Cli::try_parse_from(args).map(|cli| {
                let ctx = cli.resolve_daemons().unwrap();
                ctx.resolve("main").unwrap().0.base.clone()
            });
            assert!(target.is_err(), "{half:?} went to {target:?}");
        }

        let both = Cli::try_parse_from([
            "cerberus",
            "--cli-config",
            cli_config,
            "--api",
            "https://staging.example:5000",
            "--token",
            "s",
            "stop",
            "main",
        ])
        .unwrap();
        let ctx = both.resolve_daemons().unwrap();
        assert_eq!(
            ctx.resolve("main").unwrap().0.base,
            "https://staging.example:5000"
        );
    }

    #[test]
    fn parses_durations() {
        let secs = |s: &str| parse_duration(s).map(|d| d.as_secs());
        assert_eq!(secs("90s"), Ok(90));
        assert_eq!(secs("45m"), Ok(45 * 60));
        assert_eq!(secs("2h"), Ok(7200));
        assert_eq!(secs("1h30m"), Ok(5400));
        assert_eq!(secs("1d"), Ok(86400));
        for bad in ["", "90", "m", "1x", "1h30", "-5m", "99999999999999999999h"] {
            assert!(parse_duration(bad).is_err(), "{bad} should not parse");
        }
    }
}
