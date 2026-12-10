use std::collections::HashMap;

use serde::Deserialize;
use url::{Host, Url};

mod error;
mod utils;
pub use error::{CResult, ConfigError};
pub use utils::{DEFAULT_PATH, from_file};

pub type SharedWatchdogConfig = std::sync::Arc<WatchdogConfig>;

#[derive(Debug, Deserialize)]
pub struct WatchdogConfig {
    pub database: DatabaseConfig,
    pub logging: LoggingConfig,
    #[serde(default)]
    pub admin: AdminConfig,
    pub servers: HashMap<String, ServerConfig>,
    #[serde(default)]
    pub notifications: HashMap<String, NotifierConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NotifierConfig {
    #[serde(flatten)]
    pub target: NotifyTarget,
    #[serde(default, deserialize_with = "deserialize_proxy")]
    pub proxy: Option<Url>,
    #[serde(default)]
    pub events: Option<Vec<EventKind>>,
    #[serde(default)]
    pub servers: Option<Vec<String>>,
}

impl NotifierConfig {
    pub fn wants(&self, kind: EventKind, server: &str) -> bool {
        self.events.as_ref().is_none_or(|e| e.contains(&kind))
            && self
                .servers
                .as_ref()
                .is_none_or(|s| s.iter().any(|k| k == server))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NotifyTarget {
    Discord {
        webhook: Url,
    },
    Telegram {
        bot_token: String,
        chat_id: ChatId,
        #[serde(default = "default_telegram_api")]
        api_url: Url,
    },
}

// a numeric id or an @channel name
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ChatId {
    Id(i64),
    Name(String),
}

impl std::fmt::Display for ChatId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Id(id) => write!(f, "{id}"),
            Self::Name(name) => f.write_str(name),
        }
    }
}

fn default_telegram_api() -> Url {
    Url::parse("https://api.telegram.org").expect("valid url")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Crashed,
    HeartbeatLost,
    StartFailed,
    Recovered,
    RolledBack,
    UpdateInstalled,
    UpdateFailed,
}

const PROXY_SCHEMES: &[&str] = &["http", "https", "socks5", "socks5h"];

fn deserialize_proxy<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Url>, D::Error> {
    let url = Url::deserialize(d)?;
    if !PROXY_SCHEMES.contains(&url.scheme()) {
        return Err(serde::de::Error::custom(format!(
            "proxy must be one of {}, got {}://",
            PROXY_SCHEMES
                .iter()
                .map(|s| format!("{s}://"))
                .collect::<Vec<_>>()
                .join(", "),
            url.scheme()
        )));
    }
    Ok(Some(url))
}

#[derive(Debug, Deserialize)]
pub struct AdminConfig {
    #[serde(default = "default_admin_bind")]
    pub bind: String,
    #[serde(default)]
    pub token: Option<String>,
}

impl Default for AdminConfig {
    fn default() -> Self {
        Self {
            bind: default_admin_bind(),
            token: None,
        }
    }
}

fn default_admin_bind() -> String {
    "0.0.0.0:5000".to_string()
}

fn default_heartbeat_timeout() -> u64 {
    60
}
fn default_restart_min_secs() -> u64 {
    1
}
fn default_restart_max_secs() -> u64 {
    60
}
fn default_healthy_after_secs() -> u64 {
    30
}
fn default_autostart() -> bool {
    true
}
fn default_crash_output_lines() -> usize {
    50
}

#[derive(Debug, Deserialize)]
pub struct DatabaseConfig {
    pub file: String,
}

#[derive(Debug, Deserialize)]
pub struct LoggingConfig {
    pub level: String,
    #[serde(default)]
    pub overrides: HashMap<String, String>,

    pub console: Option<ConsoleLoggingConfig>,
    pub loki: Option<LokiLoggingConfig>,
}

#[derive(Debug, Deserialize)]
pub struct ConsoleLoggingConfig {
    pub enabled: bool,
    pub ansi: bool,
    pub compact: bool,
}

#[derive(Debug, Deserialize)]
pub struct LokiLoggingConfig {
    pub enabled: bool,
    pub endpoint: Url,

    pub labels: HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    pub name: String,
    pub api: ApiConfig,
    pub update: UpdateConfig,

    #[serde(default)]
    pub run_command: Option<String>,

