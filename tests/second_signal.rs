#![cfg(all(unix, feature = "daemon"))]

use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};

fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn alive(pid: i32) -> bool {
    kill(Pid::from_raw(pid), None).is_ok()
}

// kills what the test started even when an assertion fails
#[derive(Default)]
struct Reaper(Vec<i32>);

impl Drop for Reaper {
    fn drop(&mut self) {
        for &pid in &self.0 {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn write_stubborn_server(dir: &Path) {
    let script = dir.join("server.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\ntrap '' TERM\necho $$ > server.pid\nwhile :; do sleep 0.1; done\n",
    )
    .unwrap();
    let toml = format!(
        r#"
        database.file = "db.sqlite"
        logging = {{ level = "info", overrides = {{}} }}
        admin = {{ bind = "127.0.0.1:{port}", token = "4f1c9e0b7d2a6e83c5b1f0a9d8e7c6b5" }}
        [servers.a]
        name = "a"
        api.token = "t"
        run_command = "{script}"
        update.type = "manifest"
        update.manifest_url = "https://example.com/manifest"
        "#,
        port = free_port(),
        script = script.display(),
    );
    std::fs::write(dir.join("cerberus.toml"), toml).unwrap();
    std::fs::create_dir_all(dir.join("instances/a/bin")).unwrap();
}

#[test]
fn second_signal_exits_now_and_takes_servers_down() {
    let dir = tempfile::tempdir().unwrap();
    write_stubborn_server(dir.path());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let db = cerberus::db::setup(dir.path().join("db.sqlite"))
            .await
            .unwrap();
        cerberus::db::server::set_installed(&db, "a", "v1", None)
            .await
            .unwrap();
        db.close().await;
    });

    let mut daemon = Command::new(env!("CARGO_BIN_EXE_cerberus"))
        .args(["--config", "cerberus.toml", "daemon"])
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let daemon_pid = Pid::from_raw(daemon.id() as i32);
    let mut reaper = Reaper::default();
    reaper.0.push(daemon_pid.as_raw());

    let pid_file = dir.path().join("instances/a/server.pid");
    wait_until("the server to start", Duration::from_secs(10), || {
        std::fs::read_to_string(&pid_file).is_ok_and(|s| s.ends_with('\n'))
    });
    let server: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    reaper.0.push(server);

    // without api.port the server gets SIGTERM, ignores it and has 30s of grace
    kill(daemon_pid, Signal::SIGTERM).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(daemon.try_wait().unwrap().is_none(), "still draining");

    kill(daemon_pid, Signal::SIGTERM).unwrap();
    wait_until("the daemon to exit", Duration::from_secs(5), || {
        daemon.try_wait().unwrap().is_some()
    });
    wait_until("the server to die", Duration::from_secs(5), || {
        !alive(server)
    });
}
