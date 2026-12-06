use std::{collections::HashMap, str::FromStr};

use tokio::task::JoinHandle;
use tracing::level_filters::LevelFilter;
use tracing_loki::BackgroundTaskController;
use tracing_subscriber::{
    Layer, filter::Targets, fmt::MakeWriter, layer::SubscriberExt, registry::Registry,
    util::SubscriberInitExt,
};

use crate::config::{ConsoleLoggingConfig, LokiLoggingConfig, SharedWatchdogConfig};

type BoxLayer = Box<dyn Layer<Registry> + Send + Sync + 'static>;

fn build_filter(default: LevelFilter, overrides: &HashMap<String, String>) -> Targets {
    let mut t = Targets::new().with_default(default);
    for (target, level) in overrides {
        match LevelFilter::from_str(level) {
            Ok(l) => t = t.with_target(target.as_str(), l),
            // tracing isn't initialized yet, so eprintln
            Err(_) => eprintln!("logging: invalid level {level:?} for target {target:?}"),
        }
    }
    t
}

fn loki_filter(default: LevelFilter, overrides: &HashMap<String, String>) -> Targets {
    ["hyper", "hyper_util", "reqwest", "h2", "tracing_loki"]
        .into_iter()
        .fold(build_filter(default, overrides), |t, name| {
            t.with_target(name, LevelFilter::OFF)
        })
}

pub fn setup(
    c: SharedWatchdogConfig,
) -> Result<Option<(BackgroundTaskController, JoinHandle<()>)>, tracing_loki::Error> {
    let mut layers: Vec<BoxLayer> = Vec::new();
    let level = LevelFilter::from_str(&c.logging.level).unwrap_or(LevelFilter::INFO);

    if let Some(console) = &c.logging.console
        && console.enabled
    {
        layers.push(console_layer(
            console,
            level,
            &c.logging.overrides,
            std::io::stdout,
        ));
    }

    let loki_data = if let Some(loki) = &c.logging.loki
        && loki.enabled
    {
        let (layer, handle, controller) = loki_layer(loki, level, &c.logging.overrides)?;
        layers.push(layer);
        Some((controller, handle))
    } else {
        None
    };

    let layers_len = layers.len();
    tracing_subscriber::registry().with(layers).init();

    tracing::info!(providers = %layers_len, "tracing initialized");
    Ok(loki_data)
}

fn console_layer<W>(
    c: &ConsoleLoggingConfig,
    default: LevelFilter,
    overrides: &HashMap<String, String>,
    writer: W,
) -> BoxLayer
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let layer = tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_level(true)
        .with_file(true)
        .with_ansi(c.ansi)
        // `ansi` is about our colours; server output is never trusted
        .with_ansi_sanitization(true);
    let filter = build_filter(default, overrides);
    if c.compact {
        layer.compact().with_filter(filter).boxed()
    } else {
        layer.with_filter(filter).boxed()
    }
}

fn loki_layer(
    c: &LokiLoggingConfig,
    default: LevelFilter,
    overrides: &HashMap<String, String>,
) -> Result<(BoxLayer, JoinHandle<()>, BackgroundTaskController), tracing_loki::Error> {
    let mut builder = tracing_loki::builder();
    for (name, value) in c.labels.iter() {
        builder = builder.label(name, value)?;
    }

    let (layer, controller, task) = builder.build_controller_url(c.endpoint.clone())?;
    let handle = tokio::spawn(task);

    Ok((
        layer.with_filter(loki_filter(default, overrides)).boxed(),
        handle,
        controller,
    ))
}

#[cfg(test)]
mod test {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'w> MakeWriter<'w> for Captured {
        type Writer = Captured;
        fn make_writer(&'w self) -> Captured {
            self.clone()
        }
    }

    fn console(toml: &str, log: impl FnOnce()) -> String {
        let cfg: ConsoleLoggingConfig = toml::from_str(toml).unwrap();
        let out = Captured::default();
        let layer = console_layer(&cfg, LevelFilter::INFO, &HashMap::new(), out.clone());
        tracing::subscriber::with_default(Registry::default().with(layer), log);
        String::from_utf8(out.0.lock().unwrap().clone()).unwrap()
    }

    #[test]
    fn server_output_cannot_drive_a_terminal_without_colours_either() {
        for ansi in [true, false] {
            let out = console(
                &format!("enabled = true\nansi = {ansi}\ncompact = false"),
                || {
                    let line = "player: \x1b]52;c;ZXZpbA==\x07";
                    tracing::info!(target: "instance", instance = "main", "{line}");
                },
            );
            assert!(!out.contains("\x1b]52"), "ansi = {ansi}: {out:?}");
        }
    }

    #[test]
    fn compact_changes_the_console_format() {
        let log = || {
            let span = tracing::info_span!("download", version = "v2");
            let _entered = span.enter();
            tracing::info!(bytes = 10, "progress");
        };
        let full = console("enabled = true\nansi = false\ncompact = false", log);
        let compact = console("enabled = true\nansi = false\ncompact = true", log);
        assert!(full.contains("download{version=\"v2\"}"), "{full:?}");
        assert!(!compact.contains("download{"), "{compact:?}");
    }
}
