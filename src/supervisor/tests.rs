#![cfg(unix)]

use std::{sync::atomic::Ordering, time::Duration};

use tokio::time::sleep;

use super::{Status, UpdateOutcome};
use crate::db::{self, incidents::Kind};

mod harness {
    use std::{
        collections::{HashMap, HashSet},
        os::unix::process::ExitStatusExt,
        path::PathBuf,
        process::ExitStatus,
        sync::{
            Arc, Mutex as StdMutex, RwLock as StdRwLock,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use tokio::time::sleep;

    use crate::{
        config::ServerConfig,
        db,
        instances::{IResult, InstanceHandle, InstanceProvider, InstanceSpec, OutputTail},
        notify::{Event, Notifier},
        supervisor::{Providers, Status, Supervisor},
        updates::{UResult, UpdateError, UpdatePolicy, UpdateProvider},
    };

    // a process that runs until it is stopped, killed or crashed
    #[derive(Default)]
    pub struct FakeInstances {
        pub spawns: AtomicUsize,
        pub broken: AtomicBool,
        // how each process ended: "sigterm", "sigkill" or "crash"
        pub ended_by: Arc<StdMutex<Vec<&'static str>>>,
        crash: StdMutex<Option<tokio_util::sync::CancellationToken>>,
        output: StdMutex<Option<Arc<OutputTail>>>,
        running: StdMutex<Option<tokio_util::sync::CancellationToken>>,
        pub dump_hangs: AtomicBool,
        pub dumps: StdMutex<Vec<(PathBuf, crate::config::DumpType, bool)>>,
    }

    impl FakeInstances {
        pub fn print(&self, lines: &[&str]) {
            let output = self.output.lock().unwrap();
            let output = output.as_ref().expect("nothing running");
            for line in lines {
                output.push(line);
            }
        }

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
            if !spec.cwd.join("bin").is_dir() {
                return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
            }
            let n = self.spawns.fetch_add(1, Ordering::SeqCst);
            let stop = tokio_util::sync::CancellationToken::new();
            let kill = tokio_util::sync::CancellationToken::new();
            let crash = tokio_util::sync::CancellationToken::new();
            *self.crash.lock().unwrap() = Some(crash.clone());
            *self.running.lock().unwrap() = Some(kill.clone());
            let (s, k) = (stop.clone(), kill.clone());
            let ended_by = self.ended_by.clone();
            let output = OutputTail::new(spec.output_lines);
            *self.output.lock().unwrap() = Some(output.clone());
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
                output,
            })
        }

