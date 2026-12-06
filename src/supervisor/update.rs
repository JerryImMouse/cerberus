use std::sync::{Arc, atomic::Ordering};

use serde::Serialize;

use super::{Inner, spec::instance_bin_dir, state::InternalState};
use crate::{
    config::{ServerConfig, UpdateType},
    db,
    updates::{UpdateProvider, manifest::ManifestUpdateProvider},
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
        db::server::find_by_key(&self.db, &self.key)
            .await
            .map(|row| row.and_then(|s| s.version))
            .map_err(|e| e.to_string())
    }

    pub(super) async fn ensure_version(&self) -> Result<(), String> {
        match self.current_version().await? {
            Some(_) => Ok(()),
            None => self.run_update().await.map(|_| ()),
        }
    }

    // Ok(true) when a new version was installed, Ok(false) when already current
    pub(super) async fn run_update(&self) -> Result<bool, String> {
        let current = self.current_version().await?;
        // the provider creates the instance dir along with its staging dir
        let installed = self
            .updater()
            .run_update(current.clone(), instance_bin_dir(&self.key))
            .await
            .map_err(|e| e.to_string())?;
        let Some(new_version) = installed else {
            return match current {
                Some(_) => Ok(false),
                None => Err("no version installed and the manifest has no builds".to_string()),
            };
        };
        let res = if current.is_some() {
            db::server::update_version(&self.db, &self.key, &new_version).await
        } else {
            db::server::create(&self.db, &self.key, &new_version)
                .await
                .map(|_| ())
        };
        res.map_err(|e| e.to_string())?;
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

    pub(super) async fn update_stopped(&self) -> UpdateOutcome {
        if let Err(outcome) = self.check_update().await {
            return outcome;
        }
        let prev = std::mem::replace(&mut *self.state.lock().await, InternalState::Updating);
        let outcome = match self.run_update().await {
            Ok(true) => UpdateOutcome::Applied,
            // the manifest changed between the check and the download
            Ok(false) => UpdateOutcome::NoUpdate,
            Err(e) => {
                tracing::error!(instance = %self.key, error = %e, "update failed");
                UpdateOutcome::Failed { reason: e }
            }
        };
        // leave Updating; the caller decides whether the server comes back up
        self.set_state(prev).await;
        outcome
    }

    // Ok when there is something to download, otherwise the final outcome
    async fn check_update(&self) -> Result<(), UpdateOutcome> {
        let current = self
            .current_version()
            .await
            .map_err(|reason| UpdateOutcome::Failed { reason })?;
        match self.updater().check_for_updates(current).await {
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
}
