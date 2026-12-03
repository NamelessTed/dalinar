//! Shared application state handed to every route handler.
//!
//! One field per module. Modules own their own internals; handlers reach a
//! module only through its public methods.

use std::net::SocketAddr;
use std::sync::Arc;

use crate::access::Access;
use crate::adapters::Adapters;
use crate::catalog::Catalog;
use crate::compatibility::Compatibility;
use crate::config::ServiceConfig;
use crate::containers::ContainerRuntime;
use crate::converter::Converter;
use crate::devices::DeviceProbe;
use crate::downloads::Downloads;
use crate::events::EventBus;
use crate::footprint::Estimator;
use crate::importer::Importer;
use crate::installer::Installer;
use crate::instances::Supervisor;
use crate::library::Library;
use crate::model_source::ModelSource;
use crate::monitoring::{FootprintEstimates, Monitoring};
use crate::profiles::Profiles;
use crate::secrets::Secrets;
use crate::self_update::SelfUpdate;
use crate::server::Listener;
use crate::setup::Setup;
use crate::setup_steps::SetupSteps;
use crate::upstream_check::{HttpUpstreamSource, UpstreamChecker};

#[derive(Clone)]
pub struct AppState {
    /// Network access, the Dalinar password, API keys, sessions (19).
    pub access: Access,
    pub config: Arc<ServiceConfig>,
    /// The address the service actually bound (port resolved).
    pub local_addr: SocketAddr,
    pub events: EventBus,
    pub device_probe: Arc<dyn DeviceProbe>,
    pub downloads: Downloads,
    pub importer: Importer,
    pub library: Library,
    /// The accept loop; switches network access on and off (19).
    pub listener: Listener,
    pub model_source: Arc<dyn ModelSource>,
    /// (EC-01) Every Model Source adapter, by name (searches and
    /// downloads route through this).
    pub model_sources: std::collections::BTreeMap<String, Arc<dyn ModelSource>>,
    pub container_runtime: Arc<dyn ContainerRuntime>,
    pub catalog: Arc<Catalog>,
    /// Radiance-style download-and-convert of `convert` Paired Models (28).
    pub converter: Converter,
    /// Setup Steps run after a Paired Model downloads (ticket 04).
    pub setup_steps: SetupSteps,
    pub installer: Installer,
    pub instances: Supervisor,
    pub profiles: Profiles,
    pub secrets: Secrets,
    /// Self-Update (23): newer releases, approval, install.
    pub self_update: SelfUpdate,
    /// The first-run wizard's backend: Host Checks and their fixes (22).
    pub setup: Setup,
    /// The live dashboard rows (18), kept fresh by `monitoring::task`.
    pub monitoring: Monitoring,
    /// The Footprint Estimator (09): draft Launch Profiles against the Host.
    pub footprint: Estimator,
    /// The Footprint Estimates behind the dashboard's comparison: the
    /// Estimator, unless the Adapters replace it (a test fake).
    pub estimates: Arc<dyn FootprintEstimates>,
    /// The Compatibility Resolver (08): Engine→Models, Model→Engines,
    /// Family→Engines, driven only by the Engine Manifest schema.
    pub compatibility: Compatibility,
    /// The upstream-version check (engine-catalog-freshness 01). `None` when
    /// no Engine declares `[upstream_check]` — the task is then skipped.
    pub upstream_checker: Option<UpstreamChecker>,
}

impl AppState {
    pub fn new(config: ServiceConfig, local_addr: SocketAddr, adapters: Adapters) -> Self {
        let catalog = Arc::new(Catalog::load(&config.engine_manifests));
        let events = EventBus::new();
        let library = Library::new(&config, &events);
        let secrets = Secrets::new(&config);
        let access = Access::new(&config, local_addr, &events, adapters.device_probe.clone());
        let setup = Setup::new(&config, &adapters, &library, &access);
        let listener = Listener::new(local_addr, config.network_ip, access.clone());
        let model_sources = adapters.source_registry();
        let downloads = Downloads::new(
            &config,
            &adapters,
            model_sources.clone(),
            &library,
            &secrets,
            &events,
        );
        let installer = Installer::new(
            &config.data_dir,
            catalog.clone(),
            adapters.container_runtime.clone(),
            adapters.model_source.clone(),
            config.download_retry_delays.clone(),
            events.clone(),
        );
        let profiles = Profiles::new(
            &config.data_dir,
            catalog.clone(),
            installer.clone(),
            library.clone(),
            adapters.device_probe.clone(),
            events.clone(),
        );
        let instances = Supervisor::new(
            &config,
            adapters.container_runtime.clone(),
            catalog.clone(),
            installer.clone(),
            library.clone(),
            profiles.clone(),
            adapters.device_probe.clone(),
            events.clone(),
        );
        let footprint = Estimator::new(
            catalog.clone(),
            library.clone(),
            profiles.clone(),
            instances.clone(),
            adapters.device_probe.clone(),
        );
        let self_update = SelfUpdate::new(
            &config,
            adapters.release_source.clone(),
            adapters.package_installer.clone(),
            instances.clone(),
            &events,
        );
        let upstream_checker = upstream_checker(
            catalog.clone(),
            &installer,
            adapters.upstream_source.clone(),
            &config,
        );
        // The dashboard's comparison is the real Footprint Estimator (STD-6:
        // internal domain logic, not an outside-world seam tests replace).
        let estimates: Arc<dyn FootprintEstimates> = Arc::new(footprint.clone());
        let compatibility = Compatibility::new(catalog.clone(), installer.clone(), library.clone());
        let converter = Converter::new(
            &config.data_dir,
            catalog.clone(),
            installer.clone(),
            library.clone(),
            downloads.clone(),
            adapters.container_runtime.clone(),
            events.clone(),
        );
        let setup_steps = SetupSteps::new(
            &config.data_dir,
            catalog.clone(),
            installer.clone(),
            library.clone(),
            adapters.container_runtime.clone(),
            adapters.model_source.clone(),
            events.clone(),
        );
        Self {
            access,
            listener,
            installer,
            instances,
            profiles,
            catalog,
            converter,
            setup_steps,
            config: Arc::new(config),
            local_addr,
            device_probe: adapters.device_probe,
            downloads,
            importer: Importer::new(&events),
            library,
            model_source: adapters.model_source,
            model_sources,
            container_runtime: adapters.container_runtime,
            monitoring: Monitoring::new(),
            footprint,
            estimates,
            compatibility,
            events,
            secrets,
            self_update,
            setup,
            upstream_checker,
        }
    }
}

/// The upstream-version checker (engine-catalog-freshness 01), or `None`
/// when no Engine declares an `[upstream_check]` block: nothing to poll,
/// no task to spawn. The real service falls back to the real platform APIs.
fn upstream_checker(
    catalog: Arc<Catalog>,
    installer: &Installer,
    source: Option<std::sync::Arc<dyn crate::upstream_check::UpstreamSource>>,
    config: &crate::config::ServiceConfig,
) -> Option<UpstreamChecker> {
    if !catalog
        .engines()
        .iter()
        .any(|e| matches!(&e.status, crate::catalog::EntryStatus::Available(m) if m.upstream_check.is_some()))
    {
        return None;
    }
    Some(UpstreamChecker::new(
        catalog.clone(),
        installer.clone(),
        source.unwrap_or_else(|| std::sync::Arc::new(HttpUpstreamSource::new())),
        config.upstream_check_interval,
    ))
}
