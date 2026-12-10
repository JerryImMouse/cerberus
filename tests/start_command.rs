#![cfg(all(unix, feature = "daemon"))]

use std::{
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const TOKEN: &str = "4f1c9e0b7d2a6e83c5b1f0a9d8e7c6b5";

struct Daemon {
    child: Child,
    port: u16,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

// a daemon running one server whose every start appends a line to `starts`
fn daemon(dir: &Path) -> Daemon {
    let script = dir.join("server.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\ntrap 'exit 0' TERM\necho $$ >> starts\nwhile :; do sleep 0.1; done\n",
    )
    .unwrap();
    let port = free_port();
    std::fs::write(
        dir.join("cerberus.toml"),
        format!(
            r#"
            database.file = "db.sqlite"
            logging = {{ level = "info", overrides = {{}} }}
            admin = {{ bind = "127.0.0.1:{port}", token = "{TOKEN}" }}
            [servers.a]
            name = "a"
            api.token = "t"
            run_command = "{}"
            update.type = "manifest"
            update.manifest_url = "https://example.com/manifest"
            "#,
            script.display()
        ),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("instances/a/bin")).unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let db = cerberus::db::setup(dir.join("db.sqlite")).await.unwrap();
        cerberus::db::server::set_installed(&db, "a", "v1", None)
            .await
            .unwrap();
        db.close().await;
    });
    let child = Command::new(env!("CARGO_BIN_EXE_cerberus"))
        .args(["--config", "cerberus.toml", "daemon"])
        .current_dir(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Daemon { child, port }
}

fn starts(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("instances/a/starts"))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn wait_for_starts(dir: &Path, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while starts(dir) < n {
        assert!(Instant::now() < deadline, "server never started");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn cli(d: &Daemon, args: &[&str]) {
    let api = format!("http://127.0.0.1:{}", d.port);
    let status = Command::new(env!("CARGO_BIN_EXE_cerberus"))
        .args(["--api", &api, "--token", TOKEN])
        .args(args)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "cerberus {args:?} failed");
}

#[test]
fn start_leaves_a_running_server_alone() {
    let dir = tempfile::tempdir().unwrap();
    let d = daemon(dir.path());
    wait_for_starts(dir.path(), 1);

    cli(&d, &["start", "a"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(starts(dir.path()), 1, "start restarted a running server");

    // and still starts a stopped one
    cli(&d, &["stop", "a"]);
    cli(&d, &["start", "a"]);
    wait_for_starts(dir.path(), 2);
}
