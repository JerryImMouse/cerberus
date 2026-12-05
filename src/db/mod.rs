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

    sqlx::migrate!().run(&pool).await?;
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
}
