use std::collections::HashMap;

use serde::Serialize;
use sqlx::{Row, SqlitePool};

use crate::db::DResult;

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Start,
    Crashed,
    CleanExit,
    HeartbeatLost,
    Admin,
    SpawnFailed,
    Rollback,
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Start => "start",
            Kind::Crashed => "crashed",
            Kind::CleanExit => "clean_exit",
            Kind::HeartbeatLost => "heartbeat_lost",
            Kind::Admin => "admin",
            Kind::SpawnFailed => "spawn_failed",
            Kind::Rollback => "rollback",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Incident {
    pub id: i64,
    pub instance_key: String,
    pub ts: i64,
    pub kind: String,
    pub detail: Option<String>,
    // the server's last output lines, kept for the newest crashes only
    pub output: Option<String>,
}

const KEEP_OUTPUT: i64 = 20;

pub async fn record(pool: &SqlitePool, key: &str, kind: Kind, detail: Option<&str>) {
    record_with_output(pool, key, kind, detail, None).await;
}

pub async fn record_with_output(
    pool: &SqlitePool,
    key: &str,
    kind: Kind,
    detail: Option<&str>,
    output: Option<&str>,
) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let res = sqlx::query(
        "INSERT INTO incidents (instance_key, ts, kind, detail, output) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(key)
    .bind(now)
    .bind(kind.as_str())
    .bind(detail)
    .bind(output)
    .execute(pool)
    .await;
    if let Err(e) = res {
        tracing::warn!(error = %e, instance = %key, kind = kind.as_str(), "failed to record incident");
        return;
    }
    if output.is_some()
        && let Err(e) = forget_old_output(pool, key).await
    {
        tracing::warn!(error = %e, instance = %key, "failed to drop old crash output");
    }
}

// a crash loop would otherwise grow the db by a screenful every restart
async fn forget_old_output(pool: &SqlitePool, key: &str) -> DResult<()> {
    sqlx::query(
        "UPDATE incidents SET output = NULL
         WHERE instance_key = ? AND output IS NOT NULL AND id NOT IN (
             SELECT id FROM incidents WHERE instance_key = ? AND output IS NOT NULL
             ORDER BY id DESC LIMIT ?
         )",
    )
    .bind(key)
    .bind(key)
    .bind(KEEP_OUTPUT)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list_recent(pool: &SqlitePool, key: &str, limit: i64) -> DResult<Vec<Incident>> {
    let rows = sqlx::query(
        "SELECT id, instance_key, ts, kind, detail, output
         FROM incidents WHERE instance_key = ? ORDER BY ts DESC, id DESC LIMIT ?",
    )
    .bind(key)
    .bind(limit)
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(Incident {
            id: r.try_get("id")?,
            instance_key: r.try_get("instance_key")?,
            ts: r.try_get("ts")?,
            kind: r.try_get("kind")?,
            detail: r.try_get::<Option<String>, _>("detail")?,
            output: r.try_get::<Option<String>, _>("output")?,
        });
    }
    Ok(out)
}

// incidents of each kind for one instance, in one pass over its rows
pub async fn counts_by_kind(pool: &SqlitePool, key: &str) -> DResult<HashMap<String, u64>> {
    let rows = sqlx::query(
        "SELECT kind, COUNT(*) AS n FROM incidents WHERE instance_key = ? GROUP BY kind",
    )
    .bind(key)
    .fetch_all(pool)
    .await?;
    let mut out = HashMap::with_capacity(rows.len());
    for r in rows {
        let n: i64 = r.try_get("n")?;
        out.insert(r.try_get("kind")?, n.max(0) as u64);
    }
    Ok(out)
}

#[cfg(test)]
mod test {
    use super::*;

    #[tokio::test]
    async fn output_is_kept_for_the_newest_crashes_only() {
        let dir = tempfile::tempdir().unwrap();
        let pool = crate::db::setup(dir.path().join("db.sqlite"))
            .await
            .unwrap();
        for i in 0..KEEP_OUTPUT + 5 {
            let out = format!("crash {i}");
            record_with_output(&pool, "a", Kind::Crashed, None, Some(&out)).await;
        }
        record_with_output(&pool, "b", Kind::Crashed, None, Some("other server")).await;

        let rows = list_recent(&pool, "a", 1000).await.unwrap();
        let kept: Vec<_> = rows.iter().filter_map(|r| r.output.as_deref()).collect();
        assert_eq!(kept.len(), KEEP_OUTPUT as usize);
        assert_eq!(kept[0], format!("crash {}", KEEP_OUTPUT + 4));
        // the rows themselves stay, only their output goes
        assert_eq!(rows.len(), KEEP_OUTPUT as usize + 5);
        let other = list_recent(&pool, "b", 10).await.unwrap();
        assert_eq!(other[0].output.as_deref(), Some("other server"));
    }
}
