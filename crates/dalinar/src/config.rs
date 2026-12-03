//! Service configuration.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use dalinar_release::UpdateConfig;
use dalinar_release::config::SYSTEM_CONFIG_PATH;

use crate::catalog::{ManifestFile, bundled_manifests};

/// This Dalinar's version: the package's `pkgver-pkgrel` when built by the
/// PKGBUILD (`DALINAR_PKGVER`), else the crate version. Self-Update offers
/// releases newer than this (pacman's version order).
pub const VERSION: &str = match option_env!("DALINAR_PKGVER") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// Self-Update's configuration (23): `/etc/dalinar/self-update.toml`.
#[derive(Debug, Clone)]
pub enum SelfUpdateSetting {
    /// No config file: Self-Update is off.
    NotConfigured,
    /// The file exists but can't be used; the reason is shown to the user.
    Invalid(String),
    Configured(Box<UpdateConfig>),
}

impl SelfUpdateSetting {
    /// Read the config file at `path` (missing = not configured).
    pub fn read(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match UpdateConfig::parse(&text) {
                Ok(c) => Self::Configured(Box::new(c)),
                Err(e) => Self::Invalid(format!("{}: {e}", path.display())),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::NotConfigured,
            Err(e) => Self::Invalid(format!("{}: {e}", path.display())),
        }
    }
}

/// Default port for the web UI, control API and Gateway (one port).
pub const DEFAULT_PORT: u16 = 8400;

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    /// Address to listen on. Loopback only by default; network access is a
    /// separate, opt-in feature (Access Control).
    pub listen: SocketAddr,
    /// Where network access (19) listens, on `listen`'s port, while it's
    /// switched on: every interface by default. Tests use 127.0.0.1, so no
    /// LAN interface is opened.
    pub network_ip: IpAddr,
    /// Loopback addresses that count as *another machine*, not the Host.
    /// This can only take trust away: tests connect from 127.0.0.2 to play
    /// a remote browser or front-end. Empty in production.
    pub untrusted_loopback: Vec<IpAddr>,
    /// Root for everything the service persists (Settings, Launch Profiles,
    /// download queue, ...). Each module uses its own subdirectory or file
    /// below it and creates it on first use. Tests get a fresh temp dir.
    pub data_dir: PathBuf,
    /// How often the service re-reads the Device Probe and pushes changes to
    /// streaming clients.
    pub device_poll_interval: Duration,
    /// How often the monitoring task scrapes each Instance's Engine metrics
    /// endpoint and Device-process memory, and pushes the result to the
    /// `instance_metrics` topic (18).
    pub metrics_poll_interval: Duration,
    /// The Engine Manifests the Catalog loads at startup: the bundled ones.
    /// Tests add or replace manifests here (e.g. the fake Engine, or a
    /// deliberately broken one).
    pub engine_manifests: Vec<ManifestFile>,
    /// How many downloads transfer at once; the rest wait in the queue.
    /// Settings → Downloads (34) can change this live, unless
    /// `max_downloads_override` is set, in which case this is that value.
    pub max_concurrent_downloads: usize,
    /// Set when `--max-downloads` or `DALINAR_MAX_DOWNLOADS` set
    /// `max_concurrent_downloads` (34): it then wins over Settings →
    /// Downloads, which shows this and disables its own control.
    pub max_downloads_override: Option<MaxDownloadsOverride>,
    /// How long a download waits before each retry after a network drop.
    /// When they run out, the download fails but keeps its partial files,
    /// so resuming it continues where it stopped.
    pub download_retry_delays: Vec<Duration>,
    /// How long a crashed autostart Instance waits before each automatic
    /// restart (growing). Its length is how many restarts it gets before
    /// it's marked failed.
    pub instance_restart_delays: Vec<Duration>,
    /// An autostart Instance that stayed ready this long gets its full
    /// number of restarts back on its next crash.
    pub instance_stable_after: Duration,
    /// This Dalinar's version (default [`VERSION`]). Tests set it to play
    /// an older or newer release.
    pub version: String,
    /// The pacman package cache Self-Update reads the superseded package from
    /// (the previous version's file, normally kept in `/var/cache/pacman/pkg/`).
    pub pacman_cache_dir: PathBuf,
    /// Where releases come from and the key they must be signed with (23).
    pub self_update: SelfUpdateSetting,
    /// How often Self-Update looks for a newer release (also once at start).
    pub self_update_check_interval: Duration,
    /// How often the upstream-version check runs (engine-catalog-freshness 01).
    pub upstream_check_interval: Duration,
    /// The privileged helper the first-run wizard runs under `pkexec` to
    /// fix the Host (22, ADR-0009). The package installs it here.
    pub setup_helper: PathBuf,
}

/// Default for [`ServiceConfig::setup_helper`]: where the package puts it.
pub const DEFAULT_SETUP_HELPER: &str = "/usr/lib/dalinar/dalinar-host-setup";

/// Default for [`ServiceConfig::max_concurrent_downloads`].
pub const DEFAULT_MAX_DOWNLOADS: usize = 2;

/// Which outside-the-UI source set [`ServiceConfig::max_concurrent_downloads`]
/// (34): it then wins over Settings → Downloads, which shows the value
/// read-only and says which one set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaxDownloadsOverride {
    Env,
    Cli,
}

impl MaxDownloadsOverride {
    /// The word Settings → Downloads shows (`GET /api/downloads/settings`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::Cli => "cli",
        }
    }
}