    #[serde(default)]
    pub arguments: Vec<String>,

    #[serde(default)]
    pub environment: HashMap<String, String>,

    #[serde(default, deserialize_with = "deserialize_cpus")]
    pub cpus: Option<Vec<usize>>,

    #[serde(default = "default_heartbeat_timeout")]
    pub heartbeat_timeout: u64,

    #[serde(default = "default_restart_min_secs")]
    pub restart_min_secs: u64,
    #[serde(default = "default_restart_max_secs")]
    pub restart_max_secs: u64,

    #[serde(default = "default_healthy_after_secs")]
    pub healthy_after_secs: u64,

    #[serde(default)]
    pub silent: bool,

    #[serde(default = "default_autostart")]
    pub autostart: bool,

    #[serde(default = "default_crash_output_lines")]
    pub crash_output_lines: usize,

    /// A cron expression, in the daemon's local time: when to restart at the end of the round.
    #[serde(default)]
    pub restart_schedule: Option<String>,

    #[serde(default)]
    pub dumps: Option<DumpsConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DumpsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(rename = "type", default)]
    pub dump_type: DumpType,
    #[serde(default = "default_dumps_kept")]
    pub keep: usize,
}

impl DumpsConfig {
    pub fn active(cfg: Option<&Self>) -> Option<&Self> {
        cfg.filter(|c| c.enabled && c.keep > 0)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DumpType {
    Mini,
    #[default]
    Heap,
    Triage,
    Full,
}

impl DumpType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Mini => "mini",
            Self::Heap => "heap",
            Self::Triage => "triage",
            Self::Full => "full",
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_dumps_kept() -> usize {
    3
}

impl WatchdogConfig {
    /// Settings that can't work together, as one message per problem.
    pub fn validate(&self) -> Result<(), String> {
        let mut keys: Vec<&String> = self.servers.keys().collect();
        keys.sort();
        let problems: Vec<String> = keys
            .into_iter()
            .filter_map(|key| self.servers[key].validate(key).err())
            .collect();
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("; "))
        }
    }

    /// Settings that work but are risky, one message each, for the log.
    pub fn warnings(&self) -> Vec<String> {
        let mut keys: Vec<&String> = self.servers.keys().collect();
        keys.sort();
        keys.into_iter()
            .flat_map(|key| self.servers[key].warnings(key))
            .collect()
    }
}

impl ServerConfig {
    pub fn validate(&self, key: &str) -> Result<(), String> {
        if self.restart_schedule.is_none() {
            return Ok(());
        }
        #[cfg(feature = "daemon")]
        if let Some(expr) = &self.restart_schedule
            && let Err(e) = expr.parse::<croner::Cron>()
        {
            return Err(format!(
                "[servers.{key}] restart_schedule {expr:?} is not a cron expression: {e}"
            ));
        }
        if self.api.port.is_none() {
            return Err(format!(
                "[servers.{key}] restart_schedule needs api.port: without it cerberus can't \
                 see when the round ends"
            ));
        }
        Ok(())
    }

    pub fn warnings(&self, key: &str) -> Vec<String> {
        let mut out = Vec::new();
        let token = &self.api.token;
        if token.len() < MIN_API_TOKEN_LEN || PLACEHOLDER_API_TOKENS.contains(&token.as_str()) {
            out.push(format!(
                "[servers.{key}] api.token is short or the example value from the docs. Anyone \
                 who can reach cerberus and knows it can send heartbeats for this server, \
                 which hides a hang. Generate one with `openssl rand -hex 32`"
            ));
        }
        let UpdateType::Manifest(manifest) = &self.update.update_type;
        let url = &manifest.manifest_url;
        if url.scheme() == "http" && !is_loopback(url) {
            let creds = if manifest.authentication.is_some() {
                ", and update.authentication crosses the network unencrypted"
            } else {
                ""
            };
            out.push(format!(
                "[servers.{key}] update.manifest_url is plain http: anyone between cerberus \
                 and {} can swap the build for their own code, since its sha256 comes from \
                 the same manifest{creds}. Use https",
                url.host_str().unwrap_or("the CDN")
            ));
        }
        out
    }
}

const MIN_API_TOKEN_LEN: usize = 16;
// the ones the sample config and the docs show
const PLACEHOLDER_API_TOKENS: &[&str] = &["another-random-string", "<another random string>"];

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

