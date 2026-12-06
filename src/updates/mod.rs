mod error;
mod utils;
use std::path::PathBuf;

use tokio_util::sync::CancellationToken;

pub use error::{UResult, UpdateError};

pub mod manifest;

/// Which build an update aims for: `pin` if set, otherwise the newest one
/// unless that is `skip`.
#[derive(Debug, Clone, Default)]
pub struct UpdatePolicy {
    pub pin: Option<String>,
    pub skip: Option<String>,
}

#[async_trait::async_trait]
pub trait UpdateProvider: Send + Sync {
    /// Whether the build `policy` aims for differs from `current_version`.
    async fn check_for_updates(
        &self,
        current_version: Option<String>,
        policy: &UpdatePolicy,
    ) -> UResult<bool>;
    /// Installs the build `policy` aims for into `path`, keeping the one it
    /// replaces next to it as `<path>.prev`. `Ok(None)` means there was
    /// nothing to install; any failure is an `Err`. `cancel` ends it with
    /// `UpdateError::Cancelled` while downloading, never once files move.
    async fn run_update(
        &self,
        current_version: Option<String>,
        policy: &UpdatePolicy,
        path: PathBuf,
        cancel: &CancellationToken,
    ) -> UResult<Option<String>>;
}
