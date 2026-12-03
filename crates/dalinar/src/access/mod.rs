//! Access Control (19).
//!
//! By default the service listens on loopback only. One switch, network
//! access, opens the web UI and the Gateway to the network over HTTPS (a
//! certificate Dalinar generates), and needs the Dalinar password set
//! first. Remote browsers log in with that password; remote front-ends use
//! named API keys on the Gateway. Requests from the Host itself never need
//! either. "From the Host" is decided by the socket's peer address
//! (loopback), never by a header: see [`guard`] and `server.rs`.
//!
//! Stored under `<data_dir>`:
//! - `secrets/dalinar-password`: the Argon2id PHC string ([`password`]).
//! - `secrets/api-keys.json`: name, shown prefix and SHA-256 per key ([`keys`]).
//! - `secrets/tls-cert.pem`, `secrets/tls-key.pem` ([`tls`]).
//! - `access/settings.json`: `{"network_access": bool}`, the switch.
//!
//! Sessions live in memory only: a restart logs remote browsers out.

pub mod guard;
pub mod keys;
pub mod password;
pub mod throttle;
pub mod tls;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::{Semaphore, watch};

use crate::config::ServiceConfig;
use crate::devices::DeviceProbe;
use crate::events::EventBus;
use crate::secrets::write_private;
use keys::{ApiKeyRecord, ApiKeyView, KeyFile};

pub use guard::Peer;

pub const TOPIC: &str = "access";
const SECRETS_DIR: &str = "secrets";
const PASSWORD_FILE: &str = "dalinar-password";
const KEYS_FILE: &str = "api-keys.json";
const SETTINGS_DIR: &str = "access";
const SETTINGS_FILE: &str = "settings.json";

/// A session ends after this long without a request...
const SESSION_IDLE: Duration = Duration::from_secs(12 * 3600);
/// ...and after this long in any case.
const SESSION_MAX: Duration = Duration::from_secs(7 * 24 * 3600);
/// Password hashes computed at once (each takes 19 MiB and real CPU).
const KDF_SLOTS: usize = 2;

/// Why an access operation was refused. `code` is the API's error code;
/// the message never contains a password or key.
#[derive(Debug)]
pub struct AccessError {
    pub kind: ErrorKind,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Invalid,
    Conflict,
    Forbidden,
    Unauthorized,
    TooManyAttempts,
    NotFound,
    Internal,
}

impl AccessError {
    fn new(kind: ErrorKind, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            code,
            message: message.into(),
        }
    }

    fn internal(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, code, message)
    }
}

/// What the control API and the `access` topic show. No secrets.
#[derive(Clone, Serialize, PartialEq)]
pub struct AccessView {
    /// Whether the web UI and the Gateway accept connections from the network.
    pub network_access: bool,
    pub password_set: bool,
    /// The address the service listens on right now.
    pub listen: String,
    pub port: u16,
    /// Where the network reaches this Host's web UI (Gateway: + `/v1`),
    /// while network access is on.
    pub network_urls: Vec<String>,
    /// The self-signed certificate, once one was made.
    pub certificate: Option<CertificateView>,
    pub api_keys: Vec<ApiKeyView>,
}

