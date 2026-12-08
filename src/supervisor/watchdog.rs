use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, RwLock as StdRwLock},
};

use serde::Serialize;
use sqlx::SqlitePool;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::Supervisor;
use crate::{
    config::{SharedWatchdogConfig, WatchdogConfig},
    instances::{LogBus, SilenceRegistry, new_log_broadcaster},
    notify::Notifier,
};

pub struct Watchdog {
    supervisors: HashMap<String, Supervisor>,
    silenced: SilenceRegistry,
    // kept alive here so it outlives supervisors during shutdown
    #[allow(dead_code)]
    log_bus: LogBus,
    config_path: PathBuf,
    closing: CancellationToken,
    notifier: Notifier,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReloadReport {
    pub applied: Vec<String>,
    pub added_ignored: Vec<String>,
    pub removed_ignored: Vec<String>,
    pub silenced: Vec<String>,
}

impl Watchdog {
    pub fn new(
        cfg: SharedWatchdogConfig,
        db: SqlitePool,
        admin_base_url: String,
        config_path: PathBuf,
    ) -> Self {
        let silenced: SilenceRegistry = Arc::new(StdRwLock::new(HashSet::new()));
        let log_bus: LogBus = Arc::new(StdRwLock::new(HashMap::new()));
        {
            let mut set = silenced.write().expect("silence registry poisoned");
            let mut buses = log_bus.write().expect("log bus poisoned");
            for (key, server) in &cfg.servers {
                if server.silent {
                    set.insert(key.clone());
                }
                buses.insert(key.clone(), new_log_broadcaster());
            }
        }

        let notifier = Notifier::new(&cfg.notifications);
        let supervisors = cfg
            .servers
            .iter()
            .map(|(key, server)| {
                let sup = Supervisor::spawn(
                    key.clone(),
                    Arc::new(server.clone()),
                    db.clone(),
                    admin_base_url.clone(),
                    silenced.clone(),
                    log_bus.clone(),
                    notifier.clone(),
                );
                (key.clone(), sup)
            })
            .collect();
        Self {
            supervisors,
            silenced,
            log_bus,
            config_path,
            closing: CancellationToken::new(),
            notifier,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Supervisor> {
        self.supervisors.get(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Supervisor)> {
        self.supervisors.iter()
    }

    /// Cancelled once shutdown starts, so endless responses like the log
    /// tail can end and let the API server stop.
    pub fn closing(&self) -> CancellationToken {
        self.closing.clone()
    }

    pub fn notifier(&self) -> &Notifier {
        &self.notifier
    }

    pub fn silenced_keys(&self) -> Vec<String> {
        self.silenced
            .read()
            .map(|s| {
                let mut v: Vec<String> = s.iter().cloned().collect();
                v.sort();
                v
            })
            .unwrap_or_default()
    }

    pub fn reload(&self) -> Result<ReloadReport, String> {
        let raw = std::fs::read_to_string(&self.config_path)
            .map_err(|e| format!("read {}: {e}", self.config_path.display()))?;
        let new_cfg: WatchdogConfig = toml::from_str(&raw).map_err(|e| e.to_string())?;
        new_cfg.validate()?;
        Ok(self.reload_from(&new_cfg))
    }

    pub fn reload_from(&self, new_cfg: &WatchdogConfig) -> ReloadReport {
        let mut applied = Vec::new();
        let mut added_ignored = Vec::new();
        let mut removed_ignored = Vec::new();

        for warning in new_cfg.warnings() {
            tracing::warn!("{warning}");
        }
        self.notifier.reload(&new_cfg.notifications);

        // config is source of truth for silence; runtime toggles are wiped by reload
        {
            let mut set = self.silenced.write().expect("silence registry poisoned");
            set.clear();
            for (key, server) in &new_cfg.servers {
                if server.silent {
                    set.insert(key.clone());
                }
            }
        }

        for (key, server) in &new_cfg.servers {
            match self.supervisors.get(key) {
                Some(sup) => {
                    sup.apply_config(server.clone());
                    applied.push(key.clone());
                }
                None => added_ignored.push(key.clone()),
            }
        }
        for key in self.supervisors.keys() {
            if !new_cfg.servers.contains_key(key) {
                removed_ignored.push(key.clone());
            }
        }

        applied.sort();
        added_ignored.sort();
        removed_ignored.sort();

        if !added_ignored.is_empty() {
            tracing::warn!(?added_ignored, "reload: new servers require daemon restart");
        }
        if !removed_ignored.is_empty() {
            tracing::warn!(
                ?removed_ignored,
                "reload: removed servers still running until daemon restart"
            );
        }
        tracing::info!(?applied, "reload applied");

        ReloadReport {
            applied,
            added_ignored,
            removed_ignored,
            silenced: self.silenced_keys(),
        }
    }

    pub async fn shutdown_all(&self) {
        self.closing.cancel();
        let handles: Vec<JoinHandle<()>> = self
            .supervisors
            .values()
            .map(|s| {
                let s = s.clone();
                tokio::spawn(async move {
                    if let Err(e) = s.shutdown().await {
                        tracing::warn!(key = %s.key(), error = %e, "supervisor shutdown");
                    }
                })
            })
            .collect();
        for h in handles {
            let _ = h.await;
        }
    }
}

impl AsRef<Path> for Watchdog {
    fn as_ref(&self) -> &Path {
        &self.config_path
    }
}
