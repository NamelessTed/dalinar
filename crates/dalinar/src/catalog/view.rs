//! JSON shapes of the Engine Catalog for the control API
//! (`GET /api/engines`, `GET /api/engines/{id}`,
//! `POST /api/setting-options`).
//!
//! The detail view's sections (`settings`, `speculative_methods`, ...) use
//! the manifest types' own serialization. Launch templates (`args`) are
//! internal to launching and are never serialized.

use serde::Serialize;
use serde_json::Value;

use super::launch::{OptionState, SettingState, SplitModeState};
use super::manifest::*;
use super::{Catalog, CatalogEntry, EntryStatus, Problem};
pub use crate::installer::view::BuildInstallView;
use crate::upstream_check::UpstreamCheckView;

/// Where the views get each Build's install state (the Engine Installer).
pub trait BuildInstalls {
    fn build_install(&self, engine: &str, build: &str) -> BuildInstallView;

    /// The GPU architectures the Build runs on here: the installed image's
    /// own declaration when the Build has a `gpu_architectures_label` (28).
    fn build_architectures(&self, _engine: &str, build: &Build) -> Vec<String> {
        build.gpu_architectures.clone()
    }

    /// The Engine's upstream-version check, when a check ran for it.
    fn upstream_check(&self, _engine: &str) -> Option<UpstreamCheckView> {
        None
    }
}

/// `GET /api/engines` and the `engines` topic.
#[derive(Debug, Clone, Serialize)]
pub struct EngineList {
    pub engines: Vec<EngineSummary>,
}

impl EngineList {
    pub fn new(catalog: &Catalog, installs: &dyn BuildInstalls) -> Self {
        Self {
            engines: catalog
                .engines()
                .iter()
                .map(|e| EngineSummary::new(e, installs))
                .collect(),
        }
    }
}