impl ServiceConfig {
    /// Loopback on the given port (0 = ephemeral, used by tests), with the
    /// default data dir.
    pub fn loopback(port: u16) -> Self {
        Self {
            listen: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            network_ip: Ipv4Addr::UNSPECIFIED.into(),
            untrusted_loopback: Vec::new(),
            data_dir: default_data_dir(|k| std::env::var(k).ok()),
            device_poll_interval: Duration::from_secs(1),
            metrics_poll_interval: Duration::from_secs(2),
            engine_manifests: bundled_manifests(),
            max_concurrent_downloads: DEFAULT_MAX_DOWNLOADS,
            max_downloads_override: None,
            download_retry_delays: [1, 2, 5, 10, 30, 60, 120, 300]
                .map(Duration::from_secs)
                .to_vec(),
            instance_restart_delays: [5, 15, 45].map(Duration::from_secs).to_vec(),
            instance_stable_after: Duration::from_secs(10 * 60),
            version: VERSION.to_owned(),
            pacman_cache_dir: PathBuf::from("/var/cache/pacman/pkg"),
            self_update: SelfUpdateSetting::NotConfigured,
            self_update_check_interval: Duration::from_secs(6 * 60 * 60),
            upstream_check_interval: Duration::from_secs(6 * 60 * 60),
            setup_helper: PathBuf::from(DEFAULT_SETUP_HELPER),
        }
    }
}

/// `$XDG_DATA_HOME/dalinar`, else `~/.local/share/dalinar`.
fn default_data_dir(env: impl Fn(&str) -> Option<String>) -> PathBuf {
    if let Some(x) = env("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(x).join("dalinar");
    }
    let home = env("HOME").unwrap_or_else(|| ".".into());
    PathBuf::from(home).join(".local/share/dalinar")
}

pub const USAGE: &str = "\
Usage: dalinar [--port PORT] [--data-dir DIR] [--max-downloads N]
               [--setup-helper PATH]

Runs the Dalinar service (web UI, control API and Gateway) on 127.0.0.1.

Options:
  --port PORT      Port to listen on (default 8400; env DALINAR_PORT)
  --data-dir DIR   Where Dalinar keeps its state (default
                   $XDG_DATA_HOME/dalinar or ~/.local/share/dalinar;
                   env DALINAR_DATA_DIR)
  --max-downloads N
                   Downloads that run at once; the rest are queued
                   (default 2; env DALINAR_MAX_DOWNLOADS)
  --setup-helper PATH
                   The privileged helper the first-run wizard runs with
                   pkexec to fix the Host (default
                   /usr/lib/dalinar/dalinar-host-setup; env
                   DALINAR_SETUP_HELPER)
  -h, --help       Show this help

Self-update reads its release location and signing key from
/etc/dalinar/self-update.toml (root-owned; no override).
";

/// What the command line asked for.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // built once, at startup
pub enum Cli {
    Run(ServiceConfig),
    Help,
}

impl ServiceConfig {
    /// Build the config from command-line arguments (without the program
    /// name) and environment lookups (`DALINAR_PORT`, `DALINAR_DATA_DIR`,
    /// `XDG_DATA_HOME`, `HOME`). Flags win over the environment.
    pub fn from_cli(
        args: impl IntoIterator<Item = String>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Cli, String> {
        let mut config = Self::loopback(DEFAULT_PORT);
        config.data_dir = match env("DALINAR_DATA_DIR").filter(|v| !v.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => default_data_dir(&env),
        };
        let mut port = match env("DALINAR_PORT") {
            Some(v) => parse_port(&v).map_err(|e| format!("DALINAR_PORT: {e}"))?,
            None => DEFAULT_PORT,
        };

        if let Some(v) = env("DALINAR_MAX_DOWNLOADS") {
            config.max_concurrent_downloads =
                parse_count(&v).map_err(|e| format!("DALINAR_MAX_DOWNLOADS: {e}"))?;
            config.max_downloads_override = Some(MaxDownloadsOverride::Env);
        }

        // ADR-0010: the release location and signing key are read from
        // exactly one root-owned place. No environment override — any process
        // setting the service's environment could otherwise point it at
        // another key and location.
        config.self_update = SelfUpdateSetting::read(Path::new(SYSTEM_CONFIG_PATH));

        if let Some(v) = env("DALINAR_SETUP_HELPER").filter(|v| !v.is_empty()) {
            config.setup_helper = PathBuf::from(v);
        }

        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (flag, inline) = match arg.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
                _ => (arg.clone(), None),
            };
            let mut value = |name: &str| {
                inline
                    .clone()
                    .or_else(|| args.next())
                    .ok_or(format!("{name} needs a value"))
            };
            match flag.as_str() {
                "-h" | "--help" => return Ok(Cli::Help),
                "--port" => {
                    port = parse_port(&value("--port")?).map_err(|e| format!("--port: {e}"))?
                }
                "--data-dir" => config.data_dir = PathBuf::from(value("--data-dir")?),
                "--setup-helper" => config.setup_helper = PathBuf::from(value("--setup-helper")?),
                "--max-downloads" => {
                    config.max_concurrent_downloads = parse_count(&value("--max-downloads")?)
                        .map_err(|e| format!("--max-downloads: {e}"))?;
                    config.max_downloads_override = Some(MaxDownloadsOverride::Cli);
                }
                other => return Err(format!("unknown argument `{other}`")),
            }
        }
        config.listen.set_port(port);
        Ok(Cli::Run(config))
    }
}

fn parse_port(v: &str) -> Result<u16, String> {
    v.parse::<u16>()
        .map_err(|_| format!("`{v}` is not a port number (0-65535)"))
}

fn parse_count(v: &str) -> Result<usize, String> {
    match v.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err(format!("`{v}` is not a whole number of at least 1")),
    }
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self::loopback(DEFAULT_PORT)
    }
}
