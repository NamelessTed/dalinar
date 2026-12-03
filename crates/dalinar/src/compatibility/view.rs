//! JSON shapes of the Compatibility Resolver (08) for
//! `POST /api/compatibility`.
//!
//! One reply, three directions: an Engine answers with its model options
//! (`models`), a Model or Model Family answers with its engine options
//! (`engines`). Every option carries its `status` (compatible,
//! incompatible, uncertain) and, when not compatible, a human-readable
//! `reason`; every pairing carries its Support Level. Incompatible options
//! are returned, never hidden.

use serde::{Deserialize, Serialize};

use crate::catalog::manifest::{ModelFormat, SupportLevel};

/// The request: exactly one of the three ids.
#[derive(Debug, Clone, Deserialize)]
pub struct CompatRequest {
    pub engine_id: Option<String>,
    pub model_id: Option<String>,
    pub family_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Engine,
    Model,
    Family,
}

/// How a pairing stands. `uncertain` is for an unverified Model: not
/// blocked, just not confirmed (GLOSSARY).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Compatible,
    Incompatible,
    Uncertain,
}

/// Where a model option comes from: the Engine's own Paired Models, or the
/// Model Library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    Paired,
    Library,
}

/// The whole reply. Only the section for the chosen direction is filled.
#[derive(Debug, Clone, Serialize)]
pub struct CompatibilityReply {
    pub direction: Direction,
    /// The Engine the question was about (engine direction).
    pub engine: Option<EngineSide>,
    /// The Model the question was about (model direction).
    pub model: Option<ModelSide>,
    /// the Family the question was about (family direction).
    pub family: Option<FamilySide>,
    /// Engine direction: Paired Models and Library Models, in that order.
    pub models: Vec<ModelOption>,
    /// Model and family directions: every Engine in the Catalog, in
    /// Catalog order.
    pub engines: Vec<EngineOption>,
    /// Engine direction: why no Library Model runs on this Engine, when
    /// none does (33). `null` when some Library Model can run.
    pub library_note: Option<LibraryNote>,
}

/// Why an Engine runs none of the Library's Models, in one line, so the
/// Engine page and the Launch Profile editor can say it.
#[derive(Debug, Clone, Serialize)]
pub struct LibraryNote {
    /// `library_empty`, `no_model_in_format` (no Library Model is in a
    /// format the Engine reads) or `none_compatible` (some are, but each
    /// is greyed out with its own reason).
    pub code: &'static str,
    pub message: String,
    /// The format to search for in Discover (one Discover can download),
    /// or `null` when the Engine's Models come only from its Paired Models.
    pub discover_format: Option<ModelFormat>,
}

/// The Engine the engine direction answered about.
#[derive(Debug, Clone, Serialize)]
pub struct EngineSide {
    pub id: String,
    pub name: String,
    pub support_level: SupportLevel,
    pub builds: Vec<BuildOption>,
}

/// The Model the model direction answered about.
#[derive(Debug, Clone, Serialize)]
pub struct ModelSide {
    pub id: String,
    pub name: String,
    pub family_id: String,
    pub family_name: String,
    pub format: ModelFormat,
    pub verified: bool,
}

/// The Family the family direction answered about.
#[derive(Debug, Clone, Serialize)]
pub struct FamilySide {
    pub id: String,
    pub name: String,
    pub models: Vec<FamilyModelBrief>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FamilyModelBrief {
    pub id: String,
    pub name: String,
    pub format: ModelFormat,
    pub verified: bool,
}

/// One Engine–Model pairing, from the Engine's side.
#[derive(Debug, Clone, Serialize)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
    /// Model Family id (Paired Models carry their own family name).
    pub family: String,
    pub format: ModelFormat,
    pub kind: ModelKind,
    pub status: Status,
    pub support_level: SupportLevel,
    pub reason: Option<String>,
    /// Paired Models: the Builds they run on (empty = every Build).
    pub builds: Vec<String>,
    /// Library Models are in the Library; Paired Models are not until
    /// downloaded.
    pub installed: bool,
    /// Paired Models: the Library Model once downloaded (16).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Paired Models: their Drafters, each downloadable on its own (16).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drafters: Vec<PairedDrafter>,
    /// Paired Models: `download` (`POST /api/downloads`), or `convert`
    /// (`POST /api/conversions`: the checkpoint is downloaded and converted
    /// on this Host, 28).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub get: Option<&'static str>,
}

/// A Drafter the Engine Manifest pairs with a Paired Model (16).
#[derive(Debug, Clone, Serialize)]
pub struct PairedDrafter {
    pub id: String,
    pub name: String,
    /// The Speculative Method (id) it is for.
    pub speculative_method: Option<String>,
    pub installed: bool,
    pub model_id: Option<String>,
}

/// One Engine, from the Model's side. `models` (family direction) lists the
/// Family's Model ids this Engine can run.
#[derive(Debug, Clone, Serialize)]
pub struct EngineOption {
    pub id: String,
    pub name: String,
    /// `null` for an unavailable Engine.
    pub support_level: Option<SupportLevel>,
    pub status: Status,
    pub reason: Option<String>,
    /// False when the manifest is invalid; the Engine is still returned,
    /// greyed out with the reason.
    pub available: bool,
    pub builds: Vec<BuildOption>,
    pub models: Vec<String>,
}

/// One Engine Build, with its install state and whether it runs on this
/// Host's Devices.
#[derive(Debug, Clone, Serialize)]
pub struct BuildOption {
    pub id: String,
    pub name: String,
    pub version: String,
    pub support_level: SupportLevel,
    pub installed: bool,
    pub status: Status,
    pub reason: Option<String>,
}
