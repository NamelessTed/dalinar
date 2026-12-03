//! The JSON shape of the Model Library as seen by API and streaming clients.
//!
//! Used by `GET /api/library` and the `library` topic, so both always agree.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{DrafterOf, Format, ModelFile, PairedRef, Provenance, StoredModel};
use crate::catalog::manifest::SpeculativeKind;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LibraryView {
    pub root: PathBuf,
    /// Disk used by every Model in the Library.
    pub disk_usage_bytes: u64,
    pub model_count: usize,
    /// Families by name, each with its Models by name.
    pub families: Vec<FamilyView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FamilyView {
    pub id: String,
    pub name: String,
    pub disk_usage_bytes: u64,
    pub models: Vec<ModelView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelView {
    pub id: String,
    pub name: String,
    pub family_id: String,
    pub format: Format,
    pub quantization: Option<String>,
    pub architecture: Option<String>,
    /// The Model's size (sum of its files).
    pub size_bytes: u64,
    /// What the Model's folder takes on disk.
    pub disk_usage_bytes: u64,
    /// Model folder relative to the Library root.
    pub path: PathBuf,
    pub files: Vec<ModelFile>,
    pub provenance: ProvenanceView,
    pub verified: bool,
    pub added_at: u64,
    /// A Drafter: the Family it drafts for and its Speculative Method kinds
    /// (`null` for an ordinary Model).
    pub drafter: Option<DrafterOf>,
    /// Speculative Methods the Model carries itself (e.g. `mtp`).
    pub built_in_speculative: Vec<SpeculativeKind>,
    /// The Engine Manifest's Paired Model this came from, if any.
    pub paired: Option<PairedRef>,
    /// Reads pictures with its own files (28).
    pub vision: bool,
    /// The Model's Vision Projector, downloaded with it (17).
    pub vision_projector: Option<ModelFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProvenanceView {
    /// `huggingface`, `sourced`, `url`, `imported` or `converted`
    pub source: &'static str,
    /// (EC-01) Which Model Source the Model's bytes came from: `huggingface`
    /// or the source a `sourced` download named. Absent when no Model Source
    /// was involved — an import copied local files, a `url` download fetched
    /// one direct URL, a conversion ran on this Host — so the UI never has
    /// to claim a source it wasn't told (14's honest-absence Provenance note).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_source: Option<String>,
    pub repo_id: String,
    pub revision: String,
    /// The repo's page, for people.
    pub url: String,
    /// The files' paths in the repo.
    pub paths: Vec<String>,
    /// (EC-01) For `sourced` Models: which Model Source it came from.
    /// Absent for every other shape, so existing shapes never changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_name: Option<String>,
    /// For imported Models: the folder they came from. Absent for
    /// downloaded Models, so their shape never changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl From<&Provenance> for ProvenanceView {
    fn from(p: &Provenance) -> Self {
        match p {
            Provenance::HuggingFace {
                repo_id,
                revision,
                paths,
            } => Self {
                source: "huggingface",
                model_source: Some("huggingface".to_string()),
                source_name: None,
                repo_id: repo_id.clone(),
                revision: revision.clone(),
                url: format!("https://huggingface.co/{repo_id}"),
                paths: paths.clone(),
                path: None,
            },
            Provenance::Sourced {
                source,
                repo_id,
                revision,
                paths,
            } => Self {
                source: "sourced",
                model_source: Some(source.clone()),
                source_name: Some(source.clone()),
                repo_id: repo_id.clone(),
                revision: revision.clone(),
                url: if let Some(name) = crate::model_source::SourceName::parse(source) {
                    format!("{}/{}", name.built_in_base_url(), repo_id,)
                } else {
                    String::new()
                },
                paths: paths.clone(),
                path: None,
            },
            Provenance::Url { url } => Self {
                source: "url",
                model_source: None,
                source_name: None,
                repo_id: String::new(),
                revision: String::new(),
                url: url.clone(),
                paths: Vec::new(),
                path: None,
            },
            Provenance::Imported { path } => Self {
                source: "imported",
                model_source: None,
                source_name: None,
                repo_id: String::new(),
                revision: String::new(),
                url: String::new(),
                paths: Vec::new(),
                path: Some(path.clone()),
            },
            // The checkpoint's repo, so "where from" still has a link.
            Provenance::Converted { from_repos, .. } => {
                let repo = from_repos.first().cloned().unwrap_or_default();
                Self {
                    source: "converted",
                    model_source: None,
                    source_name: None,
                    url: if repo.is_empty() {
                        String::new()
                    } else {
                        format!("https://huggingface.co/{repo}")
                    },
                    repo_id: repo,
                    revision: String::new(),
                    paths: Vec::new(),
                    path: None,
                }
            }
        }
    }
}

impl LibraryView {
    pub fn new(root: &Path, models: Vec<StoredModel>) -> Self {
        let mut families: Vec<FamilyView> = Vec::new();
        let model_count = models.len();
        for m in models {
            let r = m.record;
            let view = ModelView {
                id: r.id,
                name: r.name,
                family_id: r.family.id.clone(),
                format: r.format,
                quantization: r.quantization,
                architecture: r.architecture,
                size_bytes: r.size_bytes,
                disk_usage_bytes: m.disk_usage_bytes,
                path: m.path,
                files: r.files,
                provenance: ProvenanceView::from(&r.provenance),
                verified: r.verified,
                added_at: r.added_at,
                drafter: r.drafter,
                built_in_speculative: r.built_in_speculative,
                paired: r.paired,
                vision: r.vision,
                vision_projector: r.vision_projector,
            };
            match families.iter_mut().find(|f| f.id == r.family.id) {
                Some(f) => {
                    f.disk_usage_bytes += view.disk_usage_bytes;
                    f.models.push(view);
                }
                None => families.push(FamilyView {
                    id: r.family.id,
                    name: r.family.name,
                    disk_usage_bytes: view.disk_usage_bytes,
                    models: vec![view],
                }),
            }
        }
        families.sort_by_key(|f| (f.name.to_lowercase(), f.id.clone()));
        for f in &mut families {
            f.models.sort_by_key(|m| m.name.to_lowercase());
        }
        Self {
            root: root.to_owned(),
            disk_usage_bytes: families.iter().map(|f| f.disk_usage_bytes).sum(),
            model_count,
            families,
        }
    }
}
