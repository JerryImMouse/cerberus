//! Just enough of the .NET diagnostics IPC protocol to ask a runtime for a
//! dump of itself: <https://github.com/dotnet/diagnostics/blob/main/documentation/design-docs/ipc-protocol.md>.
//! The runtime answers on its own thread, so this works on a server whose
//! game loop is stuck.

use std::{
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::DumpType;

const MAGIC: &[u8; 14] = b"DOTNET_IPC_V1\0";
const HEADER_LEN: usize = 20;

const DUMP_COMMANDS: u8 = 0x01;
const CREATE_CORE_DUMP: u8 = 0x01;
const SERVER_COMMANDS: u8 = 0xFF;
const SERVER_OK: u8 = 0x00;
const SERVER_ERROR: u8 = 0xFF;

fn dump_type_code(t: DumpType) -> u32 {
    match t {
        DumpType::Mini => 1,
        DumpType::Heap => 2,
        DumpType::Triage => 3,
        DumpType::Full => 4,
    }
}

/// Where the runtimes started from `env` put their diagnostic sockets.
pub fn socket_dir(env_tmpdir: Option<&str>) -> PathBuf {
    let dir = env_tmpdir
        .map(str::to_string)
        .or_else(|| std::env::var("TMPDIR").ok())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/tmp".to_string());
    PathBuf::from(dir)
}

/// The diagnostic socket of a .NET process in the process group led by
/// `leader`: the server itself, or the server behind a wrapper script.
pub fn find_socket(dir: &Path, leader: u32) -> io::Result<Option<PathBuf>> {
    // (exact, pid is the leader, modified, path): the best one sorts last
    let mut best: Option<(bool, bool, SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some((pid, key)) = name.to_str().and_then(parse_socket_name) else {
            continue;
        };
        let Some(stat) = Stat::read(pid) else {
            continue;
        };
        if pid != leader && stat.group != leader {
            continue;
        }
        // a killed runtime leaves its socket behind, and in a container the
        // next server often gets the same pid; the key is the start time of
        // the process that made the socket
        let exact = key == stat.start_time;
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let candidate = (exact, pid == leader, modified, entry.path());
        if best.as_ref().is_none_or(|b| candidate > *b) {
            best = Some(candidate);
        }
    }
    Ok(best.map(|(.., path)| path))
}

// dotnet-diagnostic-{pid}-{disambiguation key}-socket
fn parse_socket_name(name: &str) -> Option<(u32, u64)> {
    let rest = name.strip_prefix("dotnet-diagnostic-")?;
    let rest = rest.strip_suffix("-socket")?;
    let (pid, key) = rest.split_once('-')?;
    Some((pid.parse().ok()?, key.parse().ok()?))
}

struct Stat {
    group: u32,
    start_time: u64,
}

impl Stat {
    // /proc/<pid>/stat; the command name in parentheses may hold anything
    fn read(pid: u32) -> Option<Self> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let fields: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
        // fields 5 and 22, counted from the pid as 1
        Some(Self {
            group: fields.get(2)?.parse().ok()?,
            start_time: fields.get(19)?.parse().ok()?,
        })
    }
}

