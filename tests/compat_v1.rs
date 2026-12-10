//! Pins the public surface of cerberus 1.x.
//!
//! People run `ghcr.io/centcom/cerberus:1` and expect every 1.x upgrade
//! to work with their config, scripts, dashboards and database. These tests
//! check that nothing 1.0.0 shipped has been removed, renamed or changed.
//! Additions are fine and pass.
//!
//! If a test here fails, your change is breaking (see RELEASING.md). Either
//! keep the old behaviour alongside the new one, or label the PR `breaking`
//! and hold it for 2.0. Within 1.x, only ever add to the expectations below.
#![cfg(feature = "daemon")]

use std::{collections::HashMap, path::Path, sync::Arc};

use cerberus::{
    api::{AppState, router},
    config::{WatchdogConfig, from_file},
    db,
    supervisor::{Status, UpdateOutcome, Watchdog},
};
use clap::CommandFactory;
use serde_json::Value;
use sha2::Digest;

const BREAKING: &str = "BREAKING CHANGE for 1.x users, see tests/compat_v1.rs";

fn keys(v: &Value) -> Vec<&str> {
    let mut k: Vec<&str> = v.as_object().unwrap().keys().map(|s| s.as_str()).collect();
    k.sort();
    k
}

fn assert_has_keys(what: &str, v: &Value, expected: &[&str]) {
    for key in expected {
        assert!(
            v.get(key).is_some(),
            "{BREAKING}: {what} lost field {key:?}; has {:?}",
            keys(v)
        );
    }
}

// --- config ---------------------------------------------------------------

#[test]
fn v1_sample_config_still_loads() {
    let cfg = from_file("tests/compat/v1/cerberus.toml")
        .unwrap_or_else(|e| panic!("{BREAKING}: the 1.0.0 sample config no longer loads: {e}"));
    let s = &cfg.servers["syndicate"];
    assert_eq!(cfg.database.file, "./data/db.sqlite");
    assert_eq!(cfg.admin.bind, "0.0.0.0:5000");
    assert_eq!(s.api.port, Some(1212));
    assert_eq!(s.heartbeat_timeout, 60);
    assert!(s.autostart);
}

#[test]
fn v1_config_defaults_are_unchanged() {
    // everything a 1.0.0 config may leave out, and what it meant then
    let cfg: WatchdogConfig = toml::from_str(
        r#"
        [database]
        file = "db.sqlite"
        [logging]
        level = "info"
        overrides = {}
        [servers.s]
        name = "s"
        api.token = "t"
        update.type = "manifest"
        update.manifest_url = "https://example.com/manifest"
        "#,
    )
    .unwrap_or_else(|e| panic!("{BREAKING}: minimal 1.0.0 config no longer loads: {e}"));
    let s = &cfg.servers["s"];
    let defaults = [
        (
            "admin.bind",
            cfg.admin.bind.clone(),
            "0.0.0.0:5000".to_string(),
        ),
        (
            "admin.token",
            format!("{:?}", cfg.admin.token),
            "None".into(),
        ),
        ("api.port", format!("{:?}", s.api.port), "None".into()),
        ("run_command", format!("{:?}", s.run_command), "None".into()),
        ("cpus", format!("{:?}", s.cpus), "None".into()),
        (
            "heartbeat_timeout",
            s.heartbeat_timeout.to_string(),
            "60".into(),
        ),
        (
            "restart_min_secs",
            s.restart_min_secs.to_string(),
            "1".into(),
        ),
        (
            "restart_max_secs",
            s.restart_max_secs.to_string(),
            "60".into(),
        ),
        (
            "healthy_after_secs",
            s.healthy_after_secs.to_string(),
            "30".into(),
        ),
        ("silent", s.silent.to_string(), "false".into()),
        ("autostart", s.autostart.to_string(), "true".into()),
    ];
    for (key, got, v1) in defaults {
        assert_eq!(got, v1, "{BREAKING}: default of {key} changed");
    }
}