/// One Engine on the Catalog page.
#[derive(Debug, Clone, Serialize)]
pub struct EngineSummary {
    pub id: String,
    /// Falls back to the id when an invalid manifest has no readable name.
    pub name: String,
    pub description: Option<String>,
    pub homepage: Option<String>,
    /// `null` for an unavailable Engine.
    pub support_level: Option<SupportLevel>,
    /// False when the manifest is invalid; `problems` says why.
    pub available: bool,
    pub problems: Vec<Problem>,
    /// Whether any Build is installed.
    pub installed: bool,
    /// Disk space of every installed Build together.
    pub disk_bytes: u64,
    pub manifest_file: String,
    /// (EC-01) The Model Sources this Engine names, in manifest order.
    pub model_source_names: Vec<String>,
    /// (EC-01) The `[sources]` entries, resolved.
    pub sources: Vec<EngineSourceView>,
    pub builds: Vec<BuildView>,
    /// `null` for an unavailable Engine.
    pub features: Option<FeaturesView>,
    /// `null` when no upstream check ran for this Engine (no
    /// `[upstream_check]` block, or the check has not run yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_check: Option<UpstreamCheckView>,
    /// The manifest's Model Search Entries, in manifest order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_searches: Vec<ModelSearch>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BuildView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub gpu_stack: GpuStack,
    pub gpu_architectures: Vec<String>,
    /// The Build's own Support Level, or the Engine's.
    pub support_level: SupportLevel,
    pub source: BuildSourceView,
    /// Same as `install.state` being `installed` (or `uninstalling`).
    pub installed: bool,
    pub install: BuildInstallView,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BuildSourceView {
    /// Pulls an upstream-published image.
    Image {
        image: String,
        digest: Option<String>,
        /// Compressed download size, when the manifest states it.
        download_bytes: Option<u64>,
    },
    /// Runs upstream install steps on a generic base image.
    InstallSteps { base_image: String, steps: usize },
}

/// One of the manifest's `[sources]` entries, as the control API shows
/// it (EC-01). The rules behind each source live in the Model Sources
/// module; this view only says which sources an Engine names.
#[derive(Debug, Clone, Serialize)]
pub struct EngineSourceView {
    pub source: String,
    pub default: bool,
    /// The effective base URL: this source's built-in origin, or the
    /// manifest's `base_url` if it uses another host for this Engine.
    pub base_url: String,
    /// `null` when the source publishes this Engine's Models under the
    /// same id as Hugging Face does.
    pub name_pattern: Option<String>,
}

/// At-a-glance abilities for the Catalog card.
#[derive(Debug, Clone, Serialize)]
pub struct FeaturesView {
    pub multi_device: bool,
    pub split_modes: Vec<NamedRef>,
    pub designed_offload: bool,
    pub vision: bool,
    pub speculative_methods: Vec<NamedRef>,
    pub model_formats: Vec<ModelFormat>,
    pub paired_models: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct NamedRef {
    pub id: String,
    pub name: String,
}

/// `GET /api/engines/{id}`: the summary plus the manifest sections other
/// screens need (absent for an unavailable Engine).
#[derive(Debug, Clone, Serialize)]
pub struct EngineDetail {
    #[serde(flatten)]
    pub summary: EngineSummary,
    #[serde(flatten)]
    pub sections: Option<DetailSections>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DetailSections {
    pub launch: LaunchView,
    pub settings: Vec<Setting>,
    pub speculative_methods: Vec<SpeculativeMethod>,
    pub multi_device: MultiDevice,
    pub designed_offload: DesignedOffload,
    pub vision: Vision,
    pub models: ModelFormats,
    pub paired_models: Vec<PairedModel>,
    /// (engine-catalog-freshness 03) The manifest's `[[model_searches]]`.
    pub model_searches: Vec<ModelSearch>,
    /// (EC-01) The `[sources]` entries, as the manifest writes them.
    pub sources: Vec<ModelSourceSpec>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LaunchView {
    pub api: EngineApi,
    pub port: u16,
    pub health_path: String,
}

impl EngineSummary {
    pub fn new(e: &CatalogEntry, installs: &dyn BuildInstalls) -> Self {
        match &e.status {
            EntryStatus::Available(m) => {
                let builds: Vec<BuildView> = m
                    .builds
                    .iter()
                    .map(|b| (b, installs.build_install(&e.id, &b.id)))
                    .map(|(b, install)| BuildView {
                        id: b.id.clone(),
                        name: b.name.clone(),
                        version: b.version.clone(),
                        gpu_stack: b.gpu_stack,
                        gpu_architectures: installs.build_architectures(&m.engine.id, b),
                        support_level: b.support_level.unwrap_or(m.engine.support_level),
                        source: match (&b.image, &b.install) {
                            (Some(img), _) => BuildSourceView::Image {
                                image: img.reference.clone(),
                                digest: img.digest.clone(),
                                download_bytes: img.download_bytes,
                            },
                            (None, Some(inst)) => BuildSourceView::InstallSteps {
                                base_image: inst.base_image.reference.clone(),
                                steps: inst.steps.len(),
                            },
                            (None, None) => unreachable!("validated: a Build has a source"),
                        },
                        installed: install.is_installed(),
                        install,
                    })
                    .collect();
                EngineSummary {
                    id: e.id.clone(),
                    name: m.engine.name.clone(),
                    description: Some(m.engine.description.clone()),
                    homepage: Some(m.engine.homepage.clone()),
                    support_level: Some(m.engine.support_level),
                    available: true,
                    problems: vec![],
                    installed: builds.iter().any(|b| b.installed),
                    disk_bytes: builds.iter().filter_map(|b| b.install.disk_bytes).sum(),
                    manifest_file: e.file_name.clone(),
                    model_source_names: m
                        .sources
                        .iter()
                        .map(|s| s.source.as_str().to_string())
                        .collect(),
                    sources: m
                        .sources
                        .iter()
                        .map(|s| EngineSourceView {
                            source: s.source.as_str().to_string(),
                            default: s.default,
                            base_url: s
                                .base_url
                                .clone()
                                .unwrap_or_else(|| s.source.built_in_base_url().to_string()),
                            name_pattern: s.name_pattern.clone(),
                        })
                        .collect(),
                    upstream_check: installs.upstream_check(&e.id),
                    model_searches: m.model_searches.clone(),
                    builds,
                    features: Some(FeaturesView {
                        multi_device: m.multi_device.supported,
                        split_modes: named(
                            m.multi_device.split_modes.iter().map(|s| (&s.id, &s.name)),
                        ),
                        designed_offload: m.designed_offload.enabled,
                        // A Vision Projector, or Paired Models that read
                        // pictures with their own files (28).
                        vision: m.vision.supported || m.paired_models.iter().any(|p| p.vision),
                        speculative_methods: named(
                            m.speculative_methods.iter().map(|s| (&s.id, &s.name)),
                        ),
                        model_formats: m.models.formats.clone(),
                        paired_models: m.paired_models.len(),
                    }),
                }
            }
            EntryStatus::Unavailable(u) => EngineSummary {
                id: e.id.clone(),
                name: u.name.clone().unwrap_or_else(|| e.id.clone()),
                description: u.description.clone(),
                homepage: None,
                support_level: None,
                available: false,
                problems: u.problems.clone(),
                installed: false,
                disk_bytes: 0,
                manifest_file: e.file_name.clone(),
                model_source_names: vec![],
                sources: vec![],
                builds: vec![],
                features: None,
                upstream_check: None,
                model_searches: vec![],
            },
        }
    }
}

impl EngineDetail {
    pub fn new(e: &CatalogEntry, installs: &dyn BuildInstalls) -> Self {
        let sections = match &e.status {
            EntryStatus::Available(m) => Some(DetailSections {
                launch: LaunchView {
                    api: m.launch.api,
                    port: m.launch.port,
                    health_path: m.launch.health.path.clone(),
                },
                settings: m.settings.clone(),
                speculative_methods: m.speculative_methods.clone(),
                multi_device: m.multi_device.clone(),
                designed_offload: m.designed_offload.clone(),
                vision: m.vision.clone(),
                models: m.models.clone(),
                paired_models: m.paired_models.clone(),
                model_searches: m.model_searches.clone(),
                sources: m.sources.clone(),
            }),
            EntryStatus::Unavailable(_) => None,
        };
        EngineDetail {
            summary: EngineSummary::new(e, installs),
            sections,
        }
    }
}

fn named<'a>(it: impl Iterator<Item = (&'a String, &'a String)>) -> Vec<NamedRef> {
    it.map(|(id, name)| NamedRef {
        id: id.clone(),
        name: name.clone(),
    })
    .collect()
}

/// `POST /api/setting-options` (38): how one of the Engine's settings stands
/// for a draft Launch Profile — the value it takes from the Model, whether it
/// applies to the Model Family the Profile runs, and which enum options do.
/// `catalog/launch.rs::setting_states` renders it; this is the route's shape
/// (`docs/dev/ARCHITECTURE.md`, "Adding a route group", step 4: response types
/// are small `Serialize` view structs like `devices::view::HostView`, not the
/// module's internal types). Field names and `skip_serializing_if` rules mirror
/// the rendered state 1:1, so the wire format — and the UI's field names —
/// are unchanged.
#[derive(Debug, Clone, Serialize)]
pub struct SettingOptionView {
    pub id: String,
    /// What it takes unless the user picks: the Model's (`from_model`), or
    /// the manifest's default.
    pub default: Value,
    pub from_model: bool,
    pub engine_decides: bool,
    /// (45) The range this draft's Model Family allows, for the editor's
    /// control; absent on toggles and enums.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<Value>,
    pub applies: bool,
    /// Why not, when it doesn't apply.
    pub reason: Option<String>,
    /// Why the value the launch uses conflicts with another setting or
    /// speculative method (38), if so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
    /// Enum settings: each option's standing, in manifest order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<SettingOptionValueView>,
}

/// One enum option's standing inside a [`SettingOptionView`].
#[derive(Debug, Clone, Serialize)]
pub struct SettingOptionValueView {
    pub value: String,
    pub applies: bool,
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
}

/// `POST /api/setting-options` (EC-08): one Split Mode's standing — the row
/// carries the Engine's reason when choosing it activates both sides of a
/// declared conflict against the settings the launch would use.
#[derive(Debug, Clone, Serialize)]
pub struct SplitModeOptionView {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
}

impl From<&SettingState> for SettingOptionView {
    fn from(s: &SettingState) -> Self {
        Self {
            id: s.id.clone(),
            default: s.default.clone(),
            from_model: s.from_model,
            engine_decides: s.engine_decides,
            min: s.min.clone(),
            max: s.max.clone(),
            applies: s.applies,
            reason: s.reason.clone(),
            conflict: s.conflict.clone(),
            options: s.options.iter().map(SettingOptionValueView::from).collect(),
        }
    }
}

impl From<&OptionState> for SettingOptionValueView {
    fn from(o: &OptionState) -> Self {
        Self {
            value: o.value.clone(),
            applies: o.applies,
            reason: o.reason.clone(),
            conflict: o.conflict.clone(),
        }
    }
}

impl From<&SplitModeState> for SplitModeOptionView {
    fn from(s: &SplitModeState) -> Self {
        Self {
            id: s.id.clone(),
            name: s.name.clone(),
            conflict: s.conflict.clone(),
        }
    }
}
