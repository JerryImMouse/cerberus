// axum's `Response` is a bit large to be used as an `Err` variant
// I don't care :)
#![allow(clippy::result_large_err)]

pub mod cli;
pub mod config;

#[cfg(feature = "daemon")]
pub mod api;
#[cfg(feature = "daemon")]
pub mod db;
#[cfg(feature = "daemon")]
pub mod instances;
#[cfg(feature = "daemon")]
pub mod logging;
#[cfg(feature = "daemon")]
pub mod notify;
#[cfg(feature = "daemon")]
pub mod supervisor;
#[cfg(feature = "daemon")]
pub mod updates;
#[cfg(feature = "daemon")]
pub mod utils;

pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    use clap::Parser;
    cli::Cli::parse().dispatch().await
}

#[cfg(feature = "daemon")]
mod daemon_impl {
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    use crate::{config::SharedWatchdogConfig, supervisor::Watchdog};

    pub async fn daemon(
        cfg: SharedWatchdogConfig,
        config_path: std::path::PathBuf,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::{api, db, logging};
        let loki_info = logging::setup(cfg.clone())?;
        for warning in cfg.warnings() {
            tracing::warn!("{warning}");
        }
        let db = db::setup(&cfg.database.file).await?;
        let admin_base_url = local_base_url(&cfg.admin.bind);
        // before any server starts: they need it for their heartbeats
        let listener = api::bind(&cfg)
            .await
            .inspect_err(|e| tracing::error!(error = %e, "cannot start the admin API"))?;

        let watchdog = Arc::new(Watchdog::new(cfg.clone(), db, admin_base_url, config_path));

        let shutdown = CancellationToken::new();
        install_signal_handlers(shutdown.clone());

        let api_cfg = cfg.clone();
        let api_wd = watchdog.clone();
        let api_shutdown = shutdown.clone();
        let api_task = tokio::spawn(async move {
            let res = api::serve(listener, api_cfg, api_wd, api_shutdown.clone()).await;
            if let Err(e) = &res {
                // nothing can reach cerberus any more, heartbeats included
                tracing::error!(error = %e, "admin API stopped; shutting down");
                api_shutdown.cancel();
            }
            res
        });

        // an admin's `cerberus shutdown` ends the daemon like SIGTERM does
        let exit = watchdog.exit_requested();
        let signal_shutdown = shutdown.clone();
        tokio::spawn(async move {
            exit.cancelled().await;
            signal_shutdown.cancel();
        });

        tracing::info!("watchdog ready");
        shutdown.cancelled().await;
        tracing::info!("shutdown requested; draining");

        watchdog.shutdown_all().await;
        // The API server takes its own shutdown from the same token.
        let api_result = api_task.await;

        if let Some((controller, handle)) = loki_info {
            controller.shutdown().await;
            let _ = handle.await;
        }
        tracing::info!("bye");
        match api_result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(format!("admin API failed: {e}").into()),
            Err(e) => Err(format!("admin API task failed: {e}").into()),
        }
    }

    fn local_base_url(bind: &str) -> String {
        let (host, port) = bind.rsplit_once(':').unwrap_or(("127.0.0.1", "5000"));
        let host = if host == "0.0.0.0" || host == "[::]" || host.is_empty() {
            "127.0.0.1"
        } else {
            host
        };
        format!("http://{host}:{port}")
    }

    #[cfg(unix)]
    fn install_signal_handlers(token: CancellationToken) {
        use tokio::signal::unix::{SignalKind, signal};
        tokio::spawn(async move {
            let mut sigterm = match signal(SignalKind::terminate()) {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!(error = %e, "failed to install SIGTERM handler");
                    return;
                }
            };
            let mut sigint = match signal(SignalKind::interrupt()) {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!(error = %e, "failed to install SIGINT handler");
                    return;
                }
            };
            tokio::select! {
                _ = sigterm.recv() => tracing::info!("SIGTERM received"),
                _ = sigint.recv() => tracing::info!("SIGINT received"),
            }
            token.cancel();
            tokio::select! {
                _ = sigterm.recv() => {}
                _ = sigint.recv() => {}
            }
            force_exit();
        });
    }

    #[cfg(not(unix))]
    fn install_signal_handlers(token: CancellationToken) {
        tokio::spawn(async move {
            if let Err(e) = tokio::signal::ctrl_c().await {
                tracing::error!(error = %e, "failed to install ctrl-c handler");
                return;
            }
            tracing::info!("ctrl-c received");
            token.cancel();
            if tokio::signal::ctrl_c().await.is_ok() {
                force_exit();
            }
        });
    }

    fn force_exit() -> ! {
        tracing::warn!("second signal; killing game servers and exiting now");
        crate::instances::kill_all();
        std::process::exit(1);
    }
} // mod daemon_impl

#[cfg(feature = "daemon")]
pub use daemon_impl::daemon;
