use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
    process::{ExitStatus, Stdio},
    sync::{Arc, LazyLock, Mutex, RwLock},
    time::Duration,
};

use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader},
    process::{Child, Command},
    sync::broadcast,
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use super::{IResult, InstanceHandle, InstanceProvider, InstanceSpec, OutputTail, dotnet};
use crate::config::DumpType;

const STOP_GRACE: Duration = Duration::from_secs(30);

const LOG_BROADCAST_CAP: usize = 256;

// longer lines are cut: a server printing without newlines must not grow
// cerberus's memory without end
const MAX_LINE: usize = 64 * 1024;
const CUT_MARK: &str = " [line cut]";

// how long an exited server's pipes get to drain into the output tail;
// a grandchild holding them open must not delay the restart for long
const PIPE_DRAIN: Duration = Duration::from_secs(2);

// every running server, so a forced exit can take them down: kill_on_drop
// doesn't run when the process exits
static RUNNING: LazyLock<Mutex<HashSet<u32>>> = LazyLock::new(Default::default);

/// SIGKILLs every server this process started that is still running,
/// along with whatever they started.
pub fn kill_all() {
    let pids = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(unix)]
    for &pid in pids.iter() {
        signal_group(pid, nix::sys::signal::Signal::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = pids;
}

// Each server runs in a process group of its own, led by the process
// cerberus started, so a signal reaches whatever it started too: the real
// server behind a wrapper script that doesn't `exec` would otherwise
// outlive a stop and hold on to its port. It also keeps a Ctrl-C in the
// terminal from reaching the servers, so cerberus can stop them properly.
#[cfg(unix)]
fn signal_group(pid: u32, signal: nix::sys::signal::Signal) {
    use nix::{sys::signal::killpg, unistd::Pid};
    // 0 would be cerberus's own group
    if let Ok(pid) = i32::try_from(pid)
        && pid > 0
    {
        let _ = killpg(Pid::from_raw(pid), signal);
    }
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
    async fn dump(
        &self,
        pid: u32,
        tmpdir: Option<&str>,
        path: &Path,
        kind: DumpType,
    ) -> io::Result<()> {
        let dir = dotnet::socket_dir(tmpdir);
        let found = {
            let dir = dir.clone();
            tokio::task::spawn_blocking(move || dotnet::find_socket(&dir, pid))
                .await
                .map_err(io::Error::other)??
        };
        let Some(socket) = found else {
            return Err(io::Error::other(format!(
                "no .NET diagnostics socket for the server in {}; \
                 is DOTNET_EnableDiagnostics set to 0?",
                dir.display()
            )));
        };
        let res = dotnet::collect_dump(&socket, path, kind).await;
        // the server is killed next and a killed runtime leaves its socket behind
        let _ = tokio::fs::remove_file(&socket).await;
        res
    }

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
        #[cfg(unix)]
        command.process_group(0);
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
            // anything it started and left behind would hold the port the next run needs
            #[cfg(unix)]
            signal_group(pid, nix::sys::signal::Signal::SIGKILL);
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
    let status = tokio::select! {
        biased;
        _ = kill.cancelled() => {
            tracing::warn!(instance = %id, "force kill requested");
            force_kill(child, pid).await
        }
        _ = stop.cancelled() => terminate(id, child, pid, STOP_GRACE).await,
        status = child.wait() => {
            match &status {
                Ok(s) => tracing::info!(instance = %id, status = %s, "instance exited on its own"),
                Err(e) => tracing::error!(instance = %id, error = %e, "waiting on instance failed"),
            }
            status
        }
    };
    status
}

async fn force_kill(child: &mut Child, pid: u32) -> io::Result<ExitStatus> {
    #[cfg(unix)]
    signal_group(pid, nix::sys::signal::Signal::SIGKILL);
    #[cfg(not(unix))]
    let _ = pid;
    // the group signal covers it; this also works when the pid is unknown
    let _ = child.start_kill();
    child.wait().await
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
    signal_group(pid, nix::sys::signal::Signal::SIGTERM);
    #[cfg(not(unix))]
    let _ = child.start_kill();

    match tokio::time::timeout(grace, child.wait()).await {
        Ok(status) => status,
        Err(_) => {
            tracing::warn!(instance = %id, ?grace, "grace period expired, killing");
            force_kill(child, pid).await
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
        let cut = match read_line_capped(&mut reader, &mut buf).await {
            Ok(None) | Err(_) => break,
            Ok(Some(cut)) => cut,
        };
        // a server can print anything; one bad byte must not stop the pump
        let mut line = String::from_utf8_lossy(trim_newline(&buf)).into_owned();
        if cut {
            line.push_str(CUT_MARK);
        }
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

// Reads up to the next newline, keeping at most MAX_LINE bytes of it.
// None at the end of the stream, otherwise whether the line was cut.
async fn read_line_capped<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> io::Result<Option<bool>> {
    let mut read_any = false;
    let mut cut = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(read_any.then_some(cut));
        }
        read_any = true;
        let (chunk, done) = match available.iter().position(|&b| b == b'\n') {
            Some(i) => (&available[..=i], true),
            None => (available, false),
        };
        let room = MAX_LINE.saturating_sub(buf.len());
        cut |= chunk.len() > room;
        buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
        let used = chunk.len();
        reader.consume(used);
        if done {
            return Ok(Some(cut));
        }
    }
}

fn trim_newline(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

// A build's own Robust.Server can come out of the zip without the bit. A
// program that already has one, like a system-wide `dotnet`, is left alone:
// cerberus may not own it, and chmod would fail where running it works.
#[cfg(unix)]
async fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = tokio::fs::metadata(path).await?.permissions();
    if perms.mode() & 0o111 != 0 {
        return Ok(());
    }
    perms.set_mode(perms.mode() | 0o111);
    if let Err(e) = tokio::fs::set_permissions(path, perms).await {
        // starting it will fail with the reason, if it's really not runnable
        tracing::warn!(program = %path.display(), error = %e, "cannot make it executable");
    }
    Ok(())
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
    async fn an_endless_line_is_cut() {
        // what `logs -f` and the logs get; the crash tail cuts shorter on its own
        let bus: LogBus = Arc::new(RwLock::new(HashMap::new()));
        let tx = new_log_broadcaster();
        let mut rx = tx.subscribe();
        bus.write().unwrap().insert("t".into(), tx);
        let mut output = vec![b'x'; MAX_LINE * 3];
        output.extend_from_slice(b"\nnext\n");
        output.extend_from_slice(&[b'y'; 10]);
        pump(
            "t".into(),
            output.as_slice(),
            false,
            Arc::new(RwLock::new(HashSet::new())),
            bus,
            OutputTail::new(0),
        )
        .await;
        let mut lines = Vec::new();
        while let Ok(line) = rx.try_recv() {
            lines.push(line);
        }
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].len(), MAX_LINE + CUT_MARK.len());
        assert!(lines[0].ends_with(CUT_MARK));
        assert_eq!(lines[1], "next");
        assert_eq!(lines[2], "y".repeat(10));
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

    fn spec(dir: &Path, program: &str, args: &[&str]) -> super::super::InstanceSpec {
        super::super::InstanceSpec {
            id: "t".into(),
            version: "v".into(),
            cwd: dir.to_path_buf(),
            program: program.into(),
            args: args.iter().map(ToString::to_string).collect(),
            env: HashMap::new(),
            cpus: None,
            output_lines: 0,
        }
    }

    fn provider() -> ProcessInstanceProvider {
        ProcessInstanceProvider::new(
            Arc::new(RwLock::new(HashSet::new())),
            Arc::new(RwLock::new(HashMap::new())),
        )
    }

    // a wrapper script that doesn't exec: the "server" is its child
    async fn spawn_wrapper(dir: &Path, then: &str) -> (InstanceHandle, i32) {
        std::fs::write(
            dir.join("run.sh"),
            format!("#!/bin/sh\nsleep 1000 &\necho $! > child.pid\n{then}\n"),
        )
        .unwrap();
        let handle = provider().spawn(spec(dir, "run.sh", &[])).await.unwrap();
        let pid_file = dir.join("child.pid");
        for _ in 0..100 {
            if let Ok(pid) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = pid.trim().parse()
            {
                return (handle, pid);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the wrapper never started its child");
    }

    // gone, not just a zombie waiting for init to reap it
    async fn gone(pid: i32) -> bool {
        for _ in 0..100 {
            let state = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let zombie_or_gone = state
                .rsplit_once(')')
                .is_none_or(|(_, rest)| rest.trim_start().starts_with('Z'));
            if zombie_or_gone {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn stop_reaches_what_a_wrapper_started() {
        let dir = tempfile::tempdir().unwrap();
        let (handle, child) = spawn_wrapper(dir.path(), "wait").await;
        handle.stop.cancel();
        handle.wait.await.unwrap().unwrap();
        assert!(gone(child).await, "pid {child} outlived the stop");
    }

    #[tokio::test]
    async fn kill_reaches_what_a_wrapper_started() {
        let dir = tempfile::tempdir().unwrap();
        let (handle, child) = spawn_wrapper(dir.path(), "wait").await;
        handle.kill.cancel();
        handle.wait.await.unwrap().unwrap();
        assert!(gone(child).await, "pid {child} outlived the kill");
    }

    #[tokio::test]
    async fn what_a_server_leaves_behind_goes_when_it_exits() {
        let dir = tempfile::tempdir().unwrap();
        let (handle, child) = spawn_wrapper(dir.path(), "exit 3").await;
        let status = handle.wait.await.unwrap().unwrap();
        assert_eq!(status.code(), Some(3));
        assert!(gone(child).await, "pid {child} outlived the server");
    }

    #[tokio::test]
    async fn runs_a_program_it_cannot_chmod() {
        // root's /bin/sh, already executable: chmod on it would fail
        let dir = tempfile::tempdir().unwrap();
        let handle = provider()
            .spawn(spec(dir.path(), "/bin/sh", &["-c", "exit 7"]))
            .await
            .unwrap();
        assert_eq!(handle.wait.await.unwrap().unwrap().code(), Some(7));
    }

    #[tokio::test]
    async fn makes_a_build_without_the_bit_executable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("Robust.Server");
        std::fs::write(&program, "#!/bin/sh\nexit 5\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();
        let handle = provider()
            .spawn(spec(dir.path(), "Robust.Server", &[]))
            .await
            .unwrap();
        assert_eq!(handle.wait.await.unwrap().unwrap().code(), Some(5));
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