#[derive(Clone, Serialize, PartialEq)]
pub struct CertificateView {
    pub sha256_fingerprint: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Settings {
    network_access: bool,
}

/// A remote browser's login.
struct Session {
    csrf: String,
    created: Instant,
    last_seen: Instant,
}

/// A new session's cookie value and CSRF token.
pub struct NewSession {
    pub token: String,
    pub csrf: String,
}

#[derive(Clone)]
pub struct Access {
    inner: Arc<Inner>,
}

struct Inner {
    secrets_dir: PathBuf,
    settings_dir: PathBuf,
    hostname: String,
    /// The Host's addresses, read when they are offered (STD-7).
    probe: Arc<dyn DeviceProbe>,
    network_ip: IpAddr,
    untrusted_loopback: Vec<IpAddr>,
    events: EventBus,
    password: RwLock<Option<String>>,
    keys: RwLock<Vec<ApiKeyRecord>>,
    certificate: RwLock<Option<Arc<tls::Certificate>>>,
    /// The switch as it is now (what the listener and the guard obey).
    network: AtomicBool,
    /// The switch as saved: what the service tries at startup.
    wanted_at_start: bool,
    listen: Mutex<SocketAddr>,
    /// Keyed by the SHA-256 of the cookie value.
    sessions: Mutex<HashMap<[u8; 32], Session>>,
    throttle: Mutex<throttle::Throttle>,
    kdf: Semaphore,
    /// Bumped whenever a session or an API key stops being valid (logout,
    /// password change, switch off, revoke), so open streams re-check
    /// what let them in (SPEC-B-6).
    revoked: watch::Sender<u64>,
}

/// What let a network request in: the long-lived response it gets lives
/// only as long as this stays valid (SPEC-B-6).
#[derive(Clone)]
pub enum Credential {
    /// A remote browser's session cookie value.
    Session(String),
    /// A Gateway API key.
    ApiKey(String),
}

impl Access {
    /// `probe` is where the Host's name and addresses come from (STD-7),
    /// as for `/api/host`.
    pub fn new(
        config: &ServiceConfig,
        local_addr: SocketAddr,
        events: &EventBus,
        probe: Arc<dyn DeviceProbe>,
    ) -> Self {
        let secrets_dir = config.data_dir.join(SECRETS_DIR);
        let settings_dir = config.data_dir.join(SETTINGS_DIR);
        let password = std::fs::read_to_string(secrets_dir.join(PASSWORD_FILE))
            .ok()
            .map(|p| p.trim().to_owned())
            .filter(|p| p.starts_with("$argon2"));
        let keys = match std::fs::read(secrets_dir.join(KEYS_FILE)) {
            Ok(b) => serde_json::from_slice::<KeyFile>(&b)
                .map(|f| f.keys)
                .unwrap_or_else(|e| {
                    tracing::error!("secrets/{KEYS_FILE} is unreadable ({e}); no API key works");
                    Vec::new()
                }),
            Err(_) => Vec::new(),
        };
        let settings: Settings = std::fs::read(settings_dir.join(SETTINGS_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let certificate = tls::load(&secrets_dir).map(Arc::new);
        let access = Self {
            inner: Arc::new(Inner {
                secrets_dir,
                settings_dir,
                hostname: probe.snapshot().map(|h| h.hostname).unwrap_or_default(),
                probe,
                network_ip: config.network_ip,
                untrusted_loopback: config.untrusted_loopback.clone(),
                events: events.clone(),
                wanted_at_start: settings.network_access && password.is_some(),
                password: RwLock::new(password),
                keys: RwLock::new(keys),
                certificate: RwLock::new(certificate),
                network: AtomicBool::new(false),
                listen: Mutex::new(local_addr),
                sessions: Mutex::new(HashMap::new()),
                throttle: Mutex::new(throttle::Throttle::default()),
                kdf: Semaphore::new(KDF_SLOTS),
                revoked: watch::channel(0).0,
            }),
        };
        access.publish();
        access
    }

    /// Whether a connection from `ip` is the Host itself: a loopback peer
    /// address. Nothing else (no header, no cookie) makes a request local.
    pub fn is_host(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        ip.is_loopback() && !self.inner.untrusted_loopback.contains(&ip)
    }

    pub fn network_on(&self) -> bool {
        self.inner.network.load(Ordering::SeqCst)
    }

    /// Whether network access was on when the service last ran.
    pub fn wanted_at_start(&self) -> bool {
        self.inner.wanted_at_start
    }

    pub fn hostname(&self) -> &str {
        &self.inner.hostname
    }

    pub fn password_set(&self) -> bool {
        self.inner.password.read().unwrap().is_some()
    }

    pub fn view(&self) -> AccessView {
        let listen = *self.inner.listen.lock().unwrap();
        let network = self.network_on();
        AccessView {
            network_access: network,
            password_set: self.password_set(),
            listen: listen.to_string(),
            port: listen.port(),
            network_urls: if network {
                self.network_urls(listen.port())
            } else {
                Vec::new()
            },
            certificate: self
                .inner
                .certificate
                .read()
                .unwrap()
                .as_ref()
                .map(|c| CertificateView {
                    sha256_fingerprint: c.sha256_fingerprint.clone(),
                }),
            api_keys: self.api_keys(),
        }
    }

    fn network_urls(&self, port: u16) -> Vec<String> {
        let mut urls = Vec::new();
        // LAN IPs first — they work from every device on the network.
        let network_ip = self.inner.network_ip;
        let reachable = self.inner.probe.lan_addresses().into_iter().filter(|ip| {
            if network_ip.is_unspecified() {
                ip.is_ipv4() == network_ip.is_ipv4()
            } else {
                *ip == network_ip
            }
        });
        for ip in reachable {
            urls.push(match ip {
                IpAddr::V4(v4) => format!("https://{v4}:{port}"),
                IpAddr::V6(v6) => format!("https://[{v6}]:{port}"),
            });
        }
        // Hostname as a convenience fallback.
        if !self.inner.hostname.is_empty() {
            urls.push(format!("https://{}:{port}", self.inner.hostname));
        }
        urls
    }

    fn publish(&self) {
        self.inner.events.set_state(TOPIC, &self.view());
    }

    // --- the switch (driven by `server::Listener`) ---------------------

    /// Record the address now listened on.
    pub fn set_listen(&self, addr: SocketAddr) {
        *self.inner.listen.lock().unwrap() = addr;
        self.publish();
    }

    /// Turn the switch in memory. Turning it off logs every remote browser
    /// out at once.
    pub fn set_network(&self, on: bool) {
        self.inner.network.store(on, Ordering::SeqCst);
        if !on {
            self.inner.sessions.lock().unwrap().clear();
            self.revoked();
        }
        self.publish();
    }

    /// Save the switch for the next start.
    pub fn save_network(&self, on: bool) -> Result<(), AccessError> {
        let data = serde_json::to_vec_pretty(&Settings { network_access: on }).unwrap();
        write_private(&self.inner.settings_dir, SETTINGS_FILE, &data)
            .map_err(|e| AccessError::internal("settings_io", format!("cannot save: {e}")))
    }

    /// Make the certificate unless one exists. Slow: call off the runtime.
    pub fn ensure_certificate(&self) -> Result<(), AccessError> {
        if self.inner.certificate.read().unwrap().is_some() {
            return Ok(());
        }
        let cert = tls::generate(
            &self.inner.secrets_dir,
            &self.inner.hostname,
            &self.inner.probe.lan_addresses(),
        )
        .map_err(|e| {
            AccessError::internal(
                "certificate_failed",
                format!("cannot make the certificate: {e}"),
            )
        })?;
        tracing::info!(
            "made a self-signed certificate for network access, SHA-256 {}",
            cert.sha256_fingerprint
        );
        *self.inner.certificate.write().unwrap() = Some(Arc::new(cert));
        self.publish();
        Ok(())
    }

    /// The TLS settings network connections are served with.
    pub fn tls_config(&self) -> Option<Arc<rustls::ServerConfig>> {
        self.inner
            .certificate
            .read()
            .unwrap()
            .as_ref()
            .map(|c| c.server_config.clone())
    }

    pub fn certificate_pem(&self) -> Option<String> {
        self.inner
            .certificate
            .read()
            .unwrap()
            .as_ref()
            .map(|c| c.pem.clone())
    }

    // --- the password ----------------------------------------------------

    /// Set or change the Dalinar password. A change from the network needs
    /// the current password; the Host itself is trusted. Every remote
    /// browser is logged out.
    pub async fn set_password(
        &self,
        new: String,
        current: Option<String>,
        from_host: bool,
    ) -> Result<(), AccessError> {
        password::check(&new).map_err(|code| {
            let message = match code {
                "password_too_short" => {
                    format!(
                        "the password needs at least {} characters",
                        password::MIN_LEN
                    )
                }
                _ => format!("the password may be at most {} bytes", password::MAX_LEN),
            };
            AccessError::new(ErrorKind::Invalid, code, message)
        })?;
        if !from_host {
            let ok = match current {
                Some(c) => self.verify_password(c).await?,
                None => false,
            };
            if !ok {
                return Err(AccessError::new(
                    ErrorKind::Forbidden,
                    "current_password_wrong",
                    "changing the password from the network needs the current password",
                ));
            }
        }
        let _slot = self.inner.kdf.acquire().await.expect("never closed");
        let phc = tokio::task::spawn_blocking(move || password::hash(&new))
            .await
            .map_err(|e| AccessError::internal("password_hash_failed", e.to_string()))?
            .map_err(|e| AccessError::internal("password_hash_failed", e))?;
        let mut stored = self.inner.password.write().unwrap();
        write_private(&self.inner.secrets_dir, PASSWORD_FILE, phc.as_bytes())
            .map_err(|e| AccessError::internal("secrets_io", format!("cannot save: {e}")))?;
        *stored = Some(phc);
        drop(stored);
        self.inner.sessions.lock().unwrap().clear();
        self.revoked();
        self.publish();
        Ok(())
    }

    async fn verify_password(&self, candidate: String) -> Result<bool, AccessError> {
        let Some(phc) = self.inner.password.read().unwrap().clone() else {
            return Ok(false);
        };
        let _slot = self.inner.kdf.acquire().await.expect("never closed");
        tokio::task::spawn_blocking(move || password::verify(&candidate, &phc))
            .await
            .map_err(|e| AccessError::internal("password_check_failed", e.to_string()))
    }

    // --- sessions (remote browsers) --------------------------------------

    /// Log a remote browser in. Wrong passwords are throttled per address
    /// (lockouts that double) and overall ([`throttle`], SPEC-B-13); while
    /// throttled, even the right password is refused.
    pub async fn login(&self, ip: IpAddr, candidate: String) -> Result<NewSession, AccessError> {
        let checked = self
            .inner
            .throttle
            .lock()
            .unwrap()
            .check(ip, Instant::now());
        if let Err(wait) = checked {
            return Err(AccessError::new(
                ErrorKind::TooManyAttempts,
                "too_many_attempts",
                format!(
                    "too many wrong passwords; try again in {} seconds",
                    wait.as_secs().max(1)
                ),
            ));
        }
        if !self.password_set() {
            return Err(AccessError::new(
                ErrorKind::Conflict,
                "password_not_set",
                "no Dalinar password is set",
            ));
        }
        if !self.verify_password(candidate).await? {
            self.inner
                .throttle
                .lock()
                .unwrap()
                .failed(ip, Instant::now());
            return Err(AccessError::new(
                ErrorKind::Unauthorized,
                "wrong_password",
                "that is not the Dalinar password",
            ));
        }
        self.inner.throttle.lock().unwrap().succeeded(ip);
        let session = NewSession {
            token: random_hex(32),
            csrf: random_hex(32),
        };
        let now = Instant::now();
        let mut sessions = self.inner.sessions.lock().unwrap();
        sessions.retain(|_, s| live(s, now));
        sessions.insert(
            digest(&session.token),
            Session {
                csrf: session.csrf.clone(),
                created: now,
                last_seen: now,
            },
        );
        Ok(session)
    }

    /// The CSRF token of the live session `token` names, if any.
    pub fn session_csrf(&self, token: &str) -> Option<String> {
        let now = Instant::now();
        let mut sessions = self.inner.sessions.lock().unwrap();
        let key = digest(token);
        let s = sessions.get_mut(&key)?;
        if !live(s, now) {
            sessions.remove(&key);
            return None;
        }
        s.last_seen = now;
        Some(s.csrf.clone())
    }

    pub fn logout(&self, token: &str) {
        self.inner.sessions.lock().unwrap().remove(&digest(token));
        self.revoked();
    }

    // --- what open streams re-check (SPEC-B-6) ----------------------------

    fn revoked(&self) {
        self.inner.revoked.send_modify(|n| *n += 1);
    }

    /// Changes whenever a session or key may have stopped being valid.
    pub fn revocations(&self) -> watch::Receiver<u64> {
        self.inner.revoked.subscribe()
    }

    /// Whether what let a network request in still would. An open stream
    /// counts as the browser being there, like any request it makes.
    pub fn still_valid(&self, c: &Credential) -> bool {
        self.network_on()
            && match c {
                Credential::Session(token) => self.session_csrf(token).is_some(),
                Credential::ApiKey(key) => self.api_key_valid(key),
            }
    }

    // --- API keys --------------------------------------------------------

    pub fn api_keys(&self) -> Vec<ApiKeyView> {
        self.inner
            .keys
            .read()
            .unwrap()
            .iter()
            .map(ApiKeyView::from)
            .collect()
    }

    /// Create a named key. Returns it with the key itself, which is never
    /// available again.
    pub fn create_api_key(&self, name: &str) -> Result<(ApiKeyView, String), AccessError> {
        let name = keys::check_name(name)
            .map_err(|m| AccessError::new(ErrorKind::Invalid, "invalid_name", m))?;
        let mut stored = self.inner.keys.write().unwrap();
        if stored.iter().any(|k| k.name.eq_ignore_ascii_case(name)) {
            return Err(AccessError::new(
                ErrorKind::Conflict,
                "api_key_name_taken",
                format!("an API key named `{name}` exists already"),
            ));
        }
        let (key, record) = keys::generate(name, crate::profiles::now_secs());
        let view = ApiKeyView::from(&record);
        let mut next = stored.clone();
        next.push(record);
        self.save_keys(&next)?;
        *stored = next;
        drop(stored);
        self.publish();
        Ok((view, key))
    }

    /// Revoke a key: from the moment this returns, it opens nothing.
    pub fn revoke_api_key(&self, id: &str) -> Result<(), AccessError> {
        let mut stored = self.inner.keys.write().unwrap();
        if !stored.iter().any(|k| k.id == id) {
            return Err(AccessError::new(
                ErrorKind::NotFound,
                "api_key_not_found",
                format!("no API key `{id}`"),
            ));
        }
        let next: Vec<_> = stored.iter().filter(|k| k.id != id).cloned().collect();
        self.save_keys(&next)?;
        *stored = next;
        drop(stored);
        self.revoked();
        self.publish();
        Ok(())
    }

    /// Whether `presented` is a current API key.
    pub fn api_key_valid(&self, presented: &str) -> bool {
        keys::find(&self.inner.keys.read().unwrap(), presented).is_some()
    }

    fn save_keys(&self, records: &[ApiKeyRecord]) -> Result<(), AccessError> {
        let data = serde_json::to_vec_pretty(&KeyFile {
            keys: records.to_vec(),
        })
        .unwrap();
        write_private(&self.inner.secrets_dir, KEYS_FILE, &data)
            .map_err(|e| AccessError::internal("secrets_io", format!("cannot save: {e}")))
    }
}

/// Constant-time equality for tokens.
pub fn same_secret(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn live(s: &Session, now: Instant) -> bool {
    now.duration_since(s.last_seen) < SESSION_IDLE && now.duration_since(s.created) < SESSION_MAX
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// `n` random bytes from the OS, as hex.
pub(crate) fn random_hex(n: usize) -> String {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).expect("the OS random number generator");
    keys::hex(&buf)
}
