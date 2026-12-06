use std::{collections::HashMap, path::PathBuf};

use super::Inner;
use crate::instances::InstanceSpec;

pub const INSTANCE_ROOT: &str = "./instances";

pub(super) const TOKEN_ENV: &str = "ROBUST_CVAR_watchdog__token";

pub fn instance_bin_dir(key: &str) -> PathBuf {
    instance_dir(key).join("bin")
}

pub fn instance_dir(key: &str) -> PathBuf {
    PathBuf::from(INSTANCE_ROOT).join(key)
}

impl Inner {
    pub(super) fn instance_dir(&self) -> PathBuf {
        self.instance_root.join(&self.key)
    }

    pub(super) fn bin_dir(&self) -> PathBuf {
        self.instance_dir().join("bin")
    }

    pub(super) fn build_spec(&self, version: &str) -> InstanceSpec {
        let cfg = self.server();
        // watchdog.token is sensitive so goes via env (ROBUST_CVAR_ maps __ -> .);
        // key and baseUrl are safe on the command line
        let mut env: HashMap<String, String> = HashMap::new();
        env.insert(TOKEN_ENV.to_string(), cfg.api.token.clone());
        env.extend(cfg.environment.clone());

        let mut args: Vec<String> = vec![
            "--cvar".into(),
            format!("watchdog.key={}", self.key),
            "--cvar".into(),
            format!("watchdog.baseUrl={}", self.admin_base_url),
            "--config-file".into(),
            "config.toml".into(),
            "--data-dir".into(),
            "data".into(),
        ];
        args.extend(cfg.arguments.iter().cloned());

        let program = PathBuf::from(cfg.run_command.as_deref().unwrap_or("bin/Robust.Server"));

        InstanceSpec {
            id: self.key.clone(),
            version: version.to_string(),
            cwd: self.instance_dir(),
            program,
            args,
            env,
            cpus: cfg.cpus.clone(),
            output_lines: cfg.crash_output_lines,
        }
    }
}
