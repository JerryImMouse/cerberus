use sqlx::{Row, SqlitePool};

use crate::db::DResult;

#[derive(Debug, Clone)]
pub struct Server {
    pub key: String,
    pub version: Option<String>,
}

pub async fn create(d: &SqlitePool, key: &str, version: &str) -> DResult<Server> {
    Ok(sqlx::query_as!(
        Server,
        "INSERT INTO servers (key, version) VALUES (?, ?) RETURNING *",
        key,
        version
    )
    .fetch_one(d)
    .await?)
}

#[derive(Debug, Clone, Default)]
pub struct Installed {
    pub current: Option<String>,
    // what bin.prev holds
    pub previous: Option<String>,
    // left by a rollback; updates won't install it again
    pub skipped: Option<String>,
}

pub async fn installed(d: &SqlitePool, key: &str) -> DResult<Installed> {
    let row =
        sqlx::query("SELECT version, previous_version, skipped_version FROM servers WHERE key = ?")
            .bind(key)
            .fetch_optional(d)
            .await?;
    let Some(row) = row else {
        return Ok(Installed::default());
    };
    Ok(Installed {
        current: row.try_get("version")?,
        previous: row.try_get("previous_version")?,
        skipped: row.try_get("skipped_version")?,
    })
}

/// Records a new install. `previous` is the version it moved aside, if it
/// replaced one; otherwise the recorded previous version stays.
pub async fn set_installed(
    d: &SqlitePool,
    key: &str,
    version: &str,
    previous: Option<&str>,
) -> DResult<()> {
    sqlx::query(
        "INSERT INTO servers (key, version, previous_version) VALUES (?, ?, ?)
         ON CONFLICT (key) DO UPDATE SET
             version = excluded.version,
             previous_version = COALESCE(excluded.previous_version, servers.previous_version)",
    )
    .bind(key)
    .bind(version)
    .bind(previous)
    .execute(d)
    .await?;
    Ok(())
}

pub async fn set_rolled_back(d: &SqlitePool, key: &str, to: &str, from: &str) -> DResult<()> {
    sqlx::query(
        "UPDATE servers SET version = ?, previous_version = ?, skipped_version = ? WHERE key = ?",
    )
    .bind(to)
    .bind(from)
    .bind(from)
    .bind(key)
    .execute(d)
    .await?;
    Ok(())
}

pub async fn find_by_key(d: &SqlitePool, key: &str) -> DResult<Option<Server>> {
    Ok(
        sqlx::query_as!(Server, "SELECT * FROM servers WHERE key = ?", key)
            .fetch_optional(d)
            .await?,
    )
}