/// Asks the runtime behind `socket` to write a dump to `path` and waits until
/// it has. `path` should be absolute: the runtime resolves it from its own
/// working directory.
pub async fn collect_dump(socket: &Path, path: &Path, kind: DumpType) -> io::Result<()> {
    let mut stream = tokio::net::UnixStream::connect(socket).await?;
    stream.write_all(&dump_request(path, kind)?).await?;

    let mut header = [0u8; HEADER_LEN];
    stream.read_exact(&mut header).await?;
    if &header[..14] != MAGIC {
        return Err(io::Error::other("not a .NET diagnostics reply"));
    }
    let size = u16::from_le_bytes([header[14], header[15]]) as usize;
    let mut payload = vec![0u8; size.saturating_sub(HEADER_LEN)];
    stream.read_exact(&mut payload).await?;
    let hresult = payload
        .get(..4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    match (header[16], header[17], hresult) {
        (SERVER_COMMANDS, SERVER_OK, Some(0) | None) => Ok(()),
        (SERVER_COMMANDS, SERVER_OK | SERVER_ERROR, Some(hr)) => Err(io::Error::other(format!(
            "the runtime could not write the dump (hresult {hr:#010x})"
        ))),
        (set, id, _) => Err(io::Error::other(format!(
            "unexpected reply {set:#04x}/{id:#04x} from the runtime"
        ))),
    }
}

fn dump_request(path: &Path, kind: DumpType) -> io::Result<Vec<u8>> {
    let path = path
        .to_str()
        .ok_or_else(|| io::Error::other("dump path is not valid UTF-8"))?;
    let mut payload = Vec::new();
    // a string is its length in UTF-16 units, terminator included, then the units
    let units: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    payload.extend_from_slice(&(units.len() as u32).to_le_bytes());
    for u in units {
        payload.extend_from_slice(&u.to_le_bytes());
    }
    payload.extend_from_slice(&dump_type_code(kind).to_le_bytes());
    // no verbose createdump logging
    payload.extend_from_slice(&0u32.to_le_bytes());

    let size = u16::try_from(HEADER_LEN + payload.len())
        .map_err(|_| io::Error::other("dump path is too long"))?;
    let mut msg = Vec::with_capacity(size as usize);
    msg.extend_from_slice(MAGIC);
    msg.extend_from_slice(&size.to_le_bytes());
    msg.push(DUMP_COMMANDS);
    msg.push(CREATE_CORE_DUMP);
    msg.extend_from_slice(&0u16.to_le_bytes());
    msg.extend_from_slice(&payload);
    Ok(msg)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn parses_socket_names() {
        assert_eq!(
            parse_socket_name("dotnet-diagnostic-4242-12345678-socket"),
            Some((4242, 12345678))
        );
        assert_eq!(parse_socket_name("dotnet-diagnostic-4242-socket"), None);
        assert_eq!(parse_socket_name("dotnet-diagnostic-x-1-socket"), None);
        assert_eq!(parse_socket_name("clr-debug-pipe-4242-in"), None);
    }

    #[test]
    fn reads_our_own_process_group() {
        let stat = Stat::read(std::process::id()).unwrap();
        assert_eq!(stat.group, nix::unistd::getpgrp().as_raw() as u32);
        assert!(stat.start_time > 0);
    }

    #[test]
    fn prefers_the_socket_of_the_live_process() {
        let dir = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let start = Stat::read(me).unwrap().start_time;
        let group = nix::unistd::getpgrp().as_raw() as u32;
        let live = dir
            .path()
            .join(format!("dotnet-diagnostic-{me}-{start}-socket"));
        std::fs::write(&live, "").unwrap();
        // left behind by an earlier process with the same pid, and touched later
        let stale = dir
            .path()
            .join(format!("dotnet-diagnostic-{me}-{}-socket", start + 1));
        std::fs::write(&stale, "").unwrap();
        assert_eq!(find_socket(dir.path(), group).unwrap(), Some(live));
        assert_eq!(find_socket(dir.path(), u32::MAX).unwrap(), None);
    }

    #[test]
    fn encodes_a_dump_request() {
        let msg = dump_request(Path::new("/d"), DumpType::Heap).unwrap();
        // header, then "/d\0" as 3 UTF-16 units, then type and diagnostics
        assert_eq!(msg.len(), HEADER_LEN + 4 + 6 + 4 + 4);
        assert_eq!(&msg[..14], MAGIC);
        assert_eq!(u16::from_le_bytes([msg[14], msg[15]]) as usize, msg.len());
        assert_eq!(msg[16..20], [DUMP_COMMANDS, CREATE_CORE_DUMP, 0, 0]);
        assert_eq!(msg[20..24], 3u32.to_le_bytes());
        assert_eq!(msg[24..30], [b'/', 0, b'd', 0, 0, 0]);
        assert_eq!(msg[30..34], 2u32.to_le_bytes());
    }
}
