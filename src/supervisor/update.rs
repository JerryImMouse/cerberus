use std::{
    path::PathBuf,
    sync::{Arc, Weak, atomic::Ordering},
    time::{Duration, Instant},
};

use serde::Serialize;
use tokio::sync::{mpsc, oneshot};

use super::{Command, Inner, state::InternalState};
use crate::{
    config::{EventKind, ServerConfig, UpdateType},
    db::{self, incidents::Kind, server::Installed},
    updates::{UpdatePolicy, UpdateProvider, manifest::ManifestUpdateProvider},
};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum UpdateOutcome {
    NoUpdate,
    // running server was told to wind down; download runs on its next exit
    Notified { notification_sent: bool },
    Applied,
    Failed { reason: String },
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Builds {
    pub current: Option<String>,
    pub previous: Option<String>,
    pub skipped: Option<String>,
    pub pinned: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Rollback {
    pub from: String,
    pub to: String,
}

// how often check_every_mins is looked at, so a reload applies soon
const POLL_TICK: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(30)
};

const MINUTE: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(60)
};

// through the command queue, so a check never races the supervisor
pub(super) async fn poll(inner: Weak<Inner>, tx: mpsc::WeakSender<Command>) {
    let mut last = Instant::now();
    loop {
        tokio::time::sleep(POLL_TICK).await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let mins = inner.server().update.check_every_mins;
        if mins == 0 {
            last = Instant::now();
            continue;
        }
        let every = MINUTE.saturating_mul(u32::try_from(mins).unwrap_or(u32::MAX));
        if last.elapsed() < every {
            continue;
        }
        last = Instant::now();
        let Some(tx) = tx.upgrade() else {
            return;
        };
        let (rtx, rrx) = oneshot::channel();
        if tx
            .send(Command::Update { polled: true, rtx })
            .await
            .is_err()
        {
            return;
        }
        drop(tx);
        match rrx.await {
            Ok(UpdateOutcome::NoUpdate) => {}
            Ok(outcome) => {
                tracing::info!(instance = %inner.key, ?outcome, "scheduled update check")
            }
            Err(_) => return,
        }
    }
}

pub(super) fn build_updater(server: &ServerConfig) -> Arc<dyn UpdateProvider> {
    match &server.update.update_type {
        UpdateType::Manifest(m) => Arc::new(ManifestUpdateProvider::new(
            m.manifest_url.clone(),
            m.authentication.clone(),
        )),
    }
}

impl Inner {
    pub(super) async fn current_version(&self) -> Result<Option<String>, String> {
        Ok(self.installed().await?.current)
    }

    async fn installed(&self) -> Result<Installed, String> {
        db::server::installed(&self.db, &self.key)
            .await
            .map_err(|e| e.to_string())
    }

    pub(super) async fn builds(&self) -> Result<Builds, String> {
        let installed = self.installed().await?;
        Ok(Builds {
            current: installed.current,
            previous: installed.previous,
            skipped: installed.skipped,
            pinned: self.server().update.pin.clone(),
        })
    }

    async fn policy(&self) -> Result<UpdatePolicy, String> {
        Ok(UpdatePolicy {
            pin: self.server().update.pin.clone(),
            skip: self.installed().await?.skipped,
        })
    }

    pub(super) async fn ensure_version(&self) -> Result<(), String> {
        let bin = self.bin_dir();
        match self.current_version().await? {
            Some(current) if bin.is_dir() => {
                self.follow_pin(&current).await;
                Ok(())
            }
            Some(recorded) => {
                tracing::warn!(
                    instance = %self.key, %recorded, bin = %bin.display(),
                    "installed version is missing on disk; reinstalling"
                );
                self.install(None).await.map(|_| ())
            }
            None => self.install(None).await.map(|_| ()),
        }
    }

