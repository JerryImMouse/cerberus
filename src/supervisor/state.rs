use std::time::Instant;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Stopped,
    Starting,
    Running {
        pid: u32,
        version: String,
        uptime_secs: u64,
        last_ping_secs_ago: Option<u64>,
        restart_at_round_end: Option<String>,
        game: Option<super::Game>,
    },
    Backoff {
        wait_secs: u64,
        failures: u32,
    },
    Stopping,
    Updating,
    // could not install or spawn; tried again after a backoff
    Failed {
        reason: String,
        retry_in_secs: u64,
        failures: u32,
    },
}

pub(super) enum InternalState {
    Stopped,
    Starting,
    Running {
        pid: u32,
        started_at: Instant,
        version: String,
        restart_at_round_end: Option<String>,
    },
    Backoff {
        until: Instant,
        failures: u32,
    },
    Stopping,
    Updating,
    Failed {
        reason: String,
        retry_at: Instant,
        failures: u32,
    },
}

impl InternalState {
    pub(super) fn snapshot(&self, last_ping: Option<Instant>, game: Option<super::Game>) -> Status {
        match self {
            Self::Stopped => Status::Stopped,
            Self::Starting => Status::Starting,
            Self::Running {
                pid,
                started_at,
                version,
                restart_at_round_end,
            } => Status::Running {
                pid: *pid,
                version: version.clone(),
                uptime_secs: started_at.elapsed().as_secs(),
                last_ping_secs_ago: last_ping.map(|t| t.elapsed().as_secs()),
                restart_at_round_end: restart_at_round_end.clone(),
                game,
            },
            Self::Backoff { until, failures } => Status::Backoff {
                wait_secs: until.saturating_duration_since(Instant::now()).as_secs(),
                failures: *failures,
            },
            Self::Stopping => Status::Stopping,
            Self::Updating => Status::Updating,
            Self::Failed {
                reason,
                retry_at,
                failures,
            } => Status::Failed {
                reason: reason.clone(),
                retry_in_secs: retry_at.saturating_duration_since(Instant::now()).as_secs(),
                failures: *failures,
            },
        }
    }
}