// --- CLI ------------------------------------------------------------------

#[test]
fn v1_cli_commands_and_flags_still_exist() {
    let cli = cerberus::cli::Cli::command();
    let global: Vec<&str> = cli.get_arguments().map(|a| a.get_id().as_str()).collect();
    for flag in ["config", "api", "token", "daemon", "cli_config"] {
        assert!(
            global.contains(&flag),
            "{BREAKING}: global flag --{flag} is gone"
        );
    }
    let commands: &[(&str, &[&str])] = &[
        ("daemon", &[]),
        ("list", &[]),
        ("status", &["target"]),
        ("start", &["target"]),
        ("stop", &["target"]),
        ("restart", &["target", "reason", "at_round_end"]),
        ("cancel-restart", &["target"]),
        ("force-restart", &["target"]),
        ("update", &["target"]),
        ("reload", &[]),
        ("silence", &["target"]),
        ("unsilence", &["target"]),
        ("history", &["target", "limit"]),
        ("logs", &["target", "follow"]),
        ("completions", &["shell"]),
    ];
    for (name, args) in commands {
        let sub = cli
            .find_subcommand(name)
            .unwrap_or_else(|| panic!("{BREAKING}: `cerberus {name}` is gone"));
        let have: Vec<&str> = sub.get_arguments().map(|a| a.get_id().as_str()).collect();
        for arg in *args {
            assert!(
                have.contains(arg),
                "{BREAKING}: `cerberus {name}` lost {arg:?}"
            );
        }
    }
    let short = |cmd: &str, id: &str| {
        cli.find_subcommand(cmd)
            .unwrap()
            .get_arguments()
            .find(|a| a.get_id() == id)
            .and_then(|a| a.get_short())
    };
    assert_eq!(
        short("history", "limit"),
        Some('n'),
        "{BREAKING}: history -n"
    );
    assert_eq!(short("logs", "follow"), Some('f'), "{BREAKING}: logs -f");
}

// --- JSON shapes ----------------------------------------------------------

#[test]
fn v1_status_json_is_unchanged() {
    let cases = [
        (Status::Stopped, "stopped", &[][..]),
        (Status::Starting, "starting", &[]),
        (Status::Stopping, "stopping", &[]),
        (Status::Updating, "updating", &[]),
        (
            Status::Running {
                pid: 1,
                version: "v".into(),
                uptime_secs: 0,
                last_ping_secs_ago: None,
                restart_at_round_end: None,
                game: None,
            },
            "running",
            &[
                "pid",
                "version",
                "uptime_secs",
                "last_ping_secs_ago",
                "restart_at_round_end",
                "game",
            ],
        ),
        (
            Status::Backoff {
                wait_secs: 0,
                failures: 0,
            },
            "backoff",
            &["wait_secs", "failures"],
        ),
        (
            Status::Failed {
                reason: "r".into(),
                retry_in_secs: 0,
                failures: 0,
            },
            "failed",
            &["reason", "retry_in_secs", "failures"],
        ),
    ];
    for (status, state, fields) in cases {
        let v = serde_json::to_value(&status).unwrap();
        assert_eq!(v["state"], state, "{BREAKING}: status state renamed");
        assert_has_keys(&format!("status {state}"), &v, fields);
    }
}

#[test]
fn v1_update_outcome_json_is_unchanged() {
    let cases = [
        (UpdateOutcome::NoUpdate, "no_update", &[][..]),
        (
            UpdateOutcome::Notified {
                notification_sent: true,
            },
            "notified",
            &["notification_sent"],
        ),
        (UpdateOutcome::Applied, "applied", &[]),
        (
            UpdateOutcome::Failed { reason: "r".into() },
            "failed",
            &["reason"],
        ),
    ];
    for (outcome, name, fields) in cases {
        let v = serde_json::to_value(&outcome).unwrap();
        assert_eq!(v["outcome"], name, "{BREAKING}: update outcome renamed");
        assert_has_keys(&format!("update outcome {name}"), &v, fields);
    }
}

