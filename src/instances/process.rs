use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
    process::{ExitStatus, Stdio},
    sync::{Arc, LazyLock, Mutex, RwLock},
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::{Child, Command},
    sync::broadcast,
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use super::{IResult, InstanceHandle, InstanceProvider, InstanceSpec, OutputTail};

const STOP_GRACE: Duration = Duration::from_secs(30);

const LOG_BROADCAST_CAP: usize = 256;

// how long an exited server's pipes get to drain into the output tail;
// a grandchild holding them open must not delay the restart for long
const PIPE_DRAIN: Duration = Duration::from_secs(2);

// every running server, so a forced exit can take them down: kill_on_drop
// doesn't run when the process exits
static RUNNING: LazyLock<Mutex<HashSet<u32>>> = LazyLock::new(Default::default);

/// SIGKILLs every server this process started that is still running.
pub fn kill_all() {
    let pids = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(unix)]
    for &pid in pids.iter() {
        use nix::{
            sys::signal::{Signal, kill},
            unistd::Pid,
        };
        if let Ok(pid) = i32::try_from(pid) {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pids;
}

fn set_running(pid: u32, running: bool) {
    if pid == 0 {
        return;
    }
    let mut pids = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if running {
        pids.insert(pid);
    } else {
        pids.remove(&pid);
    }
}

pub type SilenceRegistry = Arc<RwLock<HashSet<String>>>;
pub type LogBus = Arc<RwLock<HashMap<String, broadcast::Sender<String>>>>;

pub fn new_log_broadcaster() -> broadcast::Sender<String> {
    let (tx, _rx) = broadcast::channel(LOG_BROADCAST_CAP);
    tx
}

pub struct ProcessInstanceProvider {
    silenced: SilenceRegistry,
    log_bus: LogBus,
}

impl ProcessInstanceProvider {
    pub fn new(silenced: SilenceRegistry, log_bus: LogBus) -> Self {
        Self { silenced, log_bus }
    }
}

#[async_trait::async_trait]
impl InstanceProvider for ProcessInstanceProvider {
    async fn spawn(&self, spec: InstanceSpec) -> IResult<InstanceHandle> {
        tokio::fs::create_dir_all(&spec.cwd).await?;
        let cwd = tokio::fs::canonicalize(&spec.cwd).await?;
        let program = if spec.program.is_absolute() {
            spec.program.clone()
        } else {
            cwd.join(&spec.program)
        };
        make_executable(&program).await?;

        let mut command = Command::new(&program);
        command
            .args(&spec.args)
            .envs(&spec.env)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // don't orphan servers if the supervisor task drops without stopping.
            .kill_on_drop(true);
        if let Some(cpus) = &spec.cpus {
            pin_to_cpus(&spec.id, &mut command, cpus)?;
        }
        let mut child = command.spawn()?;

        let pid = child.id().unwrap_or_default();
        set_running(pid, true);
        let id = spec.id.clone();
        tracing::info!(
            instance = %id, version = %spec.version, pid,
            program = %program.display(), "instance started"
        );

        let output = OutputTail::new(spec.output_lines);
        let mut pumps = Vec::new();
        if let Some(out) = child.stdout.take() {
            pumps.push(tokio::spawn(pump(
                id.clone(),
                out,
                false,
                self.silenced.clone(),
                self.log_bus.clone(),
                output.clone(),
            )));
        }
        if let Some(err) = child.stderr.take() {
            pumps.push(tokio::spawn(pump(
                id.clone(),
                err,
                true,
                self.silenced.clone(),
                self.log_bus.clone(),
                output.clone(),
            )));
        }

        let stop = CancellationToken::new();
        let kill = CancellationToken::new();
        let stop_c = stop.clone();
        let kill_c = kill.clone();
        let id_c = id.clone();
        let wait: JoinHandle<io::Result<ExitStatus>> = tokio::spawn(async move {
            let status = supervise_child(&id_c, &mut child, pid, stop_c, kill_c).await;
            set_running(pid, false);
            // the last lines, usually the reason it died, may still be in the pipe
            let drained = async {
                for pump in pumps {
                    let _ = pump.await;
                }
            };
            let _ = tokio::time::timeout(PIPE_DRAIN, drained).await;
            status
        });

        Ok(InstanceHandle {
            id: spec.id,
            version: spec.version,
            pid,
            wait,
            stop,
            kill,
            output,
        })
    }
}

async fn supervise_child(
    id: &str,
    child: &mut Child,
    pid: u32,
    stop: CancellationToken,
    kill: CancellationToken,
) -> io::Result<ExitStatus> {
    tokio::select! {
        biased;
        _ = kill.cancelled() => {
            tracing::warn!(instance = %id, "force kill requested");
            child.kill().await?;
            child.wait().await
        }
        _ = stop.cancelled() => terminate(id, child, pid, STOP_GRACE).await,
        status = child.wait() => {
            match &status {
                Ok(s) => tracing::info!(instance = %id, status = %s, "instance exited on its own"),
                Err(e) => tracing::error!(instance = %id, error = %e, "waiting on instance failed"),
            }
            status
        }
    }
}

#[cfg(target_os = "linux")]
fn pin_to_cpus(_id: &str, command: &mut Command, cpus: &[usize]) -> io::Result<()> {
    use nix::{
        sched::{CpuSet, sched_setaffinity},
        unistd::Pid,
    };
    let mut set = CpuSet::new();
    for &cpu in cpus {
        set.set(cpu)?;
    }
    // in the child before exec, so .NET sizes its GC heaps and thread pool for this set
    unsafe {
        command.pre_exec(move || Ok(sched_setaffinity(Pid::from_raw(0), &set)?));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn pin_to_cpus(id: &str, _command: &mut Command, _cpus: &[usize]) -> io::Result<()> {
    tracing::warn!(instance = %id, "cpus is only supported on linux; ignoring");
    Ok(())
}

async fn terminate(
    id: &str,
    child: &mut Child,
    pid: u32,
    grace: Duration,
) -> io::Result<ExitStatus> {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(pid) {
        use nix::{
            sys::signal::{Signal, kill},
            unistd::Pid,
        };
        let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        let _ = child.start_kill();
    }

    match tokio::time::timeout(grace, child.wait()).await {
        Ok(status) => status,
        Err(_) => {
            tracing::warn!(instance = %id, ?grace, "grace period expired, killing");
            child.kill().await?;
            child.wait().await
        }
    }
}

async fn pump<R: AsyncRead + Unpin>(
    id: String,
    reader: R,
    is_stderr: bool,
    silenced: SilenceRegistry,
    log_bus: LogBus,
    tail: Arc<OutputTail>,
) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // a server can print anything; one bad byte must not stop the pump
        let line = String::from_utf8_lossy(trim_newline(&buf)).into_owned();
        tail.push(&line);
        if let Ok(guard) = log_bus.read()
            && let Some(tx) = guard.get(&id)
        {
            let _ = tx.send(line.clone());
        }
        if silenced.read().map(|s| s.contains(&id)).unwrap_or(false) {
            continue;
        }
        if is_stderr {
            tracing::warn!(target: "instance", instance = %id, "{line}");
        } else {
            tracing::info!(target: "instance", instance = %id, "{line}");
        }
    }
}

fn trim_newline(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

#[cfg(unix)]
async fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = tokio::fs::metadata(path).await?.permissions();
    perms.set_mode(perms.mode() | 0o111);
    tokio::fs::set_permissions(path, perms).await
}

#[cfg(not(unix))]
async fn make_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod test {
    use super::*;
    use nix::{
        sched::{CpuSet, sched_getaffinity},
        unistd::Pid,
    };

    #[tokio::test]
    async fn stop_sends_sigterm_and_lets_the_process_exit_itself() {
        let dir = tempfile::tempdir().unwrap();
        // exits 0 only through its TERM handler
        std::fs::write(
            dir.path().join("run.sh"),
            "#!/bin/sh\ntrap 'exit 0' TERM\nwhile :; do sleep 0.05; done\n",
        )
        .unwrap();
        let provider = ProcessInstanceProvider::new(
            Arc::new(RwLock::new(HashSet::new())),
            Arc::new(RwLock::new(HashMap::new())),
        );
        let handle = provider
            .spawn(super::super::InstanceSpec {
                id: "t".into(),
                version: "v".into(),
                cwd: dir.path().to_path_buf(),
                program: "run.sh".into(),
                args: vec![],
                env: HashMap::new(),
                cpus: None,
                output_lines: 0,
            })
            .await
            .unwrap();
        // let the shell install its trap
        tokio::time::sleep(Duration::from_millis(200)).await;
        handle.stop.cancel();
        let status = tokio::time::timeout(Duration::from_secs(5), handle.wait)
            .await
            .expect("exited well within the grace period")
            .unwrap()
            .unwrap();
        assert!(
            status.success(),
            "exited through its TERM handler: {status}"
        );
    }

    #[tokio::test]
    async fn invalid_utf8_does_not_stop_the_pump() {
        let bus: LogBus = Arc::new(RwLock::new(HashMap::new()));
        let tx = new_log_broadcaster();
        let mut rx = tx.subscribe();
        bus.write().unwrap().insert("t".into(), tx);
        let output: &[u8] = b"one\n\xff\xfe two\r\nthree";
        let tail = OutputTail::new(2);
        pump(
            "t".into(),
            output,
            false,
            Arc::new(RwLock::new(HashSet::new())),
            bus,
            tail.clone(),
        )
        .await;
        assert_eq!(tail.snapshot(), ["\u{fffd}\u{fffd} two", "three"]);
        let mut lines = Vec::new();
        while let Ok(line) = rx.try_recv() {
            lines.push(line);
        }
        assert_eq!(lines, ["one", "\u{fffd}\u{fffd} two", "three"]);
    }

    #[tokio::test]
    async fn output_tail_keeps_the_last_lines_before_exit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("run.sh"),
            "#!/bin/sh\ni=1\nwhile [ $i -le 100 ]; do echo line $i; i=$((i+1)); done\n\
             echo boom\nexit 3\n",
        )
        .unwrap();
        let provider = ProcessInstanceProvider::new(
            Arc::new(RwLock::new(HashSet::new())),
            Arc::new(RwLock::new(HashMap::new())),
        );
        let handle = provider
            .spawn(super::super::InstanceSpec {
                id: "t".into(),
                version: "v".into(),
                cwd: dir.path().to_path_buf(),
                program: "run.sh".into(),
                args: vec![],
                env: HashMap::new(),
                cpus: None,
                output_lines: 5,
            })
            .await
            .unwrap();
        let status = handle.wait.await.unwrap().unwrap();
        assert_eq!(status.code(), Some(3));
        assert_eq!(
            handle.output.snapshot(),
            ["line 97", "line 98", "line 99", "line 100", "boom"]
        );
    }

    #[tokio::test]
    async fn exit_waits_for_output_still_in_the_pipe() {
        let dir = tempfile::tempdir().unwrap();
        // the line arrives after the exit, well inside PIPE_DRAIN
        std::fs::write(
            dir.path().join("run.sh"),
            "#!/bin/sh\necho dying\n(sleep 0.3; echo last words) &\nexit 3\n",
        )
        .unwrap();
        let provider = ProcessInstanceProvider::new(
            Arc::new(RwLock::new(HashSet::new())),
            Arc::new(RwLock::new(HashMap::new())),
        );
        let handle = provider
            .spawn(super::super::InstanceSpec {
                id: "t".into(),
                version: "v".into(),
                cwd: dir.path().to_path_buf(),
                program: "run.sh".into(),
                args: vec![],
                env: HashMap::new(),
                cpus: None,
                output_lines: 5,
            })
            .await
            .unwrap();
        handle.wait.await.unwrap().unwrap();
        assert_eq!(handle.output.snapshot(), ["dying", "last words"]);
    }

    #[tokio::test]
    async fn child_starts_pinned() {
        let allowed = sched_getaffinity(Pid::from_raw(0)).unwrap();
        let cpu = (0..CpuSet::count())
            .find(|&c| allowed.is_set(c).unwrap())
            .unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", "grep Cpus_allowed_list /proc/self/status"]);
        pin_to_cpus("test", &mut command, &[cpu]).unwrap();
        let out = command.output().await.unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!("Cpus_allowed_list:\t{cpu}")
        );
    }
}