    // a pin that can't be installed must not keep a working build from starting
    async fn follow_pin(&self, current: &str) {
        let Some(pin) = self.server().update.pin.clone() else {
            return;
        };
        if pin == current {
            return;
        }
        tracing::info!(instance = %self.key, %pin, %current, "installing pinned version");
        if let Err(e) = self.run_update().await {
            if self.install_cancelled() {
                return;
            }
            tracing::error!(
                instance = %self.key, %pin, error = %e,
                "cannot install pinned version; starting {current}"
            );
            let text = format!("Cannot install pinned version {pin}: {e}\nStarting {current}.");
            self.notify(EventKind::UpdateFailed, text, None);
        }
    }

    // Ok(true) when a new version was installed, Ok(false) when already current
    pub(super) async fn run_update(&self) -> Result<bool, String> {
        let current = self.current_version().await?;
        self.install(current).await
    }

    async fn install(&self, current: Option<String>) -> Result<bool, String> {
        let policy = self.policy().await?;
        let bin = self.bin_dir();
        let replacing = bin.is_dir();
        let cancel = self
            .install_cancel
            .lock()
            .expect("install cancel lock poisoned")
            .clone();
        self.set_state(InternalState::Updating).await;
        // the provider creates the instance dir along with its staging dir
        let installed = self
            .updater()
            .run_update(current.clone(), &policy, bin, &cancel)
            .await
            .map_err(|e| e.to_string())?;
        let Some(new_version) = installed else {
            return match current {
                Some(_) => Ok(false),
                None => Err("no version installed and nothing in the manifest to install".into()),
            };
        };
        let previous = current.as_deref().filter(|_| replacing);
        db::server::set_installed(&self.db, &self.key, &new_version, previous)
            .await
            .map_err(|e| e.to_string())?;
        let text = match &current {
            Some(old) => format!("{old} → {new_version}"),
            None => format!("Installed {new_version}."),
        };
        self.notify(EventKind::UpdateInstalled, text, None);
        // only a build with something to fall back to is on probation
        if previous.is_some() {
            *self.probation.lock().expect("probation lock poisoned") = Some(0);
        }
        Ok(true)
    }

    // never touches the process: the server is asked to wind down on its
    // own and the download runs when it next exits
    pub(super) async fn update_running(&self) -> UpdateOutcome {
        if let Err(outcome) = self.check_update().await {
            return outcome;
        }
        self.pending_update.store(true, Ordering::SeqCst);
        UpdateOutcome::Notified {
            notification_sent: self.send_update_notification().await,
        }
    }

    pub(super) async fn update_stopped(&self, polled: bool) -> UpdateOutcome {
        if let Err(outcome) = self.check_update().await {
            return outcome;
        }
        let prev = std::mem::replace(&mut *self.state.lock().await, InternalState::Updating);
        let outcome = match self.run_update().await {
            Ok(true) => {
                self.set_poll_failure(None);
                UpdateOutcome::Applied
            }
            // the manifest changed between the check and the download
            Ok(false) => UpdateOutcome::NoUpdate,
            // cerberus is shutting down; not a failure worth a notification
            Err(_) if self.install_cancelled() => UpdateOutcome::Failed {
                reason: "cancelled: cerberus is shutting down".into(),
            },
            Err(e) => {
                tracing::error!(instance = %self.key, error = %e, "update failed");
                // a check every few minutes would repeat the same failure each time
                let repeated = polled && self.set_poll_failure(Some(e.clone())) == Some(e.clone());
                if !repeated {
                    self.notify(EventKind::UpdateFailed, e.clone(), None);
                }
                UpdateOutcome::Failed { reason: e }
            }
        };
        // leave Updating; the caller decides whether the server comes back up
        self.set_state(prev).await;
        outcome
    }

