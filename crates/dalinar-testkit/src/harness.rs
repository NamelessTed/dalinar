//! Boots the real service in-process on an ephemeral loopback port.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dalinar::catalog::ManifestFile;
use dalinar::containers::ContainerRuntime;
use dalinar::devices::DeviceProbe;
use dalinar::model_source::ModelSource;
use dalinar::self_update::install::PackageInstaller;
use dalinar::self_update::source::ReleaseSource;
use dalinar::setup::HostSystem;
use dalinar::{Adapters, Service, ServiceConfig};
use serde::de::DeserializeOwned;

use crate::fakes::container_runtime::FakeContainerRuntime;
use crate::fakes::device_probe::FakeDeviceProbe;
use crate::fakes::devices::fake_host;
use crate::fakes::engines;
use crate::fakes::host_system::FakeHostSystem;
use crate::fakes::model_source::FakeModelSource;
use crate::fakes::package_installer::FakePackageInstaller;
use crate::fakes::releases::{self, FakeReleases};
use crate::fakes::upstream_source::FakeUpstreamSource;
use crate::sse::EventStream;

/// A running service plus an HTTP client pointed at it. Dropping it stops
/// the service.
pub struct TestHarness {
    service: Service,
    data_dir: DataDir,
    base_url: String,
    client: reqwest::Client,
}

/// Choose fakes and config before starting. Every adapter defaults to a fake,
/// so a test only names the ones it cares about.
pub struct TestHarnessBuilder {
    config: ServiceConfig,
    data_dir: Option<std::path::PathBuf>,
    container_runtime: Arc<dyn ContainerRuntime>,
    device_probe: Arc<dyn DeviceProbe>,
    host_system: Arc<dyn HostSystem>,
    model_source: Arc<dyn ModelSource>,
    /// (EC-01) Extra Model Source adapters by name. Hugging Face is the
    /// only shipped Model Source (59); the primary registers itself too.
    model_sources: std::collections::BTreeMap<String, Arc<dyn ModelSource>>,
    package_installer: Arc<dyn PackageInstaller>,
    release_source: Option<Arc<dyn ReleaseSource>>,
    upstream_source: Option<Arc<dyn dalinar::upstream_check::UpstreamSource>>,
}

/// A fresh temp dir (removed on drop), or a dir the test owns, e.g. to
/// restart the service on the same state.
enum DataDir {
    Temp(tempfile::TempDir),
    Given(std::path::PathBuf),
}

impl DataDir {
    fn path(&self) -> &std::path::Path {
        match self {
            DataDir::Temp(t) => t.path(),
            DataDir::Given(p) => p,
        }
    }
}

impl TestHarness {
    pub fn builder() -> TestHarnessBuilder {
        let mut config = ServiceConfig::loopback(0);
        config.device_poll_interval = Duration::from_millis(20);
        config.metrics_poll_interval = Duration::from_millis(20);
        config.download_retry_delays = vec![Duration::from_millis(10); 3];
        config.instance_restart_delays = [10, 20, 40].map(Duration::from_millis).to_vec();
        // Network access (19) without a LAN interface: "the network" is
        // 127.0.0.1, and peers connecting from `remote::REMOTE_IP` count as
        // another machine.
        config.network_ip = std::net::Ipv4Addr::LOCALHOST.into();
        config.untrusted_loopback = vec![crate::remote::REMOTE_IP];
        // A fixed version, so Self-Update tests know what's newer (23).
        config.version = "0.1.0-1".to_owned();
        TestHarnessBuilder {
            config,
            data_dir: None,
            container_runtime: Arc::new(FakeContainerRuntime::new()),
            device_probe: Arc::new(FakeDeviceProbe::new(fake_host(vec![]))),
            host_system: Arc::new(FakeHostSystem::prepared()),
            model_source: Arc::new(FakeModelSource::new()),
            model_sources: std::collections::BTreeMap::new(),
            // Never the real installer: no test may run pkexec.
            package_installer: Arc::new(FakePackageInstaller::new()),
            release_source: None,
            upstream_source: Some(Arc::new(FakeUpstreamSource::up_to_date())),
        }
    }

    /// Start with all defaults (a Host with no Devices).
    pub async fn start() -> Self {
        Self::builder().start().await
    }

