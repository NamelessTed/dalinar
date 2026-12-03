//! Compatibility Resolver (08): what an Engine can run, and what can run a
//! Model, answered from the Engine Manifest schema alone. No Engine name
//! appears in this module: formats, architectures, Paired Models, Build
//! GPU lists and Support Levels are all manifest data, so a new Engine
//! needs no code here (ADR-0002).
//!
//! Three directions, one endpoint (`POST /api/compatibility`):
//! - Engine → its Paired Models and compatible Library Models.
//! - Model → every Engine in the Catalog, with its Builds (installed and
//!   available), greyed out with reasons when they can't run it.
//! - Model Family → every Engine that can run some Model in the Family.
//!
//! An unverified Model is `uncertain`, never blocked. Every pairing carries
//! its Support Level. Incompatible options are returned with a
//! human-readable reason, never hidden.

pub mod speculative;
pub mod view;
pub mod vision;

use std::sync::Arc;

use crate::catalog::Catalog;
use crate::devices::HostSnapshot;
use crate::installer::Installer;
use crate::library::{Format, Library};

use view::*;

/// Why the resolver refused to answer.
#[derive(Debug)]
pub enum CompatError {
    /// The Engine, Model or Family does not exist (404).
    NotFound(&'static str, String),
    /// The request can't be answered (422): invalid choice, unavailable
    /// Engine.
    Unprocessable(&'static str, String),
    /// The Host could not be read.
    Probe(String),
}

#[derive(Clone)]
pub struct Compatibility {
    catalog: Arc<Catalog>,
    installer: Installer,
    library: Library,
}

impl Compatibility {
    pub fn new(catalog: Arc<Catalog>, installer: Installer, library: Library) -> Self {
        Self {
            catalog,
            installer,
            library,
        }
    }

    /// Answer one compatibility question. Exactly one of the three ids.
    pub fn reply(
        &self,
        req: &CompatRequest,
        host: &HostSnapshot,
    ) -> Result<CompatibilityReply, CompatError> {
        let chosen = [
            req.engine_id.as_deref(),
            req.model_id.as_deref(),
            req.family_id.as_deref(),
        ]
        .into_iter()
        .filter_map(|id| id.filter(|s| !s.is_empty()))
        .count();
        if chosen != 1 {
            return Err(CompatError::Unprocessable(
                "invalid_choice",
                "give exactly one of engine_id, model_id, family_id".into(),
            ));
        }
        if let Some(id) = req.engine_id.as_deref() {
            return self.engine_view(id, host);
        }
        if let Some(id) = req.model_id.as_deref() {
            return self.model_view(id, host);
        }
        self.family_view(req.family_id.as_deref().unwrap(), host)
    }

    /// Engine direction: the Engine's Paired Models, then the Library
    /// Models it can run.
    fn engine_view(
        &self,
        id: &str,
        host: &HostSnapshot,
    ) -> Result<CompatibilityReply, CompatError> {
        let m = self.available_manifest(id)?;
        let builds: Vec<BuildOption> = m
            .builds
            .iter()
            .map(|b| {
                let (status, reason) = self.build_status(&m, b, host);
                BuildOption {
                    id: b.id.clone(),
                    name: b.name.clone(),
                    version: b.version.clone(),
                    support_level: b.support_level.unwrap_or(m.engine.support_level),
                    installed: self.installer.installed(&m.engine.id, &b.id).is_some(),
                    status,
                    reason,
                }
            })
            .collect();
        // A Paired Model limited to some Builds runs only if one of them
        // runs on this Host (SPEC-A-4).
        let paired_status = |p: &crate::catalog::manifest::PairedModel| {
            if p.builds.is_empty()
                || builds
                    .iter()
                    .any(|b| p.builds.contains(&b.id) && b.status == Status::Compatible)
            {
                return (Status::Compatible, None);
            }
            let names: Vec<&str> = builds
                .iter()
                .filter(|b| p.builds.contains(&b.id))
                .map(|b| b.name.as_str())
                .collect();
            (
                Status::Incompatible,
                Some(format!(
                    "{} needs the {} Build of {}, which doesn't run on any Device on this Host",
                    p.name,
                    names.join(" or "),
                    m.engine.name
                )),
            )
        };
        let library = self.library.models();
        let in_library = |paired_model_id: &str, drafter_id: Option<&str>| {
            library
                .iter()
                .find(|s| {
                    s.record.paired.as_ref().is_some_and(|r| {
                        r.engine_id == m.engine.id
                            && r.paired_model_id == paired_model_id
                            && r.drafter_id.as_deref() == drafter_id
                    })
                })
                .map(|s| s.record.id.clone())
        };
        let mut models: Vec<ModelOption> = m
            .paired_models
            .iter()
            .map(|p| {
                let model_id = in_library(&p.id, None);
                let (status, reason) = paired_status(p);
                ModelOption {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    family: p.family.clone(),
                    format: p.format,
                    kind: ModelKind::Paired,
                    status,
                    support_level: p.support_level,
                    reason,
                    builds: p.builds.clone(),
                    installed: model_id.is_some(),
                    model_id,
                    drafters: p
                        .drafters
                        .iter()
                        .map(|d| {
                            let model_id = in_library(&p.id, Some(&d.id));
                            PairedDrafter {
                                id: d.id.clone(),
                                name: d.name.clone(),
                                speculative_method: d.speculative_method.clone(),
                                installed: model_id.is_some(),
                                model_id,
                            }
                        })
                        .collect(),
                    get: Some(match p.conversion {
                        Some(crate::catalog::manifest::Conversion::Convert { .. }) => "convert",
                        _ => "download",
                    }),
                }
            })
            .collect();
        for sm in &library {
            let r = &sm.record;
            let (status, reason) = self.model_status(&m, r);
            models.push(ModelOption {
                id: r.id.clone(),
                name: r.name.clone(),
                family: r.family.id.clone(),
                format: r.format,
                kind: ModelKind::Library,
                status,
                support_level: support_level_of(&m, r),
                reason,
                builds: vec![],
                installed: true,
                model_id: None,
                drafters: vec![],
                get: None,
            });
        }
        let library_note = library_note(&m, &library, &models);
        Ok(CompatibilityReply {
            library_note,
            direction: Direction::Engine,
            engine: Some(EngineSide {
                id: m.engine.id.clone(),
                name: m.engine.name.clone(),
                support_level: m.engine.support_level,
                builds,
            }),
            model: None,
            family: None,
            models,
            engines: vec![],
        })
    }

    /// Family direction: every Engine in the Catalog, each naming the
    /// Models in the Family it can run; Engines that can't run any of
    /// them are greyed out with a reason, not hidden.
    fn family_view(
        &self,
        id: &str,
        host: &HostSnapshot,
    ) -> Result<CompatibilityReply, CompatError> {
        let models: Vec<crate::library::StoredModel> = self
            .library
            .models()
            .into_iter()
            .filter(|m| m.record.family.id == id)
            .collect();
        if models.is_empty() {
            return Err(CompatError::NotFound(
                "family_not_found",
                format!("No Model Family `{id}` in the Model Library"),
            ));
        }
        let engines: Vec<EngineOption> = self
            .catalog
            .engines()
            .iter()
            .map(|e| self.family_engine(e, &models, host))
            .collect();
        Ok(CompatibilityReply {
            library_note: None,
            direction: Direction::Family,
            engine: None,
            model: None,
            family: Some(FamilySide {
                id: id.to_owned(),
                name: models[0].record.family.name.clone(),
                models: models
                    .iter()
                    .map(|m| FamilyModelBrief {
                        id: m.record.id.clone(),
                        name: m.record.name.clone(),
                        format: m.record.format,
                        verified: m.record.verified,
                    })
                    .collect(),
            }),
            models: vec![],
            engines,
        })
    }

    /// One Engine, from the Family's side: the Models it can run.
    fn family_engine(
        &self,
        e: &crate::catalog::CatalogEntry,
        models: &[crate::library::StoredModel],
        host: &HostSnapshot,
    ) -> EngineOption {
        let Some(m) = self.catalog.manifest(&e.id).cloned() else {
            return EngineOption {
                id: e.id.clone(),
                name: e.id.clone(),
                support_level: None,
                status: Status::Incompatible,
                reason: Some(format!(
                    "Engine `{}` is unavailable: its manifest is invalid",
                    e.id
                )),
                available: false,
                builds: vec![],
                models: vec![],
            };
        };
        let runnable: Vec<String> = models
            .iter()
            .filter(|sm| self.model_status(&m, &sm.record).0 != Status::Incompatible)
            .map(|sm| sm.record.id.clone())
            .collect();
        if runnable.is_empty() {
            let (_, reason) = self.model_status(&m, &models[0].record);
            return EngineOption {
                id: m.engine.id.clone(),
                name: m.engine.name.clone(),
                support_level: Some(m.engine.support_level),
                status: Status::Incompatible,
                reason,
                available: true,
                builds: vec![],
                models: vec![],
            };
        }
        let builds: Vec<BuildOption> = m
            .builds
            .iter()
            .map(|b| BuildOption {
                id: b.id.clone(),
                name: b.name.clone(),
                version: b.version.clone(),
                support_level: b.support_level.unwrap_or(m.engine.support_level),
                installed: self.installer.installed(&m.engine.id, &b.id).is_some(),
                status: self.build_status(&m, b, host).0,
                reason: self.build_status(&m, b, host).1,
            })
            .collect();
        let (status, reason) = if builds.iter().any(|b| b.status == Status::Compatible) {
            (Status::Compatible, None)
        } else {
            (
                Status::Incompatible,
                Some(format!(
                    "No {} Build runs on any Device on this Host",
                    m.engine.name
                )),
            )
        };
        EngineOption {
            id: m.engine.id.clone(),
            name: m.engine.name.clone(),
            support_level: Some(m.engine.support_level),
            status,
            reason,
            available: true,
            builds,
            models: runnable,
        }
    }

    /// How a Library Model stands against an Engine's `[models]` rules:
    /// the format the Engine reads, then the architecture, then the
    /// Model's verified state.
    fn model_status(
        &self,
        m: &crate::catalog::EngineManifest,
        r: &crate::library::ModelRecord,
    ) -> (Status, Option<String>) {
        model_status(m, r)
    }

    /// Model direction: every Engine in the Catalog, in Catalog order,
    /// each with its Builds (installed and available).
    fn model_view(&self, id: &str, host: &HostSnapshot) -> Result<CompatibilityReply, CompatError> {
        let r = self.library.model(id).ok_or_else(|| {
            CompatError::NotFound(
                "model_not_found",
                format!("No Model `{id}` in the Model Library"),
            )
        })?;
        let engines = self
            .catalog
            .engines()
            .iter()
            .map(|e| self.engine_option(e, &r.record, host))
            .collect();
        Ok(CompatibilityReply {
            library_note: None,
            direction: Direction::Model,
            engine: None,
            model: Some(ModelSide {
                id: r.record.id.clone(),
                name: r.record.name.clone(),
                family_id: r.record.family.id.clone(),
                family_name: r.record.family.name.clone(),
                format: r.record.format,
                verified: r.record.verified,
            }),
            family: None,
            models: vec![],
            engines,
        })
    }

    /// One Engine, from the Model's side.
    fn engine_option(
        &self,
        e: &crate::catalog::CatalogEntry,
        r: &crate::library::ModelRecord,
        host: &HostSnapshot,
    ) -> EngineOption {
        let Some(m) = self.catalog.manifest(&e.id).cloned() else {
            return EngineOption {
                id: e.id.clone(),
                name: e.id.clone(),
                support_level: None,
                status: Status::Incompatible,
                reason: Some(format!(
                    "Engine `{}` is unavailable: its manifest is invalid",
                    e.id
                )),
                available: false,
                builds: vec![],
                models: vec![],
            };
        };
        let (model_status, model_reason) = self.model_status(&m, r);
        let builds: Vec<BuildOption> = m
            .builds
            .iter()
            .map(|b| {
                let (status, reason) = worse(
                    (model_status, model_reason.clone()),
                    self.build_status(&m, b, host),
                );
                BuildOption {
                    id: b.id.clone(),
                    name: b.name.clone(),
                    version: b.version.clone(),
                    support_level: b.support_level.unwrap_or(m.engine.support_level),
                    installed: self.installer.installed(&m.engine.id, &b.id).is_some(),
                    status,
                    reason,
                }
            })
            .collect();
        // The best Build stands for the Engine; an Incompatible Model
        // reason still wins (SPEC-A-4: incompatible > uncertain).
        let (status, reason) = if model_status == Status::Incompatible
            || builds.iter().any(|b| b.status != Status::Incompatible)
        {
            (model_status, model_reason)
        } else {
            (
                Status::Incompatible,
                Some(format!(
                    "No {} Build runs on any Device on this Host",
                    m.engine.name
                )),
            )
        };
        EngineOption {
            id: m.engine.id.clone(),
            name: m.engine.name.clone(),
            support_level: Some(support_level_of(&m, r)),
            status,
            reason,
            available: true,
            builds,
            models: vec![],
        }
    }

    /// Why a Build that declares `device_counts` can't be installed on this
    /// Host (ticket 02): the same reason the Compatibility answer gives. `None`
    /// when it runs here, when it declares no `device_counts` (those Builds
    /// install on any Host, as before; only the Compatibility answer says where
    /// they run), or when the Engine or Build is unknown (the installer names
    /// those).
    pub fn build_refusal(
        &self,
        engine_id: &str,
        build_id: &str,
        host: &HostSnapshot,
    ) -> Option<String> {
        let m = self.catalog.manifest(engine_id)?;
        let b = m.builds.iter().find(|b| b.id == build_id)?;
        if b.device_counts.is_empty() {
            return None;
        }
        match self.build_status(m, b, host) {
            (Status::Incompatible, reason) => reason,
            _ => None,
        }
    }

    /// Whether one Build runs on some Device of this Host.
    /// (Used for every direction, so a Build that can't run is never shown
    /// as compatible or merely uncertain.)
    fn build_status(
        &self,
        m: &crate::catalog::EngineManifest,
        b: &crate::catalog::manifest::Build,
        host: &HostSnapshot,
    ) -> (Status, Option<String>) {
        if b.gpu_architectures.iter().any(|a| a == "any") {
            return (Status::Compatible, None);
        }
        let b = &self.installer.effective_build(&m.engine.id, b);
        let running = host
            .devices
            .iter()
            .filter(|d| {
                d.architecture
                    .as_deref()
                    .is_some_and(|a| crate::placement::runs_on(&b.gpu_architectures, a))
            })
            .count() as u32;
        let fits =
            running > 0 && (b.device_counts.is_empty() || b.device_counts.contains(&running));
        if fits {
            (Status::Compatible, None)
        } else if running > 0 && !b.device_counts.is_empty() {
            let counts = b
                .device_counts
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(" or ");
            (
                Status::Incompatible,
                Some(format!(
                    "{} {} needs {counts} Devices that run it ({}) on this Host; this Host has {running}",
                    m.engine.name,
                    b.name,
                    b.gpu_architectures.join(", ")
                )),
            )
        } else {
            (
                Status::Incompatible,
                Some(format!(
                    "{} {} doesn't run on any Device on this Host (needs {})",
                    m.engine.name,
                    b.name,
                    b.gpu_architectures.join(", ")
                )),
            )
        }
    }

    /// The speculative-decoding choice for a Model on an Engine (16).
    pub fn speculative_options(
        &self,
        engine_id: &str,
        build_id: Option<&str>,
        model_id: &str,
    ) -> Result<speculative::SpeculativeOptions, CompatError> {
        let m = self.available_manifest(engine_id)?;
        if let Some(b) = build_id
            && !m.builds.iter().any(|x| x.id == b)
        {
            return Err(CompatError::NotFound(
                "build_not_found",
                format!("{} has no Build `{b}`", m.engine.name),
            ));
        }
        let library = self.library.models();
        let model = library
            .iter()
            .find(|s| s.record.id == model_id)
            .ok_or_else(|| {
                CompatError::NotFound(
                    "model_not_found",
                    format!("No Model `{model_id}` in the Model Library"),
                )
            })?;
        Ok(speculative::options(&m, build_id, model, &library))
    }

    /// The "read pictures" toggle for a Model on an Engine (17).
    pub fn vision_options(
        &self,
        engine_id: &str,
        build_id: Option<&str>,
        model_id: &str,
    ) -> Result<vision::VisionOptions, CompatError> {
        let m = self.available_manifest(engine_id)?;
        if let Some(b) = build_id
            && !m.builds.iter().any(|x| x.id == b)
        {
            return Err(CompatError::NotFound(
                "build_not_found",
                format!("{} has no Build `{b}`", m.engine.name),
            ));
        }
        let library = self.library.models();
        let model = library
            .iter()
            .find(|s| s.record.id == model_id)
            .ok_or_else(|| {
                CompatError::NotFound(
                    "model_not_found",
                    format!("No Model `{model_id}` in the Model Library"),
                )
            })?;
        Ok(vision::options(&m, &model.record))
    }

    /// The manifest of an existing, available Engine.
    fn available_manifest(
        &self,
        id: &str,
    ) -> Result<Arc<crate::catalog::EngineManifest>, CompatError> {
        self.catalog.engine(id).ok_or_else(|| {
            CompatError::NotFound(
                "engine_not_found",
                format!("No Engine `{id}` in the Engine Catalog"),
            )
        })?;
        self.catalog.manifest(id).cloned().ok_or_else(|| {
            CompatError::Unprocessable(
                "engine_unavailable",
                format!("Engine `{id}` is unavailable: its manifest is invalid"),
            )
        })
    }
}

/// How a Library Model stands against an Engine's `[models]` rules: the
/// format the Engine reads, then the architecture, then the Model's
/// verified state. The resolver and Launch Profile saving both ask this, so
/// they can't disagree (SPEC-A-3).
pub fn model_status(
    m: &crate::catalog::EngineManifest,
    r: &crate::library::ModelRecord,
) -> (Status, Option<String>) {
    // A Drafter only proposes tokens for its Family's Models (16): it is
    // chosen in the Drafter picker, never run as the Model. The one question
    // is [`ModelRecord::is_draft_only`] (42): the drafts-for metadata, or —
    // when that metadata is missing — a draft-only GGUF architecture.
    if r.is_draft_only() {
        let reason = match &r.drafter {
            Some(of) => format!(
                "{} is a Drafter for {}: choose it in the Drafter picker of a Profile \
                 that runs a {} Model",
                r.name, of.family.name, of.family.name
            ),
            None => match &r.architecture {
                Some(a) => format!(
                    "{} is a Drafter: its GGUF architecture {} states a draft-only Model, \
                     never one to run: choose it in the Drafter picker of a Profile \
                     that runs a {} Model",
                    r.name, a, r.family.name
                ),
                // Only reachable when the metadata is set, so the
                // architecture branch above held; kept honest anyway.
                None => format!(
                    "{} is a Drafter, never a Model to run: choose it in the Drafter \
                     picker of a Profile that runs a {} Model",
                    r.name, r.family.name
                ),
            },
        };
        return (Status::Incompatible, Some(reason));
    }
    let format = r.format;
    if !m.models.formats.contains(&format) {
        return (
            Status::Incompatible,
            Some(format!(
                "{} can't run {}: it reads {} Models",
                m.engine.name,
                r.name,
                m.models
                    .formats
                    .iter()
                    .map(|f| format!("{f:?}").to_uppercase())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        );
    }
    if !m.models.architectures.is_empty() {
        match &r.architecture {
            Some(a) if !m.models.architectures.contains(a) => {
                return (
                    Status::Incompatible,
                    Some(format!(
                        "{} accepts Models of architecture {}; {} is {}",
                        m.engine.name,
                        m.models.architectures.join(", "),
                        r.name,
                        a
                    )),
                );
            }
            None => {
                return (
                    Status::Uncertain,
                    Some(
                        "This Model's architecture is unknown, so compatibility can't be confirmed"
                            .into(),
                    ),
                );
            }
            _ => {}
        }
    }
    if !r.verified {
        return (
            Status::Uncertain,
            Some("This Model's identity is unverified, so compatibility can't be confirmed".into()),
        );
    }
    (Status::Compatible, None)
}

/// Why no Library Model runs on this Engine, when none does: an empty
/// Library, no Model in a format the Engine reads, or each Model greyed out
/// for its own reason. Drafters don't count (they never run on their own).
fn library_note(
    m: &crate::catalog::EngineManifest,
    library: &[crate::library::StoredModel],
    models: &[ModelOption],
) -> Option<LibraryNote> {
    if models
        .iter()
        .any(|o| o.kind == ModelKind::Library && o.status != Status::Incompatible)
    {
        return None;
    }
    // Discover can download GGUF and safetensors Models; other formats
    // come from an Engine's own Paired Models.
    let discover_format = m
        .models
        .formats
        .iter()
        .copied()
        .find(|f| matches!(f, Format::Gguf | Format::Safetensors));
    let formats = m
        .models
        .formats
        .iter()
        .map(|f| format_name(*f))
        .collect::<Vec<_>>()
        .join(" or ");
    let runnable: Vec<_> = library
        .iter()
        .filter(|s| !s.record.is_draft_only())
        .collect();
    let (code, message) = if runnable.is_empty() {
        (
            "library_empty",
            format!(
                "{} needs {formats} Models; your Library has none yet",
                m.engine.name
            ),
        )
    } else if !runnable
        .iter()
        .any(|s| m.models.formats.contains(&s.record.format))
    {
        (
            "no_model_in_format",
            format!(
                "{} needs {formats} Models; your Library has none",
                m.engine.name
            ),
        )
    } else {
        (
            "none_compatible",
            format!(
                "None of your Library's Models runs on {}; each says why",
                m.engine.name
            ),
        )
    };
    Some(LibraryNote {
        code,
        message,
        discover_format,
    })
}

/// How a Model format is written for people.
fn format_name(f: Format) -> &'static str {
    match f {
        Format::Gguf => "GGUF",
        Format::Safetensors => "safetensors",
        Format::Rad => ".rad",
    }
}

/// The worse of two statuses with its reason: incompatible, then
/// uncertain, then compatible (SPEC-A-4).
fn worse(a: (Status, Option<String>), b: (Status, Option<String>)) -> (Status, Option<String>) {
    let rank = |s: Status| match s {
        Status::Incompatible => 2,
        Status::Uncertain => 1,
        Status::Compatible => 0,
    };
    if rank(b.0) > rank(a.0) { b } else { a }
}

/// A Library Model's Support Level with an Engine: its Paired Model's own
/// level when it was downloaded as one of this Engine's Paired Models
/// (an AMD-beta Model stays "beta", spec 52), else the Engine's.
fn support_level_of(
    m: &crate::catalog::EngineManifest,
    r: &crate::library::ModelRecord,
) -> crate::catalog::manifest::SupportLevel {
    r.paired
        .as_ref()
        .filter(|p| p.engine_id == m.engine.id)
        .and_then(|p| m.paired_models.iter().find(|pm| pm.id == p.paired_model_id))
        .map_or(m.engine.support_level, |pm| pm.support_level)
}