        async fn dump(
            &self,
            _pid: u32,
            _tmpdir: Option<&str>,
            path: &std::path::Path,
            kind: crate::config::DumpType,
        ) -> std::io::Result<()> {
            let alive = self
                .running
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|k| !k.is_cancelled());
            self.dumps
                .lock()
                .unwrap()
                .push((path.to_path_buf(), kind, alive));
            if self.dump_hangs.load(Ordering::SeqCst) {
                std::fs::write(path, "partial")?;
                std::future::pending::<()>().await;
            }
            std::fs::write(path, "dump")
        }
    }

    #[derive(Default)]
    pub struct FakeUpdater {
        pub latest: StdMutex<Option<String>>,
        pub manifest_down: AtomicBool,
        pub download_broken: AtomicBool,
        // downloads take 5s
        pub slow: AtomicBool,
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

    impl FakeUpdater {
        // any pinned version exists; the manifest's newest one is "latest"
        fn target(&self, policy: &UpdatePolicy) -> UResult<Option<String>> {
            let latest = self.manifest()?;
            if let Some(pin) = &policy.pin {
                return Ok(Some(pin.clone()));
            }
            Ok(latest.filter(|l| Some(l) != policy.skip.as_ref()))
        }
    }

    #[async_trait::async_trait]
    impl UpdateProvider for FakeUpdater {
        async fn check_for_updates(
            &self,
            current: Option<String>,
            policy: &UpdatePolicy,
        ) -> UResult<bool> {
            let target = self.target(policy)?;
            Ok(target.is_some() && target != current)
        }
        async fn run_update(
            &self,
            current: Option<String>,
            policy: &UpdatePolicy,
            path: PathBuf,
            cancel: &tokio_util::sync::CancellationToken,
        ) -> UResult<Option<String>> {
            let target = self.target(policy)?.filter(|t| Some(t) != current.as_ref());
            let Some(version) = &target else {
                return Ok(None);
            };
            if self.slow.load(Ordering::SeqCst) {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                    _ = cancel.cancelled() => return Err(UpdateError::Cancelled),
                }
            }
            if self.download_broken.load(Ordering::SeqCst) {
                return Err(UpdateError::HashMismatch {
                    expected: "a".into(),
                    got: "b".into(),
                });
            }
            install_build(&path, version);
            Ok(target)
        }
    }

    // what the manifest provider leaves on disk: the build, plus the one it
    // replaced as bin.prev
    pub fn install_build(bin: &std::path::Path, version: &str) {
        if bin.exists() {
            let prev = bin.with_file_name("bin.prev");
            let _ = std::fs::remove_dir_all(&prev);
            std::fs::rename(bin, prev).unwrap();
        }
        std::fs::create_dir_all(bin).unwrap();
        std::fs::write(bin.join("version"), version).unwrap();
    }

    pub struct Harness {
        pub sup: Supervisor,
        pub instances: Arc<FakeInstances>,
        pub updater: Arc<FakeUpdater>,
        pub dir: tempfile::TempDir,
        events: StdMutex<tokio::sync::mpsc::Receiver<Event>>,
    }

    impl Harness {
        // `installed` seeds the db and the files as if that version were already downloaded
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
                install_build(&dir.path().join("instances/test/bin"), v);
            }
            let server: ServerConfig = toml::from_str(&format!(
                "name = \"x\"\napi.token = \"t\"\nupdate.type = \"manifest\"\n\
                 update.manifest_url = \"https://example.com/manifest\"\n{extra_cfg}"
            ))
            .unwrap();
            let instances = Arc::new(FakeInstances::default());
            let updater = Arc::new(FakeUpdater::default());
            prepare(&instances, &updater);
            let (notifier, events) = Notifier::capture();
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
                    instance_root: dir.path().join("instances"),
                    notifier,
                },
            );
            Self {
                sup,
                instances,
                updater,
                dir,
                events: StdMutex::new(events),
            }
        }

        pub fn ended_by(&self) -> Vec<&'static str> {
            self.instances.ended_by.lock().unwrap().clone()
        }

        pub fn on_disk(&self, dir: &str) -> Option<String> {
            std::fs::read_to_string(
                self.dir
                    .path()
                    .join("instances/test")
                    .join(dir)
                    .join("version"),
            )
            .ok()
        }

        pub fn notified(&self) -> Vec<(crate::config::EventKind, String)> {
            let mut events = self.events.lock().unwrap();
            let mut out = Vec::new();
            while let Ok(e) = events.try_recv() {
                out.push((e.kind, e.text));
            }
            out
        }

        pub fn spawns(&self) -> usize {
            self.instances.spawns.load(Ordering::SeqCst)
        }

        pub async fn installed(&self) -> Option<String> {
            self.sup.inner.current_version().await.unwrap()
        }

        pub async fn wait_for(&self, what: &str, pred: impl Fn(&Status) -> bool) {
            self.wait_within(5, what, pred).await
        }

        pub async fn wait_within(&self, secs: u64, what: &str, pred: impl Fn(&Status) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(secs);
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

#[tokio::test]
async fn autostart_runs_and_stop_stops() {
    let h = harness::Harness::new("", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    h.sup.stop().await.unwrap();
    assert!(harness::stopped(&h.sup.status().await));
    assert_eq!(h.spawns(), 1);
}

#[tokio::test]
async fn reload_applies_the_display_name() {
    let h = harness::Harness::new("autostart = false", Some("v1")).await;
    let renamed: crate::config::ServerConfig = toml::from_str(
        "name = \"renamed\"\napi.token = \"t\"\nupdate.type = \"manifest\"\n\
         update.manifest_url = \"https://example.com/manifest\"",
    )
    .unwrap();
    h.sup.apply_config(renamed);
    assert_eq!(h.sup.display_name(), "renamed");
}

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

#[tokio::test]
async fn failed_queued_update_is_retried_on_next_exit() {
    let h = harness::Harness::new("", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    h.updater.set_latest("v2");
    h.updater.download_broken.store(true, Ordering::SeqCst);
    let outcome = h.sup.update().await.unwrap();
    assert!(
        matches!(outcome, UpdateOutcome::Notified { .. }),
        "{outcome:?}"
    );

    // the download fails on this exit, so the old build comes back up
    h.sup.force_restart().await.unwrap();
    h.wait_for("running v1", harness::running).await;
    assert_eq!(h.installed().await.as_deref(), Some("v1"));

    // the operator was told it applies on exit, so it still has to
    h.updater.download_broken.store(false, Ordering::SeqCst);
    h.sup.force_restart().await.unwrap();
    h.wait_for("running v2", harness::running).await;
    assert_eq!(h.installed().await.as_deref(), Some("v2"));
}

#[tokio::test]
async fn commands_do_not_cut_backoff_short() {
    let h = harness::Harness::new("restart_min_secs = 2\nrestart_max_secs = 2", Some("v1")).await;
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

#[tokio::test]
async fn restart_during_backoff_starts_now() {
    let h = harness::Harness::new("restart_min_secs = 30\nrestart_max_secs = 30", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    h.instances.crash();
    h.wait_for("backoff", harness::backing_off).await;
    h.sup.restart(None).await.unwrap();
    h.wait_for("running", harness::running).await;
    assert_eq!(h.spawns(), 2);
}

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

#[tokio::test]
async fn kill_and_force_restart_still_sigkill() {
    let h = harness::Harness::new("", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    h.sup.force_restart().await.unwrap();
    h.wait_for("running again", harness::running).await;
    h.sup.kill().await.unwrap();
    assert_eq!(h.ended_by(), ["sigkill", "sigkill"]);
}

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

#[tokio::test]
async fn missing_install_is_reinstalled() {
    // the db remembers v1, but its files are gone (volume recreated, daemon
    // started from another directory, crash in the middle of a swap)
    let h = harness::Harness::new("autostart = false", Some("v1")).await;
    std::fs::remove_dir_all(h.dir.path().join("instances/test/bin")).unwrap();
    h.updater.set_latest("v1");

    h.sup.restart(None).await.unwrap();
    h.wait_for("running", harness::running).await;
    assert_eq!(h.installed().await.as_deref(), Some("v1"));
    assert!(h.dir.path().join("instances/test/bin").is_dir());
}

fn running_version(s: &Status, want: &str) -> bool {
    matches!(s, Status::Running { version, .. } if version == want)
}

#[tokio::test]
async fn update_keeps_the_previous_build_and_rollback_restores_it() {
    let h = harness::Harness::new("autostart = false", Some("v1")).await;
    h.updater.set_latest("v2");
    assert!(matches!(
        h.sup.update().await.unwrap(),
        UpdateOutcome::Applied
    ));
    assert_eq!(h.on_disk("bin.prev").as_deref(), Some("v1"));

    let rollback = h.sup.rollback().await.unwrap();
    assert_eq!((rollback.from.as_str(), rollback.to.as_str()), ("v2", "v1"));
    assert_eq!(h.installed().await.as_deref(), Some("v1"));
    assert_eq!(h.on_disk("bin").as_deref(), Some("v1"));
    assert_eq!(h.on_disk("bin.prev").as_deref(), Some("v2"));
    let builds = h.sup.builds().await;
    assert_eq!(builds.previous.as_deref(), Some("v2"));
    assert_eq!(builds.skipped.as_deref(), Some("v2"));
    assert!(harness::stopped(&h.sup.status().await));
    assert_eq!(h.spawns(), 0);

    assert!(matches!(
        h.sup.update().await.unwrap(),
        UpdateOutcome::NoUpdate
    ));
    h.updater.set_latest("v3");
    assert!(matches!(
        h.sup.update().await.unwrap(),
        UpdateOutcome::Applied
    ));
    assert_eq!(h.on_disk("bin").as_deref(), Some("v3"));
    assert_eq!(h.sup.incident_total(Kind::Rollback).await, Some(1));
}

#[tokio::test]
async fn rollback_restarts_a_running_server_on_the_previous_build() {
    let h = harness::Harness::new("autostart = false", Some("v1")).await;
    h.updater.set_latest("v2");
    h.sup.update().await.unwrap();
    h.sup.restart(None).await.unwrap();
    h.wait_for("running v2", |s| running_version(s, "v2")).await;

    h.sup.rollback().await.unwrap();
    h.wait_for("running v1", |s| running_version(s, "v1")).await;
    // stopped the normal way before the files moved
    assert_eq!(h.ended_by(), ["sigterm"]);
    assert_eq!(h.on_disk("bin").as_deref(), Some("v1"));
}

#[tokio::test]
async fn rollback_without_a_previous_build_changes_nothing() {
    let h = harness::Harness::new("", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    let err = h.sup.rollback().await.unwrap_err();
    assert!(matches!(err, super::SupervisorError::Rollback(_)), "{err}");
    sleep(Duration::from_millis(100)).await;
    assert!(running_version(&h.sup.status().await, "v1"));
    assert_eq!(h.spawns(), 1);
}

#[tokio::test]
async fn pin_is_installed_on_start_and_blocks_rollback() {
    let h = harness::Harness::new("update.pin = \"v0\"", Some("v1")).await;
    h.updater.set_latest("v2");
    h.wait_for("running the pinned build", |s| running_version(s, "v0"))
        .await;
    assert_eq!(h.sup.builds().await.pinned.as_deref(), Some("v0"));
    assert!(matches!(
        h.sup.update().await.unwrap(),
        UpdateOutcome::NoUpdate
    ));
    assert!(h.sup.rollback().await.is_err());
    assert_eq!(h.spawns(), 1);
}

#[tokio::test]
async fn failing_new_build_is_rolled_back_automatically() {
    let h = harness::Harness::new(
        "autostart = false\nupdate.auto_rollback_after = 2\nrestart_min_secs = 1\nrestart_max_secs = 1",
        Some("v1"),
    )
    .await;
    h.updater.set_latest("v2");
    h.sup.update().await.unwrap();
    h.sup.restart(None).await.unwrap();

    h.wait_for("running v2", |s| running_version(s, "v2")).await;
    h.instances.crash();
    h.wait_for("backoff", harness::backing_off).await;
    h.wait_for("running v2 again", |s| running_version(s, "v2"))
        .await;
    h.instances.crash();
    // the second failure rolls back and starts right away, no backoff
    h.wait_for("running v1", |s| running_version(s, "v1")).await;
    let builds = h.sup.builds().await;
    assert_eq!(builds.skipped.as_deref(), Some("v2"));
    assert_eq!(h.sup.incident_total(Kind::Rollback).await, Some(1));
}

#[tokio::test]
async fn build_that_stayed_up_is_not_rolled_back() {
    let h = harness::Harness::new(
        "autostart = false\nupdate.auto_rollback_after = 1\nhealthy_after_secs = 0",
        Some("v1"),
    )
    .await;
    h.updater.set_latest("v2");
    h.sup.update().await.unwrap();
    h.sup.restart(None).await.unwrap();
    h.wait_for("running v2", |s| running_version(s, "v2")).await;
    // let the first heartbeat tick see it as healthy
    sleep(Duration::from_millis(100)).await;
    h.instances.crash();
    h.wait_for("backoff", harness::backing_off).await;
    assert_eq!(h.installed().await.as_deref(), Some("v2"));
    assert_eq!(h.sup.incident_total(Kind::Rollback).await, Some(0));
}

async fn last_incident(h: &harness::Harness) -> db::incidents::Incident {
    db::incidents::list_recent(h.sup.db(), "test", 1)
        .await
        .unwrap()
        .remove(0)
}

#[tokio::test]
async fn crash_keeps_the_last_output_lines() {
    let h = harness::Harness::new("crash_output_lines = 2", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    h.instances
        .print(&["loading map", "NullReferenceException", "  at Foo()"]);
    h.instances.crash();
    h.wait_for("backoff", harness::backing_off).await;
    let crash = last_incident(&h).await;
    assert_eq!(crash.kind, "crashed");
    assert_eq!(
        crash.output.as_deref(),
        Some("NullReferenceException\n  at Foo()")
    );
}

#[tokio::test]
async fn lost_heartbeat_keeps_the_last_output_lines() {
    let h = harness::Harness::new("heartbeat_timeout = 1", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    // a ping skips the boot grace, so the next check (every 5s) finds it stale
    h.sup.record_ping().await;
    h.instances.print(&["deadlock?"]);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    // the start is recorded just after the state turns running, so the
    // history can still be empty here
    loop {
        let recent = db::incidents::list_recent(h.sup.db(), "test", 1)
            .await
            .unwrap();
        if recent.first().is_some_and(|i| i.kind == "heartbeat_lost") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "heartbeat never lost");
        sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(last_incident(&h).await.output.as_deref(), Some("deadlock?"));
}

#[tokio::test]
async fn crash_output_can_be_turned_off() {
    let h = harness::Harness::new("crash_output_lines = 0", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    h.instances.print(&["secret stuff"]);
    h.instances.crash();
    h.wait_for("backoff", harness::backing_off).await;
    assert_eq!(last_incident(&h).await.output, None);
}

use crate::config::EventKind;

fn kinds(events: &[(EventKind, String)]) -> Vec<EventKind> {
    events.iter().map(|(k, _)| *k).collect()
}

#[tokio::test]
async fn crash_loop_is_reported_three_times_then_muted() {
    let h = harness::Harness::new("restart_min_secs = 1\nrestart_max_secs = 1", Some("v1")).await;
    for _ in 0..4 {
        h.wait_for("running", harness::running).await;
        h.instances.crash();
        h.wait_for("backoff", harness::backing_off).await;
    }
    let events = h.notified();
    assert_eq!(kinds(&events), [EventKind::Crashed; 3]);
    assert!(
        events[0].1.starts_with("Exited with exit status: 1 after"),
        "{}",
        events[0].1
    );
    assert!(
        events[2].1.contains("muting until it recovers"),
        "{}",
        events[2].1
    );
}

#[tokio::test]
async fn recovery_is_reported_once_it_stays_up() {
    let h = harness::Harness::new("healthy_after_secs = 0", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    // a healthy run without failures before it says nothing
    sleep(Duration::from_millis(100)).await;
    assert!(h.notified().is_empty());

    h.instances.crash();
    h.wait_for("backoff", harness::backing_off).await;
    h.wait_for("running again", harness::running).await;
    sleep(Duration::from_millis(100)).await;
    let events = h.notified();
    assert_eq!(kinds(&events), [EventKind::Crashed, EventKind::Recovered]);
    assert!(events[1].1.contains("after 1 failure"), "{}", events[1].1);
}

#[tokio::test]
async fn updates_and_rollbacks_are_reported() {
    let h = harness::Harness::new("autostart = false", Some("v1")).await;
    h.updater.set_latest("v2");
    h.sup.update().await.unwrap();
    h.sup.rollback().await.unwrap();
    h.updater.set_latest("v3");
    h.updater.download_broken.store(true, Ordering::SeqCst);
    h.sup.update().await.unwrap();
    let events = h.notified();
    assert_eq!(
        kinds(&events),
        [
            EventKind::UpdateInstalled,
            EventKind::RolledBack,
            EventKind::UpdateFailed
        ]
    );
    assert_eq!(events[0].1, "v1 → v2");
    assert!(
        events[1].1.starts_with("v2 → v1, by an operator"),
        "{}",
        events[1].1
    );
}

#[tokio::test]
async fn failed_start_is_reported() {
    let h = harness::Harness::with("", Some("v1"), |i, _| {
        i.broken.store(true, Ordering::SeqCst);
    })
    .await;
    h.wait_for("failed", harness::failed).await;
    let events = h.notified();
    assert_eq!(kinds(&events), [EventKind::StartFailed]);
    assert!(events[0].1.contains("binary is broken"), "{}", events[0].1);
}

#[tokio::test]
async fn start_runs_a_stopped_or_backing_off_server_and_leaves_a_running_one() {
    let h = harness::Harness::new(
        "autostart = false\nrestart_min_secs = 30\nrestart_max_secs = 30",
        Some("v1"),
    )
    .await;
    h.sup.start().await.unwrap();
    h.wait_for("running", harness::running).await;
    h.sup.start().await.unwrap();
    sleep(Duration::from_millis(100)).await;
    assert_eq!(h.spawns(), 1);
    assert!(h.ended_by().is_empty());

    h.instances.crash();
    h.wait_for("backoff", harness::backing_off).await;
    h.sup.start().await.unwrap();
    h.wait_for("running again", harness::running).await;
    assert_eq!(h.spawns(), 2);
}

fn updating(s: &Status) -> bool {
    matches!(s, Status::Updating)
}

#[tokio::test]
async fn stop_during_an_install_answers_at_once_and_keeps_the_server_down() {
    let h = harness::Harness::with("", None, |_, u| {
        u.set_latest("v1");
        u.slow.store(true, Ordering::SeqCst);
    })
    .await;
    h.wait_for("installing", updating).await;

    tokio::time::timeout(Duration::from_secs(1), h.sup.stop())
        .await
        .expect("stop waited for the download")
        .unwrap();
    assert!(harness::stopped(&h.sup.status().await));
    sleep(Duration::from_millis(100)).await;
    assert_eq!(h.spawns(), 0);

    h.updater.slow.store(false, Ordering::SeqCst);
    h.sup.start().await.unwrap();
    h.wait_for("running", harness::running).await;
    assert_eq!(h.installed().await.as_deref(), Some("v1"));
}

#[tokio::test]
async fn shutdown_during_an_install_does_not_wait_for_it() {
    let h = harness::Harness::with("", None, |_, u| {
        u.set_latest("v1");
        u.slow.store(true, Ordering::SeqCst);
    })
    .await;
    h.wait_for("installing", updating).await;
    tokio::time::timeout(Duration::from_secs(1), h.sup.shutdown())
        .await
        .expect("shutdown waited for the download")
        .unwrap();
    assert_eq!(h.spawns(), 0);
}

#[tokio::test]
async fn queued_update_interrupted_by_stop_stays_queued() {
    let h = harness::Harness::new("restart_min_secs = 1\nrestart_max_secs = 1", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    h.updater.set_latest("v2");
    assert!(matches!(
        h.sup.update().await.unwrap(),
        UpdateOutcome::Notified { .. }
    ));
    h.updater.slow.store(true, Ordering::SeqCst);
    h.instances.crash();
    h.wait_for("installing the queued update", updating).await;
    tokio::time::timeout(Duration::from_secs(1), h.sup.stop())
        .await
        .expect("stop waited for the download")
        .unwrap();
    assert_eq!(h.installed().await.as_deref(), Some("v1"));

    h.updater.slow.store(false, Ordering::SeqCst);
    h.sup.start().await.unwrap();
    h.wait_for("running v2", |s| running_version(s, "v2")).await;
}

#[tokio::test]
async fn an_old_token_is_accepted_only_until_the_server_restarts() {
    let h = harness::Harness::new("", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    assert_eq!(h.sup.accepted_tokens(), ["t"]);

    let rotated: crate::config::ServerConfig = toml::from_str(
        "name = \"x\"\napi.token = \"rotated\"\nupdate.type = \"manifest\"\n\
         update.manifest_url = \"https://example.com/manifest\"",
    )
    .unwrap();
    h.sup.apply_config(rotated);
    // the running process still only knows "t"
    assert_eq!(h.sup.accepted_tokens(), ["rotated", "t"]);

    h.sup.restart(None).await.unwrap();
    h.wait_for("running again", harness::running).await;
    assert_eq!(h.sup.accepted_tokens(), ["rotated"]);
}

#[tokio::test]
async fn requests_to_the_server_use_the_token_it_was_started_with() {
    type Fake = std::sync::Arc<harness::FakeInstances>;
    let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let server: std::sync::Arc<std::sync::OnceLock<Fake>> = Default::default();
    let (record, exit) = (seen.clone(), server.clone());
    // a game server that shuts down when asked
    let app = axum::Router::new().route(
        "/shutdown",
        axum::routing::post(move |headers: axum::http::HeaderMap| async move {
            let token = headers["WatchdogToken"].to_str().unwrap().to_string();
            record.lock().unwrap().push(token);
            exit.get().unwrap().crash();
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await });

    let h = harness::Harness::new(&format!("api.port = {port}"), Some("v1")).await;
    let _ = server.set(h.instances.clone());
    h.wait_for("running", harness::running).await;
    let rotated: crate::config::ServerConfig = toml::from_str(&format!(
        "name = \"x\"\napi.token = \"rotated\"\napi.port = {port}\nupdate.type = \"manifest\"\n\
         update.manifest_url = \"https://example.com/manifest\""
    ))
    .unwrap();
    h.sup.apply_config(rotated);
    h.sup.restart(None).await.unwrap();
    h.wait_for("running again", harness::running).await;
    // the restarted process got the new token, and so does the next request
    h.sup.restart(None).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), ["t", "rotated"]);
}

// A game server API: /status reports a round in progress until `end_round`,
// and /shutdown makes the running process exit, the way Robust does.
struct FakeGame {
    port: u16,
    in_round: std::sync::Arc<std::sync::atomic::AtomicBool>,
    instances: std::sync::Arc<std::sync::OnceLock<std::sync::Arc<harness::FakeInstances>>>,
}

impl FakeGame {
    async fn start() -> Self {
        let in_round = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let instances: std::sync::Arc<std::sync::OnceLock<std::sync::Arc<harness::FakeInstances>>> =
            Default::default();
        let (round, exit) = (in_round.clone(), instances.clone());
        let app = axum::Router::new()
            .route(
                "/status",
                axum::routing::get(move || async move {
                    let run_level = if round.load(Ordering::SeqCst) { 1 } else { 0 };
                    axum::Json(serde_json::json!({"players": 12, "run_level": run_level}))
                }),
            )
            .route(
                "/shutdown",
                axum::routing::post(move || async move {
                    exit.get().unwrap().crash();
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            port,
            in_round,
            instances,
        }
    }

    async fn harness(&self, extra: &str) -> harness::Harness {
        let h =
            harness::Harness::new(&format!("api.port = {}\n{extra}", self.port), Some("v1")).await;
        let _ = self.instances.set(h.instances.clone());
        h
    }

    fn end_round(&self) {
        self.in_round.store(false, Ordering::SeqCst);
    }
}

// the round is checked every 5s, longer than Harness::wait_for waits
async fn wait_up_to(h: &harness::Harness, secs: u64, what: &str, pred: impl Fn(&Status) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let status = h.sup.status().await;
        if pred(&status) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}; last status {status:?}"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn stop_at_round_end_waits_for_the_round_and_stays_down() {
    let game = FakeGame::start().await;
    let h = game.harness("").await;
    h.wait_for("running", harness::running).await;
    h.sup
        .stop_at_round_end(Some("Maintenance".into()), None)
        .await
        .unwrap();
    assert_eq!(h.sup.pending_stop().as_deref(), Some("Maintenance"));
    sleep(Duration::from_secs(6)).await;
    assert!(harness::running(&h.sup.status().await), "stopped mid-round");

    game.end_round();
    wait_up_to(&h, 8, "stopped", harness::stopped).await;
    assert_eq!(h.sup.pending_stop(), None);
    sleep(Duration::from_millis(500)).await;
    assert!(harness::stopped(&h.sup.status().await));
    assert_eq!(h.spawns(), 1, "came back after the stop");
}

#[tokio::test]
async fn a_server_that_goes_down_with_a_stop_pending_stays_down() {
    let game = FakeGame::start().await;
    let h = game.harness("").await;
    h.wait_for("running", harness::running).await;
    h.sup.stop_at_round_end(None, None).await.unwrap();
    h.instances.crash();
    h.wait_for("stopped", harness::stopped).await;
    sleep(Duration::from_millis(500)).await;
    assert!(harness::stopped(&h.sup.status().await));
    assert_eq!(h.spawns(), 1);
    assert_eq!(h.sup.pending_stop(), None);
}

#[tokio::test]
async fn a_stop_timeout_stops_mid_round() {
    let game = FakeGame::start().await;
    let h = game.harness("").await;
    h.wait_for("running", harness::running).await;
    h.sup
        .stop_at_round_end(None, Some(Duration::from_secs(1)))
        .await
        .unwrap();
    wait_up_to(&h, 8, "stopped", harness::stopped).await;
    assert_eq!(h.spawns(), 1);
}

#[tokio::test]
async fn a_called_off_stop_keeps_the_server_running() {
    let game = FakeGame::start().await;
    let h = game.harness("").await;
    h.wait_for("running", harness::running).await;
    h.sup.stop_at_round_end(None, None).await.unwrap();
    assert!(h.sup.cancel_stop().await.unwrap());
    assert!(
        !h.sup.cancel_stop().await.unwrap(),
        "nothing left to call off"
    );
    game.end_round();
    sleep(Duration::from_secs(6)).await;
    assert!(harness::running(&h.sup.status().await));
}

#[tokio::test]
async fn stop_at_round_end_stops_an_idle_server_at_once() {
    let game = FakeGame::start().await;
    let h = game.harness("autostart = false").await;
    h.wait_for("stopped", harness::stopped).await;
    h.sup.stop_at_round_end(None, None).await.unwrap();
    assert!(harness::stopped(&h.sup.status().await));
    assert_eq!(h.sup.pending_stop(), None);
    assert_eq!(h.spawns(), 0);
}

#[tokio::test]
async fn stop_at_round_end_needs_the_game_api_port() {
    let h = harness::Harness::new("", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    assert!(matches!(
        h.sup.stop_at_round_end(None, None).await,
        Err(super::SupervisorError::NoApiPort)
    ));
}

#[tokio::test]
async fn shutdown_does_not_wait_for_an_install_of_a_stopped_server() {
    let h = harness::Harness::with("autostart = false", Some("v1"), |_, u| {
        u.set_latest("v2");
        u.slow.store(true, Ordering::SeqCst);
    })
    .await;
    h.wait_for("stopped", harness::stopped).await;
    let sup = h.sup.clone();
    let update = tokio::spawn(async move { sup.update().await.unwrap() });
    h.wait_for("updating", updating).await;

    let started = std::time::Instant::now();
    h.sup.shutdown().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "waited {:?} for the download",
        started.elapsed()
    );
    let outcome = update.await.unwrap();
    assert!(
        matches!(&outcome, UpdateOutcome::Failed { reason } if reason.contains("cancelled")),
        "{outcome:?}"
    );
    assert!(
        !kinds(&h.notified()).contains(&crate::config::EventKind::UpdateFailed),
        "a cancelled install was reported as a failed update"
    );
}

#[tokio::test]
async fn a_reloaded_api_port_waits_for_the_next_start() {
    let game = FakeGame::start().await;
    let h = game.harness("").await;
    h.wait_for("running", harness::running).await;
    // the running server still listens where it was started; nothing is on port 1
    let moved: crate::config::ServerConfig = toml::from_str(
        "name = \"x\"\napi.token = \"t\"\napi.port = 1\nupdate.type = \"manifest\"\n\
         update.manifest_url = \"https://example.com/manifest\"",
    )
    .unwrap();
    h.sup.apply_config(moved);
    h.sup.restart(None).await.unwrap();
    // it was asked to shut down over its API, not sent SIGTERM for want of one
    assert_eq!(h.ended_by(), ["crash"]);
    h.wait_for("running again", harness::running).await;
}

// heartbeats are checked every 5s, so these take that long
const HANG: &str = "heartbeat_timeout = 1\nrestart_min_secs = 600\nrestart_max_secs = 600";

async fn hang(h: &harness::Harness) {
    h.wait_for("running", harness::running).await;
    h.sup.record_ping().await;
}

fn dumps_on_disk(h: &harness::Harness) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir(h.dir.path().join("instances/test/dumps")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = dir
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_hung_server_is_dumped_before_it_is_killed() {
    let cfg = format!("{HANG}\ndumps.type = \"full\"");
    let h = harness::Harness::new(&cfg, Some("v1")).await;
    hang(&h).await;
    h.wait_within(15, "backoff", harness::backing_off).await;

    let dumps = h.instances.dumps.lock().unwrap().clone();
    assert_eq!(dumps.len(), 1);
    let (path, kind, alive) = &dumps[0];
    assert!(path.is_absolute());
    assert_eq!(*kind, crate::config::DumpType::Full);
    assert!(alive, "dumped after the kill");
    assert_eq!(h.ended_by(), ["sigkill"]);
    assert_eq!(dumps_on_disk(&h).len(), 1);
    use std::os::unix::fs::PermissionsExt;
    let dir = std::fs::metadata(h.dir.path().join("instances/test/dumps")).unwrap();
    assert_eq!(dir.permissions().mode() & 0o777, 0o700);

    let incident = last_incident(&h).await;
    assert_eq!(incident.kind, "heartbeat_lost");
    let detail = incident.detail.unwrap();
    assert!(
        detail.contains(&format!("dump={}", path.display())),
        "{detail}"
    );
    let (_, text) = h.notified().pop().unwrap();
    assert!(
        text.contains(&format!("Dump: {}", path.display())),
        "{text}"
    );
}

#[tokio::test]
async fn a_hung_server_is_not_dumped_unless_asked() {
    let cfg = format!("{HANG}\ndumps.enabled = false");
    let h = harness::Harness::new(&cfg, Some("v1")).await;
    hang(&h).await;
    h.wait_within(15, "backoff", harness::backing_off).await;
    assert!(h.instances.dumps.lock().unwrap().is_empty());
    assert_eq!(h.ended_by(), ["sigkill"]);
    let detail = last_incident(&h).await.detail.unwrap();
    assert!(!detail.contains("dump"), "{detail}");
}

#[tokio::test]
async fn stop_does_not_wait_for_a_dump() {
    let cfg = format!("{HANG}\n[dumps]");
    let h = harness::Harness::with(&cfg, Some("v1"), |i, _| {
        i.dump_hangs.store(true, Ordering::SeqCst)
    })
    .await;
    hang(&h).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while h.instances.dumps.lock().unwrap().is_empty() {
        assert!(std::time::Instant::now() < deadline, "no dump started");
        sleep(Duration::from_millis(10)).await;
    }
    tokio::time::timeout(Duration::from_secs(5), h.sup.stop())
        .await
        .expect("stop waited for the dump")
        .unwrap();
    assert!(harness::stopped(&h.sup.status().await));
    // it's known to be hung, so no graceful stop to wait out first
    assert_eq!(h.ended_by(), ["sigkill"]);
    // the clean-up runs just after stop is answered
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let incident = last_incident(&h).await;
        if incident.kind == "heartbeat_lost" {
            let detail = incident.detail.unwrap();
            assert!(detail.contains("dump_failed=cut short"), "{detail}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the hang was not recorded"
        );
        sleep(Duration::from_millis(10)).await;
    }
    assert!(dumps_on_disk(&h).is_empty(), "partial dump left behind");
}

// a minute is 100ms in tests
fn check_every_mins(h: &harness::Harness, mins: u64) {
    let mut cfg = (*h.sup.inner.server()).clone();
    cfg.update.check_every_mins = mins;
    h.sup.apply_config(cfg);
    // a reload builds the real updater; put the fake back
    *h.sup.inner.updater.write().unwrap() = h.updater.clone();
}

async fn admin_updates(h: &harness::Harness) -> usize {
    db::incidents::list_recent(h.sup.db(), "test", 100)
        .await
        .unwrap()
        .iter()
        .filter(|i| i.kind == "admin" && i.detail.as_deref() == Some("update"))
        .count()
}

#[tokio::test]
async fn check_every_queues_an_update_for_a_running_server() {
    let h = harness::Harness::new("", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    check_every_mins(&h, 1);
    h.updater.set_latest("v2");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !h.sup.inner.pending_update.load(Ordering::SeqCst) {
        assert!(std::time::Instant::now() < deadline, "no update queued");
        sleep(Duration::from_millis(10)).await;
    }
    assert!(running_version(&h.sup.status().await, "v1"));
    assert_eq!(h.ended_by(), Vec::<&str>::new());

    h.sup.force_restart().await.unwrap();
    h.wait_for("running v2", |s| running_version(s, "v2")).await;
    // checks aren't commands, so they stay out of the history
    assert_eq!(admin_updates(&h).await, 0);
}

#[tokio::test]
async fn check_every_installs_into_a_stopped_server_without_starting_it() {
    let h = harness::Harness::new("autostart = false", Some("v1")).await;
    check_every_mins(&h, 1);
    h.updater.set_latest("v2");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while h.installed().await.as_deref() != Some("v2") {
        assert!(std::time::Instant::now() < deadline, "not installed");
        sleep(Duration::from_millis(10)).await;
    }
    sleep(Duration::from_millis(100)).await;
    assert!(harness::stopped(&h.sup.status().await));
    assert_eq!(h.spawns(), 0);
    assert_eq!(admin_updates(&h).await, 0);
}

fn game(s: &Status) -> Option<super::Game> {
    match s {
        Status::Running { game, .. } => game.clone(),
        _ => None,
    }
}

#[tokio::test]
async fn status_shows_players_and_the_round() {
    let fake = FakeGame::start().await;
    let h = fake.harness("").await;
    h.wait_for("players", |s| game(s).is_some()).await;
    let g = game(&h.sup.status().await).unwrap();
    assert_eq!((g.players, g.round, g.round_id), (12, "in_round", None));

    fake.end_round();
    h.wait_for("lobby", |s| game(s).is_some_and(|g| g.round == "lobby"))
        .await;

    h.sup.kill().await.unwrap();
    // nothing left over for the next run to show
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while h.sup.inner.game.lock().unwrap().is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "game kept after the kill"
        );
        sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn status_has_no_game_without_an_answer() {
    let h = harness::Harness::new("", Some("v1")).await;
    h.wait_for("running", harness::running).await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(game(&h.sup.status().await), None);
}

#[tokio::test]
async fn a_failing_scheduled_update_is_reported_once() {
    let h = harness::Harness::new("autostart = false", Some("v1")).await;
    h.updater.set_latest("v2");
    h.updater.download_broken.store(true, Ordering::SeqCst);
    check_every_mins(&h, 1);
    sleep(Duration::from_millis(700)).await;
    let failed = |h: &harness::Harness| {
        h.notified()
            .into_iter()
            .filter(|(k, _)| *k == crate::config::EventKind::UpdateFailed)
            .count()
    };
    assert_eq!(failed(&h), 1);

    // once it works again, a new failure is news
    h.updater.download_broken.store(false, Ordering::SeqCst);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while h.installed().await.as_deref() != Some("v2") {
        assert!(std::time::Instant::now() < deadline, "not installed");
        sleep(Duration::from_millis(10)).await;
    }
    h.updater.set_latest("v3");
    h.updater.download_broken.store(true, Ordering::SeqCst);
    sleep(Duration::from_millis(500)).await;
    assert_eq!(failed(&h), 1);
}