#[test]
fn v1_incident_kinds_are_unchanged() {
    use cerberus::db::incidents::Kind;
    // stored in the db and returned by /history; renaming one splits history
    let kinds = [
        (Kind::Start, "start"),
        (Kind::Crashed, "crashed"),
        (Kind::CleanExit, "clean_exit"),
        (Kind::HeartbeatLost, "heartbeat_lost"),
        (Kind::Admin, "admin"),
        (Kind::SpawnFailed, "spawn_failed"),
    ];
    for (kind, v1) in kinds {
        assert_eq!(kind.as_str(), v1, "{BREAKING}: incident kind renamed");
    }
}

// --- database -------------------------------------------------------------

// Migrations in a released version: name and sha256. Never edit or remove
// an entry; when cutting a release that adds migrations, append them here.
const RELEASED_MIGRATIONS: &[(&str, &str)] = &[
    // 1.0.0
    (
        "20260924121206_init.sql",
        "c1587594c733f154f4482c16f4b1b111fb8f489d851c90c5accf28017e60d848",
    ),
    (
        "20260924190000_incidents.sql",
        "7cde61e825a198a8da436d5c630db625c8f7331445ac0956ed54db69f60585e2",
    ),
    // 1.2.0
    (
        "20261206160000_rollback.sql",
        "f7cfe41cacdeff664a18ac2757235f4add651e665e1aee950a0cd4b25e2a0f5f",
    ),
    (
        "20261207090000_incident_output.sql",
        "976952d48d6c67936ef541453d420b82590237c1808a3146499bf910c529e5c7",
    ),
];

fn migration_files() -> Vec<String> {
    let mut files: Vec<String> = std::fs::read_dir("migrations")
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    files
}

#[test]
fn v1_released_migrations_are_unchanged() {
    let files = migration_files();
    for (name, sha) in RELEASED_MIGRATIONS {
        assert!(
            files.iter().any(|f| f == name),
            "{BREAKING}: released migration {name} was removed or renamed"
        );
        let sql = std::fs::read(Path::new("migrations").join(name)).unwrap();
        let got = hex::encode(sha2::Sha256::digest(&sql));
        assert_eq!(
            got, *sha,
            "{BREAKING}: released migration {name} was edited"
        );
    }
    // sqlx applies in version order; an older-dated file would run out of order
    let last_released = RELEASED_MIGRATIONS.last().unwrap().0;
    for file in &files {
        let released = RELEASED_MIGRATIONS.iter().any(|(n, _)| n == file);
        assert!(
            released || file.as_str() > last_released,
            "new migration {file} must sort after the last released one, {last_released}"
        );
    }
}

// Since 1.1 a build skips migrations it doesn't know (db::setup), so an older
// 1.x keeps working on a newer schema as long as the change only adds things.
#[test]
fn v1_new_migrations_are_additive() {
    for file in migration_files() {
        if RELEASED_MIGRATIONS.iter().any(|(n, _)| *n == file) {
            continue;
        }
        let sql = std::fs::read_to_string(Path::new("migrations").join(&file)).unwrap();
        for stmt in statements(&sql) {
            if let Some(why) = not_additive(&stmt) {
                panic!(
                    "{BREAKING}: {file} is not additive, an older 1.x can't use the result \
                     ({why}): {stmt}"
                );
            }
        }
    }
}