// CPU_SETSIZE in glibc and musl
const MAX_CPUS: usize = 1024;

fn deserialize_cpus<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Vec<usize>>, D::Error> {
    let raw = String::deserialize(d)?;
    parse_cpu_list(&raw)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

fn parse_cpu_list(raw: &str) -> Result<Vec<usize>, String> {
    let mut cpus = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        let (lo, hi) = part.split_once('-').unwrap_or((part, part));
        let parse = |s: &str| {
            s.trim()
                .parse::<usize>()
                .map_err(|_| format!("bad cpu list {raw:?}: {part:?} is not a cpu or a range"))
        };
        let (lo, hi) = (parse(lo)?, parse(hi)?);
        if lo > hi {
            return Err(format!("bad cpu list {raw:?}: range {part:?} is reversed"));
        }
        if hi >= MAX_CPUS {
            return Err(format!("bad cpu list {raw:?}: cpu {hi} is out of range"));
        }
        cpus.extend(lo..=hi);
    }
    Ok(cpus)
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiConfig {
    pub token: String,
    #[serde(default)]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateConfig {
    #[serde(flatten)]
    pub update_type: UpdateType,
    #[serde(default)]
    pub pin: Option<String>,
    /// Roll a freshly installed build back after this many failures in a
    /// row, if it never stayed up for healthy_after_secs. Off when unset.
    #[serde(default)]
    pub auto_rollback_after: Option<u32>,
    #[serde(default)]
    pub check_every_mins: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UpdateType {
    Manifest(ManifestUpdateConfig),
}

#[derive(Debug, Clone, Deserialize)]
pub struct ManifestUpdateConfig {
    pub manifest_url: Url,
    #[serde(default)]
    pub authentication: Option<ManifestAuth>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ManifestAuth {
    pub username: String,
    pub password: String,
    /// Hosts besides the manifest's own that builds are downloaded from
    /// with these credentials.
    #[serde(default)]
    pub hosts: Vec<String>,
}

#[cfg(test)]
mod test {
    use super::*;
    const CONFIG_SAMPLE: &str = include_str!("../../cerberus.toml");

    #[test]
    fn config_deserializable() {
        toml::from_str::<WatchdogConfig>(CONFIG_SAMPLE).unwrap();
    }

    #[test]
    fn weak_api_tokens_warn() {
        let warns = |token: &str| {
            let server: ServerConfig = toml::from_str(&format!(
                "name = \"x\"\napi.token = \"{token}\"\nupdate.type = \"manifest\"\n\
                 update.manifest_url = \"https://example.com/m\""
            ))
            .unwrap();
            server.warnings("k").iter().any(|w| w.contains("api.token"))
        };
        assert!(warns("Honk"));
        assert!(warns("another-random-string"));
        assert!(!warns("3f9c1e7a2b4d6f8091a3c5e7f9b1d3e5"));
    }

    #[test]
    fn plain_http_manifest_warns_unless_local() {
        let warns = |url: &str| {
            let server: ServerConfig = toml::from_str(&format!(
                "name = \"x\"\napi.token = \"3f9c1e7a2b4d6f8091a3c5e7f9b1d3e5\"\nupdate.type = \"manifest\"\n\
                 update.manifest_url = \"{url}\""
            ))
            .unwrap();
            server.warnings("main")
        };
        assert!(warns("https://cdn.example.com/manifest").is_empty());
        for local in [
            "http://127.0.0.1:8080/m",
            "http://localhost/m",
            "http://[::1]/m",
        ] {
            assert!(warns(local).is_empty(), "{local}");
        }
        let w = warns("http://cdn.example.com/manifest");
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("main") && w[0].contains("https"), "{w:?}");
    }

    fn server(extra: &str) -> Result<ServerConfig, toml::de::Error> {
        toml::from_str(&format!(
            "name = \"x\"\napi.token = \"t\"\nupdate.type = \"manifest\"\n\
             update.manifest_url = \"https://cdn.example.com/m\"\n{extra}"
        ))
    }

    #[test]
    fn restart_schedule_needs_a_cron_expression_and_the_game_api_port() {
        assert!(server("").unwrap().validate("main").is_ok());
        let ok = server("restart_schedule = \"0 6 * * *\"\napi.port = 1212").unwrap();
        assert!(ok.validate("main").is_ok());

        let no_port = server("restart_schedule = \"0 6 * * *\"").unwrap();
        let err = no_port.validate("main").unwrap_err();
        assert!(
            err.contains("[servers.main]") && err.contains("api.port"),
            "{err}"
        );

        // only the daemon build has a cron parser; the CLI never runs the schedule
        #[cfg(feature = "daemon")]
        {
            let bad = server("restart_schedule = \"every morning\"\napi.port = 1212").unwrap();
            let err = bad.validate("main").unwrap_err();
            assert!(err.contains("cron"), "{err}");
        }
    }

    #[test]
    fn notifications_parse_with_filters_and_proxies() {
        let cfg: HashMap<String, NotifierConfig> = toml::from_str(
            r#"
            [ops]
            type = "discord"
            webhook = "https://discord.com/api/webhooks/1/abc"
            proxy = "socks5h://user:pass@127.0.0.1:1080"
            events = ["crashed", "rolled_back"]

            [tg]
            type = "telegram"
            bot_token = "123:abc"
            chat_id = -1001234
            servers = ["main"]
            "#,
        )
        .unwrap();
        let ops = &cfg["ops"];
        assert!(ops.wants(EventKind::Crashed, "anything"));
        assert!(!ops.wants(EventKind::Recovered, "anything"));
        let tg = &cfg["tg"];
        assert!(tg.wants(EventKind::Recovered, "main"));
        assert!(!tg.wants(EventKind::Recovered, "other"));
        let NotifyTarget::Telegram {
            chat_id, api_url, ..
        } = &tg.target
        else {
            panic!("telegram");
        };
        assert_eq!(chat_id.to_string(), "-1001234");
        assert_eq!(api_url.as_str(), "https://api.telegram.org/");
    }

    #[test]
    fn notification_proxy_must_be_http_or_socks() {
        let err = toml::from_str::<NotifierConfig>(
            "type = \"discord\"\nwebhook = \"https://x/y\"\nproxy = \"ftp://p:21\"",
        )
        .unwrap_err();
        assert!(err.to_string().contains("socks5h://"), "{err}");
    }

    #[test]
    fn logging_needs_only_a_level() {
        let cfg: WatchdogConfig = toml::from_str(
            "[database]\nfile = \"db.sqlite\"\n[logging]\nlevel = \"info\"\n[servers]\n",
        )
        .unwrap();
        assert!(cfg.logging.overrides.is_empty());
    }

    #[test]
    fn autostart_defaults_to_true() {
        assert!(server_with("").unwrap().autostart);
    }

    #[test]
    fn autostart_can_be_disabled() {
        assert!(!server_with("autostart = false").unwrap().autostart);
    }

    #[test]
    fn cpu_list_parses_ranges_and_singles() {
        assert_eq!(parse_cpu_list("0-2,16-18").unwrap(), [0, 1, 2, 16, 17, 18]);
        assert_eq!(parse_cpu_list("3").unwrap(), [3]);
        assert_eq!(parse_cpu_list(" 1 , 4-5 ").unwrap(), [1, 4, 5]);
    }

    #[test]
    fn cpu_list_rejects_garbage() {
        for raw in ["", "1,", "a", "1-", "-1", "3-1", "0-2,x", "1024", "1-2-3"] {
            assert!(parse_cpu_list(raw).is_err(), "{raw:?} should be rejected");
        }
    }

    #[test]
    fn cpus_is_optional() {
        assert_eq!(server_with("").unwrap().cpus, None);
        assert_eq!(
            server_with("cpus = \"0-1,8\"").unwrap().cpus,
            Some(vec![0, 1, 8])
        );
    }

    #[test]
    fn bad_cpus_fails_config_load() {
        let err = server_with("cpus = \"4-2\"").unwrap_err();
        assert!(err.to_string().contains("reversed"), "{err}");
    }

    fn server_with(extra: &str) -> Result<ServerConfig, toml::de::Error> {
        toml::from_str(&format!(
            "name = \"x\"\napi.token = \"t\"\nupdate.type = \"manifest\"\n\
             update.manifest_url = \"https://example.com/manifest\"\n{extra}"
        ))
    }
}
