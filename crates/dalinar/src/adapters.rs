//! The outside-world adapters the service talks through.
//!
//! Each field is a narrow trait object. `Adapters::real()` wires the
//! production implementations; `dalinar_testkit` wires fakes. When a ticket
//! adds an adapter (Container Runtime, Model Source, ...), add one field
//! here, one line in `real()`, and one default in the testkit builder.

use std::sync::Arc;

use std::collections::BTreeMap;

use crate::containers::ContainerRuntime;
use crate::containers::podman::Podman;
use crate::devices::DeviceProbe;
use crate::devices::sysfs::SysfsDeviceProbe;
use crate::model_source::ModelSource;
use crate::model_source::huggingface::HuggingFace;
use crate::self_update::install::{PackageInstaller, SystemdPkexec};
use crate::self_update::source::ReleaseSource;
use crate::setup::HostSystem;
use crate::setup::system::SystemHost;
use crate::upstream_check::UpstreamSource;

#[derive(Clone)]
pub struct Adapters {
    pub container_runtime: Arc<dyn ContainerRuntime>,
    pub device_probe: Arc<dyn DeviceProbe>,
    /// What the first-run wizard checks and fixes on the Host (22).
    pub host_system: Arc<dyn HostSystem>,
    pub model_source: Arc<dyn ModelSource>,
    /// (EC-01) Additional Model Source adapters beyond the primary one, by
    /// source name. Hugging Face is the only shipped Model Source (59); this
    /// stays the registration point for any future adapter, and lets tests
    /// register fakes under other names. Downloads and searches route by
    /// name; the primary is registered under its own name too (see
    /// `source_registry`).
    pub model_sources: BTreeMap<String, Arc<dyn ModelSource>>,
    /// Installs a verified Dalinar package (23): `pkexec` + the root
    /// helper in its own transient systemd unit.
    pub package_installer: Arc<dyn PackageInstaller>,
    /// The private release location (23). `None` (the real service) reads
    /// the configured location; tests pass a fake.
    pub release_source: Option<Arc<dyn ReleaseSource>>,
    /// The upstream-version checks' source (engine-catalog-freshness 01).
    /// `None` (the real service) defaults to the real platform APIs; tests
    /// pass a fake.
    pub upstream_source: Option<Arc<dyn UpstreamSource>>,
}

impl Adapters {
    /// Every Model Source adapter, by name, the primary registered under
    /// its own name (EC-01).
    pub fn source_registry(&self) -> BTreeMap<String, Arc<dyn ModelSource>> {
        let mut out = self.model_sources.clone();
        let name = self.model_source.source_name().as_str().to_string();
        out.entry(name).or_insert_with(|| self.model_source.clone());
        out
    }

    /// Production adapters for the real Host.
    pub fn real() -> Self {
        let hf: Arc<dyn ModelSource> = Arc::new(HuggingFace::new());
        Self {
            container_runtime: Arc::new(Podman::new()),
            device_probe: Arc::new(SysfsDeviceProbe::default()),
            host_system: Arc::new(SystemHost::default()),
            model_source: hf,
            model_sources: BTreeMap::new(),
            package_installer: Arc::new(SystemdPkexec::default()),
            release_source: None,
            upstream_source: None,
        }
    }
}
