//! Catalog module: the Engine Catalog.
//!
//! Loads the Engine Manifests bundled with Dalinar (`crates/dalinar/engines/`,
//! embedded into the binary) once at startup and validates each against the
//! manifest schema. An invalid manifest never stops the service: its Engine
//! stays in the Catalog, marked unavailable, with the validation problems as
//! the reason.
//!
//! Other modules ask the Catalog what Engines exist and read an available
//! Engine's manifest through [`Catalog::manifest`]. The control API uses the
//! view structs in [`view`].

pub mod launch;
pub mod manifest;
pub mod validate;
pub mod view;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use rust_embed::Embed;

pub use manifest::EngineManifest;
pub use validate::Problem;

/// The manifests bundled with this Dalinar (updated only with the app).
#[derive(Embed)]
#[folder = "engines/"]
struct Bundled;

/// One manifest file: its file name (`<engine-id>.toml`) and contents.
#[derive(Clone, PartialEq, Eq)]
pub struct ManifestFile {
    pub file_name: String,
    pub source: String,
}

impl ManifestFile {
    pub fn new(file_name: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            file_name: file_name.into(),
            source: source.into(),
        }
    }
}

impl fmt::Debug for ManifestFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ManifestFile({}, {} bytes)",
            self.file_name,
            self.source.len()
        )
    }
}

/// The bundled Engine Manifests, ordered by file name.
pub fn bundled_manifests() -> Vec<ManifestFile> {
    let mut names: Vec<_> = Bundled::iter().filter(|n| n.ends_with(".toml")).collect();
    names.sort();
    names
        .into_iter()
        .filter_map(|name| {
            let file = Bundled::get(&name)?;
            // A non-UTF-8 file still becomes an (invalid) entry.
            let source = String::from_utf8(file.data.into_owned())
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
            Some(ManifestFile::new(name.to_string(), source))
        })
        .collect()
}

/// One Engine in the Catalog.
#[derive(Debug, Clone)]
pub struct CatalogEntry {
    pub id: String,
    pub file_name: String,
    pub status: EntryStatus,
}

#[derive(Debug, Clone)]
pub enum EntryStatus {
    Available(Arc<EngineManifest>),
    /// The manifest failed to load or validate.
    Unavailable(Unavailable),
}

/// What could still be read from an invalid manifest, plus why it failed.
#[derive(Debug, Clone)]
pub struct Unavailable {
    pub name: Option<String>,
    pub description: Option<String>,
    pub problems: Vec<Problem>,
}

#[derive(Debug, Default)]
pub struct Catalog {
    entries: Vec<CatalogEntry>,
}

impl Catalog {
    /// Load and validate every manifest. Never fails: invalid manifests
    /// become unavailable entries (and are logged).
    pub fn load(files: &[ManifestFile]) -> Self {
        let mut entries: Vec<CatalogEntry> = Vec::new();
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        for file in files {
            let mut entry = load_one(file);
            if let Some(other) = seen.get(&entry.id) {
                let problem = Problem::new(
                    "engine.id",
                    format!("engine id `{}` is already used by {other}", entry.id),
                );
                entry.status = EntryStatus::Unavailable(match entry.status {
                    EntryStatus::Unavailable(mut u) => {
                        u.problems.push(problem);
                        u
                    }
                    EntryStatus::Available(m) => Unavailable {
                        name: Some(m.engine.name.clone()),
                        description: Some(m.engine.description.clone()),
                        problems: vec![problem],
                    },
                });
            } else {
                seen.insert(entry.id.clone(), entry.file_name.clone());
            }
            if let EntryStatus::Unavailable(u) = &entry.status {
                let reasons: Vec<String> = u.problems.iter().map(problem_text).collect();
                tracing::warn!(
                    "Engine Manifest {} is invalid; Engine `{}` is unavailable: {}",
                    entry.file_name,
                    entry.id,
                    reasons.join("; ")
                );
            }
            entries.push(entry);
        }
        Self { entries }
    }

    /// Every Engine, available or not, in manifest file order.
    pub fn engines(&self) -> &[CatalogEntry] {
        &self.entries
    }

    pub fn engine(&self, id: &str) -> Option<&CatalogEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// The manifest of an *available* Engine.
    pub fn manifest(&self, id: &str) -> Option<&Arc<EngineManifest>> {
        match &self.engine(id)?.status {
            EntryStatus::Available(m) => Some(m),
            EntryStatus::Unavailable(_) => None,
        }
    }
}

fn problem_text(p: &Problem) -> String {
    if p.path.is_empty() {
        p.message.clone()
    } else {
        format!("{}: {}", p.path, p.message)
    }
}

fn load_one(file: &ManifestFile) -> CatalogEntry {
    let stem = file.file_name.strip_suffix(".toml");
    let fallback_id = stem.unwrap_or(&file.file_name).to_owned();
    let unavailable = |id: String, name, description, problems| CatalogEntry {
        id,
        file_name: file.file_name.clone(),
        status: EntryStatus::Unavailable(Unavailable {
            name,
            description,
            problems,
        }),
    };

    // First the plain TOML, to name the Engine even if the schema fails.
    let table: toml::Table = match toml::from_str(&file.source) {
        Ok(t) => t,
        Err(e) => {
            let problem = Problem::new("", toml_error_text(&file.source, &e));
            return unavailable(fallback_id, None, None, vec![problem]);
        }
    };
    let ident = |key: &str| {
        table
            .get("engine")
            .and_then(|e| e.get(key))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let id = ident("id")
        .filter(|id| validate::is_id(id))
        .unwrap_or(fallback_id);
    let (name, description) = (ident("name"), ident("description"));

    let Some(stem) = stem else {
        let problem = Problem::new("", "manifest files are named `<engine-id>.toml`");
        return unavailable(id, name, description, vec![problem]);
    };
    let manifest: EngineManifest = match toml::from_str(&file.source) {
        Ok(m) => m,
        Err(e) => {
            let problem = Problem::new("", toml_error_text(&file.source, &e));
            return unavailable(id, name, description, vec![problem]);
        }
    };
    let problems = validate::validate(&manifest, stem);
    if !problems.is_empty() {
        return unavailable(id, name, description, problems);
    }
    CatalogEntry {
        id,
        file_name: file.file_name.clone(),
        status: EntryStatus::Available(Arc::new(manifest)),
    }
}

/// `line L, column C: <message>` (one line, for the UI).
fn toml_error_text(source: &str, e: &toml::de::Error) -> String {
    let msg = e.message().trim().replace('\n', " ");
    match e.span() {
        Some(span) => {
            let before = &source[..span.start.min(source.len())];
            let line = before.matches('\n').count() + 1;
            let col = before.len() - before.rfind('\n').map_or(0, |i| i + 1) + 1;
            format!("line {line}, column {col}: {msg}")
        }
        None => msg,
    }
}