    // Ok when there is something to download, otherwise the final outcome
    async fn check_update(&self) -> Result<(), UpdateOutcome> {
        let failed = |reason| UpdateOutcome::Failed { reason };
        let current = self.current_version().await.map_err(failed)?;
        let policy = self.policy().await.map_err(failed)?;
        match self.updater().check_for_updates(current, &policy).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(UpdateOutcome::NoUpdate),
            Err(e) => {
                tracing::error!(instance = %self.key, error = %e, "update check failed");
                Err(UpdateOutcome::Failed {
                    reason: format!("update check failed: {e}"),
                })
            }
        }
    }

    fn prev_dir(&self) -> PathBuf {
        self.instance_dir().join("bin.prev")
    }

    // what a rollback would do, checked before anything is stopped
    pub(super) async fn plan_rollback(&self) -> Result<Rollback, String> {
        if let Some(pin) = &self.server().update.pin {
            return Err(format!(
                "pinned to {pin}; change update.pin to run another version"
            ));
        }
        let installed = self.installed().await?;
        let (Some(from), Some(to)) = (installed.current, installed.previous) else {
            return Err("no previous build to roll back to".into());
        };
        if !self.prev_dir().is_dir() {
            return Err(format!("previous build {to} is no longer on disk"));
        }
        Ok(Rollback { from, to })
    }

    // the process must not be running: it would load files from the swapped dirs
    pub(super) async fn roll_back(&self, plan: Rollback, by: &str) -> Result<Rollback, String> {
        let (bin, prev) = (self.bin_dir(), self.prev_dir());
        let aside = self.instance_dir().join("bin.rollback");
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            if aside.exists() {
                std::fs::remove_dir_all(&aside)?;
            }
            let had_bin = bin.exists();
            if had_bin {
                std::fs::rename(&bin, &aside)?;
            }
            std::fs::rename(&prev, &bin)?;
            if had_bin {
                std::fs::rename(&aside, &prev)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("swapping builds: {e}"))?;

        db::server::set_rolled_back(&self.db, &self.key, &plan.to, &plan.from)
            .await
            .map_err(|e| e.to_string())?;
        self.passed_probation();
        let detail = format!("from={} to={} by={by}", plan.from, plan.to);
        self.record(Kind::Rollback, Some(&detail)).await;
        tracing::warn!(instance = %self.key, from = %plan.from, to = %plan.to, by, "rolled back");
        let why = match by {
            "auto" => "automatically: the new build kept failing",
            _ => "by an operator",
        };
        let text = format!(
            "{} → {}, {why}. Updates skip {} from now on.",
            plan.from, plan.to, plan.from
        );
        self.notify(EventKind::RolledBack, text, None);
        Ok(plan)
    }

    // true when the failing build was rolled back and should start right away
    pub(super) async fn auto_rollback(&self) -> bool {
        let Some(limit) = self.server().update.auto_rollback_after else {
            return false;
        };
        let failures = {
            let mut probation = self.probation.lock().expect("probation lock poisoned");
            let Some(n) = probation.as_mut() else {
                return false;
            };
            *n += 1;
            *n
        };
        if failures < limit.max(1) {
            return false;
        }
        let rolled = match self.plan_rollback().await {
            Ok(plan) => self.roll_back(plan, "auto").await,
            Err(e) => Err(e),
        };
        match rolled {
            Ok(_) => true,
            Err(e) => {
                tracing::error!(instance = %self.key, error = %e, "cannot roll back the failing build");
                self.passed_probation();
                false
            }
        }
    }

    // returns the failure it replaced
    fn set_poll_failure(&self, failure: Option<String>) -> Option<String> {
        std::mem::replace(
            &mut *self
                .poll_failure
                .lock()
                .expect("poll failure lock poisoned"),
            failure,
        )
    }

    pub(super) fn install_cancelled(&self) -> bool {
        self.install_cancel
            .lock()
            .expect("install cancel lock poisoned")
            .is_cancelled()
    }

    pub(super) fn passed_probation(&self) {
        *self.probation.lock().expect("probation lock poisoned") = None;
    }
}
