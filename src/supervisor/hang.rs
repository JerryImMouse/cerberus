use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use tokio::sync::mpsc;

use super::{
    Command, Inner, alerts::human, run::RunOutcome, running::Process, state::InternalState,
};
use crate::{
    config::{DumpsConfig, EventKind},
    db::incidents::Kind,
};

const DUMP_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const DUMP_PREFIX: &str = "hang-";
const DUMP_SUFFIX: &str = ".dmp";

enum Dump {
    Off,
    Taken(PathBuf),
    Failed(String),
}

impl Inner {
    pub(super) async fn hung(
        &self,
        proc: &mut Process,
        rx: &mut mpsc::Receiver<Command>,
        timeout_secs: u64,
    ) -> RunOutcome {
        let uptime = proc.started_at.elapsed();
        proc.hung = true;
        self.set_state(InternalState::Stopping).await;
        let server = self.server();
        let Some(cfg) = DumpsConfig::active(server.dumps.as_ref()) else {
            proc.kill().await;
            self.report_hang(proc, uptime, timeout_secs, Dump::Off)
                .await;
            return RunOutcome::HeartbeatLost { uptime };
        };

        let path = match self.new_dump_path().await {
            Ok(path) => path,
            Err(e) => {
                proc.kill().await;
                let dump = Dump::Failed(format!("cannot create the dumps directory: {e}"));
                self.report_hang(proc, uptime, timeout_secs, dump).await;
                return RunOutcome::HeartbeatLost { uptime };
            }
        };
        tracing::warn!(instance = %self.key, path = %path.display(),
            kind = cfg.dump_type.as_str(), "heartbeat lost; dumping the server before killing it");

        let (pid, tmpdir, target) = (proc.pid, proc.tmpdir.clone(), path.clone());
        let dumped = {
            let dump = tokio::time::timeout(
                DUMP_TIMEOUT,
                self.provider
                    .dump(pid, tmpdir.as_deref(), &target, cfg.dump_type),
            );
            tokio::pin!(dump);
            loop {
                tokio::select! {
                    biased;
                    cmd = rx.recv() => {
                        let outcome = match cmd {
                            Some(cmd) => self.handle_running_command(cmd, proc).await,
                            None => {
                                proc.kill().await;
                                Some(RunOutcome::Shutdown)
                            }
                        };
                        if let Some(outcome) = outcome {
                            let _ = tokio::fs::remove_file(&path).await;
                            let dump = Dump::Failed("cut short by a command".into());
                            self.report_hang(proc, uptime, timeout_secs, dump).await;
                            return outcome;
                        }
                    }
                    res = &mut dump => break res,
                }
            }
        };
        proc.kill().await;

        let dump = match dumped {
            Ok(Ok(())) => {
                self.prune_dumps(cfg.keep).await;
                Dump::Taken(path)
            }
            Ok(Err(e)) => {
                let _ = tokio::fs::remove_file(&path).await;
                Dump::Failed(e.to_string())
            }
            Err(_) => {
                let _ = tokio::fs::remove_file(&path).await;
                Dump::Failed(format!("not done after {}", human(DUMP_TIMEOUT)))
            }
        };
        self.report_hang(proc, uptime, timeout_secs, dump).await;
        RunOutcome::HeartbeatLost { uptime }
    }

    async fn report_hang(&self, proc: &Process, uptime: Duration, timeout_secs: u64, dump: Dump) {
        let mut detail = format!("uptime_s={}", uptime.as_secs());
        let mut text = format!(
            "No heartbeat for {timeout_secs}s; killed after {}.",
            human(uptime)
        );
        match &dump {
            Dump::Off => {}
            Dump::Taken(path) => {
                tracing::info!(instance = %self.key, path = %path.display(), "hang dump written");
                detail.push_str(&format!(" dump={}", path.display()));
                text.push_str(&format!("\nDump: {}", path.display()));
            }
            Dump::Failed(reason) => {
                tracing::error!(instance = %self.key, %reason, "no hang dump");
                detail.push_str(&format!(" dump_failed={reason}"));
                text.push_str(&format!("\nNo dump: {reason}"));
            }
        }
        let output = proc.last_output();
        self.record_with_output(Kind::HeartbeatLost, Some(&detail), output.as_deref())
            .await;
        self.notify_failure(EventKind::HeartbeatLost, text, output);
    }

    fn dumps_dir(&self) -> PathBuf {
        self.instance_dir().join("dumps")
    }

    // absolute, since the server resolves it from its own working directory
    async fn new_dump_path(&self) -> std::io::Result<PathBuf> {
        let dir = std::path::absolute(self.dumps_dir())?;
        let mut builder = tokio::fs::DirBuilder::new();
        builder.recursive(true);
        // the files are 0600 already; their names needn't show either
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&dir).await?;
        Ok(dir.join(dump_name(chrono::Utc::now())))
    }

    async fn prune_dumps(&self, keep: usize) {
        let dir = self.dumps_dir();
        let res = tokio::task::spawn_blocking(move || prune(&dir, keep)).await;
        if let Ok(Err(e)) = res {
            tracing::warn!(instance = %self.key, error = %e, "cannot delete old hang dumps");
        }
    }
}

fn dump_name(now: chrono::DateTime<chrono::Utc>) -> String {
    format!("{DUMP_PREFIX}{}{DUMP_SUFFIX}", now.format("%Y%m%dT%H%M%SZ"))
}

// the names sort by time, so the last `keep` are the newest
fn prune(dir: &Path, keep: usize) -> std::io::Result<()> {
    let mut dumps: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with(DUMP_PREFIX) && name.ends_with(DUMP_SUFFIX)
        })
        .map(|e| e.path())
        .collect();
    dumps.sort();
    let extra = dumps.len().saturating_sub(keep);
    for old in &dumps[..extra] {
        std::fs::remove_file(old)?;
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn prune_keeps_the_newest_dumps_and_nothing_else_is_touched() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "hang-20261201T000000Z.dmp",
            "hang-20261203T000000Z.dmp",
            "hang-20261202T000000Z.dmp",
            "notes.txt",
        ] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        prune(dir.path(), 2).unwrap();
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "hang-20261202T000000Z.dmp",
                "hang-20261203T000000Z.dmp",
                "notes.txt"
            ]
        );
    }

    #[test]
    fn dump_names_sort_by_time() {
        use chrono::TimeZone;
        let a = dump_name(chrono::Utc.with_ymd_and_hms(2026, 9, 30, 23, 0, 0).unwrap());
        let b = dump_name(chrono::Utc.with_ymd_and_hms(2026, 10, 1, 1, 0, 0).unwrap());
        assert_eq!(a, "hang-20260930T230000Z.dmp");
        assert!(a < b);
    }
}
