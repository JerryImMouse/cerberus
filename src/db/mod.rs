use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::path::Path;

pub mod incidents;
pub mod server;

mod error;
pub use error::{DResult, DatabaseError};

pub async fn setup<P: AsRef<Path>>(file: P) -> DResult<SqlitePool> {
    // sqlite creates the file but not the directory it lives in
    if let Some(dir) = file.as_ref().parent()
        && !dir.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(dir).await?;
    }
    let pool = SqlitePoolOptions::new()
        .connect_with(
            SqliteConnectOptions::new()
                .filename(file)
                .create_if_missing(true)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
        )
        .await?;

    // A newer release may have added migrations this build doesn't know.
    // They are additive within a major version (see RELEASING.md), so this
    // build still works on that schema: skip them instead of refusing to start.
    let mut migrator = sqlx::migrate!();
    migrator.set_ignore_missing(true);
    migrator.run(&pool).await?;
    Ok(pool)
}

#[cfg(test)]
mod test {
    #[tokio::test]
    async fn setup_creates_missing_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data/nested/db.sqlite");
        super::setup(&file).await.unwrap();
        assert!(file.exists());
    }

    #[tokio::test]
    async fn opens_a_database_migrated_by_a_newer_cerberus() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("db.sqlite");
        let pool = super::setup(&file).await.unwrap();
        // what a later release leaves behind: a migration this build doesn't ship
        sqlx::query(
            "INSERT INTO _sqlx_migrations
                 (version, description, success, checksum, execution_time)
             VALUES (29990101000000, 'from a newer cerberus', TRUE, X'00', 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        for additive in [
            "CREATE TABLE added_later (id INTEGER PRIMARY KEY)",
            "ALTER TABLE servers ADD COLUMN added_later TEXT",
        ] {
            sqlx::query(additive).execute(&pool).await.unwrap();
        }
        pool.close().await;

        let pool = super::setup(&file)
            .await
            .expect("downgrading within a major must keep working");
        // this build's queries still work on the wider schema
        super::server::set_installed(&pool, "k", "v1", None)
            .await
            .unwrap();
        let installed = super::server::installed(&pool, "k").await.unwrap();
        assert_eq!(installed.current.as_deref(), Some("v1"));
    }
}
