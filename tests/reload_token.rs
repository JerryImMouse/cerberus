//! A running server keeps the token it was started with; a reload that
//! changes api.token must not get it killed for missing heartbeats.
#![cfg(all(unix, feature = "daemon"))]

use std::{
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const ADMIN: &str = "4f1c9e0b7d2a6e83c5b1f0a9d8e7c6b5";

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn config(script: &Path, port: u16, token: &str) -> String {
    format!(
        r#"
        database.file = "db.sqlite"
        logging = {{ level = "info", overrides = {{}} }}
        admin = {{ bind = "127.0.0.1:{port}", token = "{ADMIN}" }}
        [servers.a]
        name = "a"
        api.token = "{token}"
        heartbeat_timeout = 2
        run_command = "{}"
        update.type = "manifest"
        update.manifest_url = "https://example.com/manifest"
        "#,
        script.display()
    )
}

fn starts(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("instances/a/starts"))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

#[test]
fn reloading_a_new_token_keeps_the_running_server() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("server.sh");
    // pings like Robust does, with the token it was started with
    std::fs::write(
        &script,
        "#!/bin/sh\ntrap 'exit 0' TERM\necho $$ >> starts\n\
         while :; do\n\
           curl -sf -X POST -u \"a:$ROBUST_CVAR_watchdog__token\" \
             \"$(echo \"$@\" | sed 's/.*watchdog.baseUrl=\\([^ ]*\\).*/\\1/')/server_api/a/ping\" >/dev/null\n\
           sleep 0.5\n\
         done\n",
    )
    .unwrap();
    let port = free_port();
    std::fs::write(
        dir.path().join("cerberus.toml"),
        config(&script, port, "old-token"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("instances/a/bin")).unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let db = cerberus::db::setup(dir.path().join("db.sqlite"))
            .await
            .unwrap();
        cerberus::db::server::set_installed(&db, "a", "v1", None)
            .await
            .unwrap();
        db.close().await;
    });
    let _daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_cerberus"))
            .args(["--config", "cerberus.toml", "daemon"])
            .current_dir(dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while starts(dir.path()) == 0 {
        assert!(Instant::now() < deadline, "server never started");
        std::thread::sleep(Duration::from_millis(50));
    }

    std::fs::write(
        dir.path().join("cerberus.toml"),
        config(&script, port, "new-token"),
    )
    .unwrap();
    let api = format!("http://127.0.0.1:{port}");
    let reload = Command::new(env!("CARGO_BIN_EXE_cerberus"))
        .args(["--api", &api, "--token", ADMIN, "reload"])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(reload.success());

    // heartbeats are checked every 5s against a 2s timeout
    std::thread::sleep(Duration::from_secs(8));
    assert_eq!(
        starts(dir.path()),
        1,
        "the server was killed after the reload"
    );
}