#[test]
fn additive_check_tells_safe_from_breaking() {
    for ok in [
        "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)",
        "create table if not exists notes (id integer)",
        "CREATE INDEX idx_incidents_kind ON incidents (instance_key, kind)",
        "ALTER TABLE servers ADD COLUMN pinned TEXT",
        "ALTER TABLE servers ADD COLUMN autostart INTEGER NOT NULL DEFAULT 1",
    ] {
        assert_eq!(not_additive(&normalize(ok)), None, "{ok}");
    }
    for bad in [
        "DROP TABLE incidents",
        "DROP INDEX idx_incidents_key_ts",
        "ALTER TABLE servers RENAME TO server",
        "ALTER TABLE servers RENAME COLUMN version TO build",
        "ALTER TABLE servers DROP COLUMN version",
        "ALTER TABLE servers ADD COLUMN owner TEXT NOT NULL",
        "CREATE UNIQUE INDEX u ON incidents (ts)",
        "UPDATE incidents SET kind = 'crash'",
        "DELETE FROM incidents",
    ] {
        assert!(not_additive(&normalize(bad)).is_some(), "{bad}");
    }
}

fn normalize(stmt: &str) -> String {
    stmt.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

fn statements(sql: &str) -> Vec<String> {
    let without_comments: String = sql
        .lines()
        .map(|l| l.split("--").next().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    without_comments
        .split(';')
        .map(normalize)
        .filter(|s| !s.is_empty())
        .collect()
}

fn not_additive(stmt: &str) -> Option<&'static str> {
    if stmt.starts_with("CREATE TABLE ") || stmt.starts_with("CREATE INDEX ") {
        return None;
    }
    if stmt.starts_with("CREATE UNIQUE INDEX ") {
        return Some("a unique index can reject rows an older version inserts");
    }
    if stmt.starts_with("ALTER TABLE ") && stmt.contains(" ADD COLUMN ") {
        if stmt.contains(" NOT NULL") && !stmt.contains(" DEFAULT ") {
            return Some("NOT NULL without DEFAULT breaks an older version's inserts");
        }
        return None;
    }
    Some("only CREATE TABLE, CREATE INDEX and ALTER TABLE ... ADD COLUMN are additive")
}

// --- HTTP API -------------------------------------------------------------

struct Daemon {
    base: String,
    http: reqwest::Client,
    _dir: tempfile::TempDir,
}

const ADMIN: &str = "admin-token";

impl Daemon {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("cerberus.toml");
        // autostart = false: nothing gets downloaded or spawned
        std::fs::write(
            &cfg_path,
            format!(
                r#"
                [database]
                file = "{db}"
                [admin]
                token = "{ADMIN}"
                [logging]
                level = "info"
                overrides = {{}}
                [servers.test]
                name = "Test"
                api.token = "game-token"
                update.type = "manifest"
                update.manifest_url = "https://example.invalid/manifest"
                autostart = false
                "#,
                db = dir.path().join("db.sqlite").display()
            ),
        )
        .unwrap();
        let cfg = from_file(&cfg_path).unwrap();
        let pool = db::setup(&cfg.database.file).await.unwrap();
        let watchdog = Arc::new(Watchdog::new(
            cfg.clone(),
            pool,
            "http://127.0.0.1:0".into(),
            cfg_path,
        ));
        let app = router(AppState {
            watchdog,
            admin_token: Some(ADMIN.into()),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            base,
            http: reqwest::Client::new(),
            _dir: dir,
        }
    }

    async fn get(&self, path: &str) -> reqwest::Response {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(ADMIN)
            .send()
            .await
            .unwrap()
    }

    async fn post(&self, path: &str) -> reqwest::Response {
        self.http
            .post(format!("{}{path}", self.base))
            .bearer_auth(ADMIN)
            .send()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn v1_routes_still_exist() {
    let d = Daemon::start().await;
    // every per-instance route answers "unknown instance" for a bad key,
    // which an unrouted path or a wrong method never does
    let routes = [
        ("GET", "/instances/nope/status"),
        ("POST", "/instances/nope/start"),
        ("POST", "/instances/nope/stop"),
        ("POST", "/instances/nope/restart"),
        ("POST", "/instances/nope/restart-at-round-end"),
        ("POST", "/instances/nope/cancel-restart"),
        ("POST", "/instances/nope/force-restart"),
        ("POST", "/instances/nope/silence"),
        ("POST", "/instances/nope/unsilence"),
        ("GET", "/instances/nope/history"),
        ("GET", "/instances/nope/logs"),
        ("POST", "/instances/nope/update"),
    ];
    for (method, path) in routes {
        let res = match method {
            "GET" => d.get(path).await,
            _ => d.post(path).await,
        };
        let status = res.status();
        let body = res.text().await.unwrap();
        assert!(
            status == 404 && body == "unknown instance",
            "{BREAKING}: {method} {path} is gone ({status} {body:?})"
        );
    }

    // the game server's heartbeat, with its basic key:token auth
    let res = d
        .http
        .post(format!("{}/server_api/test/ping", d.base))
        .basic_auth("test", Some("game-token"))
        .send()
        .await
        .unwrap();
    assert!(
        res.status().is_success(),
        "{BREAKING}: game ping is gone ({})",
        res.status()
    );

    // Robust.Cdn notifies updates with the same basic auth
    let res = d
        .http
        .post(format!("{}/instances/nope/update", d.base))
        .basic_auth("nope", Some("x"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404, "{BREAKING}: basic-auth update is gone");

    assert_eq!(
        d.http
            .get(format!("{}/health", d.base))
            .send()
            .await
            .unwrap()
            .status(),
        200,
        "{BREAKING}: /health"
    );
}

#[tokio::test]
async fn v1_api_responses_keep_their_fields() {
    let d = Daemon::start().await;

    let list: Value = d.get("/instances").await.json().await.unwrap();
    let entry = &list.as_array().expect("/instances is a list")[0];
    assert_has_keys("/instances entry", entry, &["key", "name", "state"]);

    let status: Value = d.get("/instances/test/status").await.json().await.unwrap();
    assert_has_keys(
        "/instances/{key}/status",
        &status,
        &["key", "name", "state"],
    );
    assert_eq!(status["state"], "stopped");

    let history: Value = d
        .get("/instances/test/history?limit=5")
        .await
        .json()
        .await
        .unwrap();
    assert!(history.is_array(), "{BREAKING}: /history is not a list");

    let reload: Value = d.post("/reload").await.json().await.unwrap();
    assert_has_keys(
        "/reload",
        &reload,
        &["applied", "added_ignored", "removed_ignored", "silenced"],
    );

    // admin routes still refuse a missing or wrong token
    let res = d
        .http
        .get(format!("{}/instances", d.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401, "{BREAKING}: admin auth changed");
}

#[tokio::test]
async fn v1_metrics_still_exist() {
    let d = Daemon::start().await;
    let res = d
        .http
        .get(format!("{}/metrics", d.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body = res.text().await.unwrap();
    let metrics = HashMap::from([
        ("cerberus_build_info", "version=\""),
        ("cerberus_instance_up", "key=\"test\""),
        ("cerberus_instance_uptime_seconds", "key=\"test\""),
        ("cerberus_instance_last_ping_seconds", "key=\"test\""),
        ("cerberus_instance_backoff_seconds", "key=\"test\""),
        ("cerberus_instance_failures", "key=\"test\""),
        ("cerberus_instance_silenced", "key=\"test\""),
        ("cerberus_instance_starts_total", "key=\"test\""),
        ("cerberus_instance_crashes_total", "key=\"test\""),
        ("cerberus_instance_clean_exits_total", "key=\"test\""),
        ("cerberus_instance_heartbeat_lost_total", "key=\"test\""),
    ]);
    for (name, label) in metrics {
        let sample = format!("{name}{{{label}");
        assert!(
            body.contains(&sample),
            "{BREAKING}: metric {name} with label {label} is gone; dashboards and alerts use it"
        );
    }
}
