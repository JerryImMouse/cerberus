mod error;
mod utils;
use std::path::PathBuf;

pub use error::{UResult, UpdateError};

pub mod manifest;

#[async_trait::async_trait]
pub trait UpdateProvider: Send + Sync {
    /// Whether the newest build differs from `current_version`.
    async fn check_for_updates(&self, current_version: Option<String>) -> UResult<bool>;
    /// Installs the newest build into `path`. `Ok(None)` means there was
    /// nothing newer to install; any failure is an `Err`.
    async fn run_update(
        &self,
        current_version: Option<String>,
        path: PathBuf,
    ) -> UResult<Option<String>>;
}
