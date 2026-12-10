use std::{
    collections::{HashMap, VecDeque},
    io,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{Arc, Mutex},
};

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

mod dotnet;
mod process;
pub use process::{
    LogBus, ProcessInstanceProvider, SilenceRegistry, kill_all, new_log_broadcaster,
};

mod error;
pub use error::{IResult, InstanceError};

#[derive(Debug, Clone)]
pub struct InstanceSpec {
    pub id: String,
    pub version: String,
    pub cwd: PathBuf,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cpus: Option<Vec<usize>>,
    pub output_lines: usize,
}

pub struct InstanceHandle {
    pub id: String,
    pub version: String,
    pub pid: u32,
    pub wait: JoinHandle<io::Result<ExitStatus>>,
    pub stop: CancellationToken,
    pub kill: CancellationToken,
    /// Complete once `wait` has finished.
    pub output: Arc<OutputTail>,
}

const MAX_LINE_CHARS: usize = 1000;

/// The last lines a process printed, stdout and stderr interleaved.
#[derive(Debug)]
pub struct OutputTail {
    cap: usize,
    lines: Mutex<VecDeque<String>>,
}

impl OutputTail {
    pub fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            cap,
            lines: Mutex::new(VecDeque::with_capacity(cap)),
        })
    }

    pub fn push(&self, line: &str) {
        if self.cap == 0 {
            return;
        }
        let line = match line.char_indices().nth(MAX_LINE_CHARS) {
            Some((cut, _)) => format!("{}…", &line[..cut]),
            None => line.to_string(),
        };
        let mut lines = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        if lines.len() == self.cap {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    pub fn snapshot(&self) -> Vec<String> {
        let lines = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        lines.iter().cloned().collect()
    }
}

#[async_trait::async_trait]
pub trait InstanceProvider: Send + Sync {
    async fn spawn(&self, spec: InstanceSpec) -> IResult<InstanceHandle>;

    /// Has the .NET server in the process group led by `pid` write a dump of
    /// itself to `path`. `tmpdir` is the TMPDIR it was started with, if set.
    async fn dump(
        &self,
        pid: u32,
        tmpdir: Option<&str>,
        path: &Path,
        kind: crate::config::DumpType,
    ) -> io::Result<()>;
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn output_tail_keeps_the_newest_lines_and_cuts_long_ones() {
        let tail = OutputTail::new(2);
        for line in ["a", "b", "c"] {
            tail.push(line);
        }
        assert_eq!(tail.snapshot(), ["b", "c"]);

        tail.push(&"é".repeat(MAX_LINE_CHARS + 5));
        let long = tail.snapshot().pop().unwrap();
        assert_eq!(long.chars().count(), MAX_LINE_CHARS + 1);
        assert!(long.ends_with('…'));

        let off = OutputTail::new(0);
        off.push("a");
        assert!(off.snapshot().is_empty());
    }
}
