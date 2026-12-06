use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

use tokio::sync::mpsc;

use crate::config::{EventKind, NotifierConfig};

mod deliver;
mod render;

use deliver::Target;

#[derive(Debug, Clone)]
pub struct Event {
    pub kind: EventKind,
    pub server: String,
    pub name: String,
    pub text: String,
    pub output: Option<String>,
}

const QUEUE: usize = 64;

struct Sink {
    name: String,
    cfg: NotifierConfig,
    target: Option<Arc<Target>>,
    tx: mpsc::Sender<Event>,
}

/// Sends events to the configured notifiers without ever making the caller
/// wait: each notifier has its own queue and worker, so a slow or
/// unreachable one holds up nobody.
#[derive(Clone, Default)]
pub struct Notifier {
    sinks: Arc<RwLock<Vec<Sink>>>,
}

impl Notifier {
    pub fn new(cfg: &HashMap<String, NotifierConfig>) -> Self {
        let notifier = Self::default();
        notifier.reload(cfg);
        notifier
    }

    /// Replaces the notifiers. Old workers finish their queue and exit.
    pub fn reload(&self, cfg: &HashMap<String, NotifierConfig>) {
        let mut names: Vec<&String> = cfg.keys().collect();
        names.sort();
        let mut sinks = Vec::new();
        for name in names {
            let target = match Target::build(&cfg[name]) {
                Ok(target) => Arc::new(target),
                Err(e) => {
                    tracing::error!(notifier = %name, error = %e, "cannot set up notifier");
                    continue;
                }
            };
            let (tx, rx) = mpsc::channel(QUEUE);
            tokio::spawn(worker(name.clone(), target.clone(), rx));
            sinks.push(Sink {
                name: name.clone(),
                cfg: cfg[name].clone(),
                target: Some(target),
                tx,
            });
        }
        *self.sinks.write().unwrap_or_else(|e| e.into_inner()) = sinks;
    }

    pub fn send(&self, event: Event) {
        let sinks = self.sinks.read().unwrap_or_else(|e| e.into_inner());
        for sink in sinks
            .iter()
            .filter(|s| s.cfg.wants(event.kind, &event.server))
        {
            if sink.tx.try_send(event.clone()).is_err() {
                tracing::warn!(notifier = %sink.name, kind = ?event.kind, "notification queue full; dropping");
            }
        }
    }

    pub async fn test(&self) -> Vec<(String, Result<(), String>)> {
        let targets: Vec<(String, Arc<Target>)> = {
            let sinks = self.sinks.read().unwrap_or_else(|e| e.into_inner());
            sinks
                .iter()
                .filter_map(|s| Some((s.name.clone(), s.target.clone()?)))
                .collect()
        };
        let event = Event {
            kind: EventKind::Recovered,
            server: "cerberus".into(),
            name: "cerberus".into(),
            text: "Test notification: this notifier works.".into(),
            output: None,
        };
        let mut out = Vec::new();
        for (name, target) in targets {
            out.push((name, target.deliver(&event).await));
        }
        out
    }

    // every event, unfiltered, into the returned receiver
    #[cfg(test)]
    pub fn capture() -> (Self, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel(QUEUE);
        let cfg: NotifierConfig =
            toml::from_str("type = \"discord\"\nwebhook = \"http://unused.invalid/\"").unwrap();
        let sink = Sink {
            name: "capture".into(),
            cfg,
            target: None,
            tx,
        };
        let notifier = Self::default();
        *notifier.sinks.write().unwrap() = vec![sink];
        (notifier, rx)
    }
}

async fn worker(name: String, target: Arc<Target>, mut rx: mpsc::Receiver<Event>) {
    while let Some(event) = rx.recv().await {
        if let Err(e) = target.deliver(&event).await {
            tracing::warn!(notifier = %name, kind = ?event.kind, error = %e, "notification not delivered");
        }
    }
}