    pub fn addr(&self) -> SocketAddr {
        self.service.local_addr()
    }

    /// `http://127.0.0.1:<port>`
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// A client on another machine (see [`crate::remote`]).
    pub fn remote(&self) -> crate::Remote {
        crate::Remote::new(self.addr().port())
    }

    /// Stop the service as if its process died (downloads in flight are cut
    /// off, nothing is saved on the way out), and wait until its tasks are
    /// gone. With [`TestHarnessBuilder::data_dir`], start a new harness on
    /// the same dir to test a restart.
    pub async fn stop(self) {
        let TestHarness {
            service, data_dir, ..
        } = self;
        // Every task and connection has ended when this returns (STD-4).
        service.stop().await;
        drop(data_dir);
    }

    /// Shut the service down cleanly, as SIGTERM does to the binary
    /// (systemd stop, package removal, reboot): every Instance is stopped
    /// and its container removed before this returns.
    pub async fn shut_down(self) {
        let TestHarness {
            service, data_dir, ..
        } = self;
        service.shut_down().await;
        drop(data_dir);
    }

    /// The service's data dir (a temp dir removed when the harness drops).
    pub fn data_dir(&self) -> &std::path::Path {
        self.data_dir.path()
    }

    /// `PUT path` with a JSON body, returning the raw response.
    pub async fn put(&self, path: &str, body: &impl serde::Serialize) -> reqwest::Response {
        self.request(reqwest::Method::PUT, path)
            .json(body)
            .send()
            .await
            .unwrap_or_else(|e| panic!("PUT {path}: {e}"))
    }

    /// A request builder for any method, e.g. `svc.request(Method::PATCH, "/api/x")`.
    pub fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client.request(method, self.url(path))
    }

    /// `POST path` with a JSON body, returning the raw response.
    pub async fn post(&self, path: &str, body: &impl serde::Serialize) -> reqwest::Response {
        self.request(reqwest::Method::POST, path)
            .json(body)
            .send()
            .await
            .unwrap_or_else(|e| panic!("POST {path}: {e}"))
    }

    /// `POST path` with a JSON body, asserting 2xx, and decode the JSON reply.
    pub async fn post_json<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> T {
        decode("POST", path, self.post(path, body).await).await
    }

    /// `DELETE path`, returning the raw response.
    pub async fn delete(&self, path: &str) -> reqwest::Response {
        self.request(reqwest::Method::DELETE, path)
            .send()
            .await
            .unwrap_or_else(|e| panic!("DELETE {path}: {e}"))
    }

    /// `GET path`, asserting 2xx, and decode the JSON body.
    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> T {
        decode("GET", path, self.get(path).await).await
    }

    /// Subscribe to the streaming channel (`GET /api/events`).
    pub async fn events(&self) -> EventStream {
        let resp = self.get("/api/events").await;
        assert!(
            resp.status().is_success(),
            "GET /api/events -> {}",
            resp.status()
        );
        EventStream::new(resp)
    }

    /// `GET path`, returning the raw response whatever its status.
    pub async fn get(&self, path: &str) -> reqwest::Response {
        self.client
            .get(self.url(path))
            .send()
            .await
            .unwrap_or_else(|e| panic!("GET {path}: {e}"))
    }
}

async fn decode<T: DeserializeOwned>(method: &str, path: &str, resp: reqwest::Response) -> T {
    let status = resp.status();
    let body = resp.text().await.expect("read body");
    assert!(status.is_success(), "{method} {path} -> {status}: {body}");
    serde_json::from_str(&body)
        .unwrap_or_else(|e| panic!("{method} {path}: bad JSON ({e}): {body}"))
}

impl TestHarnessBuilder {
    /// Any Container Runtime: usually a [`FakeContainerRuntime`] (keep a
    /// clone to change it mid-test), or the real Podman adapter.
    pub fn container_runtime(mut self, runtime: impl ContainerRuntime) -> Self {
        self.container_runtime = Arc::new(runtime);
        self
    }

    /// Any Device Probe: usually a [`FakeDeviceProbe`] (keep a clone to
    /// change the Host mid-test), or the real sysfs probe for the smoke tier.
    pub fn device_probe(mut self, probe: impl DeviceProbe) -> Self {
        self.device_probe = Arc::new(probe);
        self
    }

