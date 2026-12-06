use std::sync::atomic::{AtomicU64, Ordering};

use super::Inner;
use crate::db::{self, incidents::Kind};

const TRACKED: [Kind; 5] = [
    Kind::Start,
    Kind::Crashed,
    Kind::CleanExit,
    Kind::HeartbeatLost,
    Kind::Rollback,
];

#[derive(Default)]
pub(super) struct Totals {
    starts: AtomicU64,
    crashes: AtomicU64,
    clean_exits: AtomicU64,
    heartbeat_lost: AtomicU64,
    rollbacks: AtomicU64,
}

impl Totals {
    fn slot(&self, kind: Kind) -> Option<&AtomicU64> {
        match kind {
            Kind::Start => Some(&self.starts),
            Kind::Crashed => Some(&self.crashes),
            Kind::CleanExit => Some(&self.clean_exits),
            Kind::HeartbeatLost => Some(&self.heartbeat_lost),
            Kind::Rollback => Some(&self.rollbacks),
            Kind::Admin | Kind::SpawnFailed => None,
        }
    }
}

impl Inner {
    // counts every kind in one query the first time; after that, record()
    // keeps the totals current without touching the db. A failed load is
    // retried on the next call.
    async fn totals(&self) -> Result<&Totals, db::DatabaseError> {
        self.totals
            .get_or_try_init(|| async {
                let counts = db::incidents::counts_by_kind(&self.db, &self.key).await?;
                let totals = Totals::default();
                for kind in TRACKED {
                    let n = counts.get(kind.as_str()).copied().unwrap_or(0);
                    totals
                        .slot(kind)
                        .expect("tracked kind")
                        .store(n, Ordering::Relaxed);
                }
                Ok(totals)
            })
            .await
    }

    pub(super) async fn incident_total(&self, kind: Kind) -> Option<u64> {
        let totals = self.totals().await.ok()?;
        Some(totals.slot(kind)?.load(Ordering::Relaxed))
    }

    pub(super) async fn record(&self, kind: Kind, detail: Option<&str>) {
        self.record_with_output(kind, detail, None).await;
    }

    pub(super) async fn record_with_output(
        &self,
        kind: Kind,
        detail: Option<&str>,
        output: Option<&str>,
    ) {
        // load before inserting, so the new row isn't counted by the load and the bump
        let totals = self.totals().await;
        db::incidents::record_with_output(&self.db, &self.key, kind, detail, output).await;
        match totals {
            Ok(t) => {
                if let Some(slot) = t.slot(kind) {
                    slot.fetch_add(1, Ordering::Relaxed);
                }
            }
            // not loaded yet; the row is in the db, so the next load counts it
            Err(e) => {
                tracing::warn!(instance = %self.key, error = %e, "incident totals unavailable")
            }
        }
    }
}