    /// The Host the first-run wizard checks and fixes (22): usually a
    /// [`FakeHostSystem`] (default: prepared, every check passes; keep a
    /// clone to change facts mid-test and see what the fixes asked for), or
    /// the real adapter pointed at stub programs.
    pub fn host_system(mut self, host: impl HostSystem) -> Self {
        self.host_system = Arc::new(host);
        self
    }

    /// Any Model Source: usually a [`FakeModelSource`] (keep a clone to
    /// change it mid-test), or a real adapter pointed at a local server.
    pub fn model_source(mut self, source: impl ModelSource) -> Self {
        self.model_source = Arc::new(source);
        self
    }

    /// Register an extra Model Source adapter under a name (EC-01), so
    /// searches and downloads can route to it.
    pub fn extra_model_source(
        mut self,
        name: dalinar::model_source::SourceName,
        source: impl ModelSource,
    ) -> Self {
        self.model_sources
            .insert(name.as_str().to_string(), Arc::new(source));
        self
    }

    /// Self-Update configured with the test release key, reading releases
    /// from `releases` (keep a clone to publish, tamper, hold).
    pub fn releases(mut self, releases: FakeReleases) -> Self {
        self.config.self_update = releases::configured();
        self.release_source = Some(Arc::new(releases));
        self
    }

    /// The installer Self-Update hands verified packages to (default: a
    /// fresh [`FakePackageInstaller`]).
    pub fn package_installer(mut self, installer: FakePackageInstaller) -> Self {
        self.package_installer = Arc::new(installer);
        self
    }

    /// The upstream-version check source (default: a fake reporting
    /// "up to date"). Tests keep a clone to assert what it was asked.
    pub fn upstream_source(mut self, source: FakeUpstreamSource) -> Self {
        self.upstream_source = Some(Arc::new(source));
        self
    }

    /// The running Dalinar's version (default `0.1.0-1`).
    pub fn version(mut self, version: &str) -> Self {
        self.config.version = version.to_owned();
        self
    }

    /// The pacman package cache Self-Update reads the superseded package
    /// from (default the real `/var/cache/pacman/pkg`).
    pub fn pacman_cache_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.config.pacman_cache_dir = dir.into();
        self
    }

    /// Use an existing data dir (kept after the harness drops) instead of a
    /// fresh temp dir, e.g. to restart the service on the same state.
    pub fn data_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.data_dir = Some(dir.into());
        self
    }

    /// Add an Engine Manifest to the Catalog (which starts with the bundled
    /// manifests). A manifest with the same file name replaces that one.
    pub fn engine_manifest(mut self, file: ManifestFile) -> Self {
        let list = &mut self.config.engine_manifests;
        match list.iter_mut().find(|f| f.file_name == file.file_name) {
            Some(existing) => *existing = file,
            None => list.push(file),
        }
        self
    }

    /// Add the test-only fake Engine (`fakes::engines`) to the Catalog.
    pub fn fake_engine(self) -> Self {
        self.engine_manifest(engines::fake_engine())
    }

    /// Adjust the service config (the listen address stays loopback:0
    /// unless you change it; `data_dir` is always replaced by a temp dir or
    /// the dir given to [`Self::data_dir`]).
    pub fn config(mut self, f: impl FnOnce(&mut ServiceConfig)) -> Self {
        f(&mut self.config);
        self
    }

    pub async fn start(mut self) -> TestHarness {
        let data_dir = match self.data_dir {
            Some(dir) => DataDir::Given(dir),
            None => DataDir::Temp(tempfile::tempdir().expect("temp data dir")),
        };
        self.config.data_dir = data_dir.path().to_owned();
        let adapters = Adapters {
            container_runtime: self.container_runtime,
            device_probe: self.device_probe,
            host_system: self.host_system,
            model_source: self.model_source,
            model_sources: self.model_sources,
            package_installer: self.package_installer,
            release_source: self.release_source,
            upstream_source: self.upstream_source,
        };
        let service = Service::start(self.config, adapters)
            .await
            .expect("service starts");
        let base_url = format!("http://{}", service.local_addr());
        TestHarness {
            service,
            data_dir,
            base_url,
            client: reqwest::Client::new(),
        }
    }
}
