//! Model Library module: the one folder on the Host where every Model lives.
//!
//! Layout under the Library root (chosen in Settings):
//!
//! ```text
//! <root>/<family id>/<model name>/        one directory per Model
//!     Qwen3.6-27B-Q4_K_M.gguf             the Model's files (all shards)
//!     .dalinar-model.json                 its metadata (a ModelRecord)
//! <root>/.dalinar-staging/<download id>/  downloads in progress (not Models)
//! <root>/.dalinar-converting/<conv id>/   conversions in progress (28)
//! ```
//!
//! e.g. `<root>/Qwen/Qwen3.6-27B/Qwen3.6-27B-Q4_K_M/`. A Model directory is
//! moved into place in one rename after its files are verified and its
//! metadata is written, so a half-written Model never appears. The metadata
//! travels with the files, so the Library is read straight from disk. Hidden
//! entries (`.` prefix) are never Models.

use std::path::{Path, PathBuf};

use crate::files::{sync_file, write_atomic};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::catalog::manifest::{KvShape, SpeculativeKind};
use crate::config::ServiceConfig;
use crate::events::EventBus;

pub mod gguf;
pub mod naming;
pub mod radfile;
pub mod view;

use view::LibraryView;

/// Event-bus topic carrying the current [`view::LibraryView`].
pub const LIBRARY_TOPIC: &str = "library";

const META_FILE: &str = ".dalinar-model.json";
const STAGING_DIR: &str = ".dalinar-staging";
const CONVERTING_DIR: &str = ".dalinar-converting";
const SETTINGS_FILE: &str = "settings.json";
/// Deepest a Model directory may be below the root (`owner/family/model`
/// is 3; one more level of slack).
const MAX_DEPTH: usize = 4;
/// How many numeric suffixes [`free_name`] tries before giving up. Real
/// use never comes close; the cap exists so a pathological pile-up of
/// same-named Models refuses cleanly instead of scanning forever.
const MAX_NAME_SUFFIX: u32 = 9999;

/// The first free `(id, dir)` for a new Model named `base_id`/`base_dir`
/// under `family_dir`: unsuffixed, then `-2`, `-3`, ... up to
/// [`MAX_NAME_SUFFIX`]. `None` when every one of those collides, either
/// with a directory already on disk or with an existing Model's id.
fn free_name(
    family_dir: &Path,
    base_dir: &str,
    base_id: &str,
    existing: &[StoredModel],
) -> Option<(String, PathBuf)> {
    (1..=MAX_NAME_SUFFIX)
        .map(|n| {
            let suffix = if n == 1 {
                String::new()
            } else {
                format!("-{n}")
            };
            (
                format!("{base_id}{suffix}"),
                family_dir.join(format!("{base_dir}{suffix}")),
            )
        })
        .find(|(id, dir)| !dir.exists() && !existing.iter().any(|m| &m.record.id == id))
}

/// A Model Family: every format and quantization of one underlying model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Family {
    /// e.g. `Qwen/Qwen3.6-27B` (the upstream repo of the original model).
    pub id: String,
    /// e.g. `Qwen3.6-27B`.
    pub name: String,
}

impl Family {
    pub fn from_id(id: &str) -> Self {
        let name = id.rsplit('/').next().unwrap_or(id);
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
        }
    }

    /// Whether a manifest's Family name (an id like `org/Model` or a bare
    /// name) is this Family's own id: the org agrees, normalized (case,
    /// punctuation and separators don't count, so the GGUF's
    /// `ukisai/Swift1.5-Qwen3.8-Flash-Next` is the catalog's
    /// `ukisai/Swift-1.5-Qwen3.8-Flash-Next`).
    fn is_id(&self, name: &str) -> bool {
        let n = normalized_name(name);
        !n.is_empty() && n == normalized_name(&self.id)
    }

    /// Whether a manifest's Family name means this Family *by name alone*:
    /// its id, or the bare Model name under any org (a re-upload). Name is
    /// weak evidence on its own — unrelated orgs publish same-named Models
    /// — so this is never the whole test where the manifest also states
    /// the Family's architectures: see [`Family::matches`] (41).
    pub fn is_named(&self, name: &str) -> bool {
        let n = normalized_name(name);
        if n.is_empty() {
            return false;
        }
        let own_name = normalized_name(&self.name);
        let model_part = normalized_name(name.rsplit('/').next().unwrap_or(name));
        self.is_id(name) || n == own_name || model_part == own_name
    }

    /// Whether this Family, holding a Model of stated architecture
    /// (GGUF header, or a `.rad` container header — 41, 49), is one of a
    /// manifest entry's `names` whose Families have `architectures` (41).
    ///
    /// Family identity is two-part: the normalized family name **and** the
    /// architecture. An entry's `names` match a Family of the same id
    /// outright (the org agrees). A bare-name match across orgs needs the
    /// architecture to agree too: a same-named Model of another
    /// architecture is a different model that happens to share a name, and
    /// it is **not** this Family — no family settings defaults, no
    /// Speculative Methods, no Designed Offload, just the generic
    /// defaults. An architecture Dalinar couldn't read can't agree either,
    /// so it doesn't match on the name alone.
    ///
    /// `architectures` empty means the manifest states none for these
    /// Families, so there is nothing to disagree with and the name decides.
    pub fn matches(
        &self,
        names: &[String],
        architectures: &[String],
        architecture: Option<&str>,
    ) -> bool {
        if names.iter().any(|n| self.is_id(n)) {
            return true;
        }
        if !names.iter().any(|n| self.is_named(n)) {
            return false;
        }
        if architectures.is_empty() {
            return true;
        }
        architecture.is_some_and(|a| architectures.iter().any(|x| x.eq_ignore_ascii_case(a)))
    }

    /// Whether two Families are the same one (see [`Family::is_named`]).
    pub fn same_as(&self, other: &Family) -> bool {
        self.is_named(&other.id) || other.is_named(&self.id)
    }
}

/// A Family name reduced to its letters and digits, lowercased.
fn normalized_name(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// A Model's format: the same enum Engine Manifests use (STD-5: one
/// definition, so a new format is added in one place).
pub use crate::catalog::manifest::ModelFormat as Format;

/// Where a Model came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source")]
pub enum Provenance {
    #[serde(rename = "huggingface")]
    HuggingFace {
        repo_id: String,
        /// The commit the files were downloaded from.
        revision: String,
        /// The files' paths in the repo, in shard order.
        paths: Vec<String>,
    },
    /// (EC-01, 59) A Model downloaded from a non-primary Model Source
    /// registration (tests use this to register a second adapter under
    /// another name); Hugging Face itself uses [`Provenance::HuggingFace`].
    /// Kept as a generic shape so an existing Library record (or a future
    /// adapter) still deserializes, even though nothing ships one today.
    #[serde(rename = "sourced")]
    Sourced {
        /// Source name the record was saved under.
        #[serde(rename = "from")]
        source: String,
        repo_id: String,
        revision: String,
        paths: Vec<String>,
    },
    #[serde(rename = "imported")]
    Imported {
        /// The folder the Model was imported from.
        path: String,
    },
    /// A direct URL or release asset an Engine Manifest names for a Paired
    /// Model or one of its Drafters (16).
    #[serde(rename = "url")]
    Url { url: String },
    /// Converted on this Host by an Engine's own converter (28), from
    /// these Library Models (the checkpoint first).
    #[serde(rename = "converted")]
    Converted {
        engine_id: String,
        from_model_ids: Vec<String>,
        /// The source checkpoints' repos, for people.
        from_repos: Vec<String>,
        recipe: Option<String>,
    },
}

/// A Model that came from an Engine Manifest's Paired Models (16): which
/// Engine named it, which Paired Model, and which of its Drafters (if it is
/// one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedRef {
    pub engine_id: String,
    pub paired_model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drafter_id: Option<String>,
}

/// The drafts-for relationship of a Drafter (16): a Model whose only role
/// is proposing tokens for Models of `family`, with these kinds of
/// Speculative Method.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrafterOf {
    pub family: Family,
    pub kinds: Vec<SpeculativeKind>,
}

/// One file of a Model in the Library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFile {
    /// File name inside the Model directory.
    pub name: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// A Model's metadata, stored next to its files as `.dalinar-model.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRecord {
    pub id: String,
    pub name: String,
    pub family: Family,
    pub format: Format,
    pub quantization: Option<String>,
    pub architecture: Option<String>,
    pub size_bytes: u64,
    pub files: Vec<ModelFile>,
    pub provenance: Provenance,
    /// Whether every file matched the source's published checksum.
    pub verified: bool,
    /// When the Model entered the Library (Unix seconds).
    pub added_at: u64,
    /// A Drafter: the Model Family it drafts for, and for which kinds of
    /// Speculative Method (16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drafter: Option<DrafterOf>,
    /// Speculative Methods the Model's own files carry, so no separate
    /// Drafter is needed: MTP heads (from the GGUF header, or the manifest),
    /// or a drafter built into the file (16).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub built_in_speculative: Vec<SpeculativeKind>,
    /// Set when the Model is one of an Engine Manifest's Paired Models or
    /// their Drafters (16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired: Option<PairedRef>,
    /// The Model's own files read pictures (no Vision Projector needed),
    /// as its Engine Manifest's Paired Model declares (28).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vision: bool,
    /// The attention shape the Engine Manifest declares, for a format
    /// whose header Dalinar can't read (28; the Footprint Estimate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_shape: Option<KvShape>,
    /// The Model's Vision Projector (17): a sidecar file in the Model
    /// directory that lets it read pictures. Not one of its Model files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_projector: Option<ModelFile>,
    /// Setup Steps (glossary) that finished successfully for this Model
    /// (ticket 04). A step recorded here never runs again for the Model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup_steps: Vec<SetupStepDone>,
}

/// A Setup Step that succeeded on this Model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupStepDone {
    /// The step's id in the Engine Manifest.
    pub id: String,
    /// The image reference the step ran in (the installed Build's).
    pub image: String,
    /// When it succeeded (Unix seconds).
    pub completed_at: u64,
}

/// GGUF architectures that only ever exist inside a speculative Drafter.
/// llama.cpp registers exactly two such architectures in its architecture
/// table, next to the runnable families — `LLM_ARCH_DFLASH` and
/// `LLM_ARCH_EAGLE3` (https://github.com/ggml-org/llama.cpp/blob/b12679/src/llama-arch.cpp) —
/// and Dalinar's manifest spells the same names as its Speculative Methods'
/// `kind` (`crates/dalinar/engines/llama-cpp.toml`: `draft-dflash`,
/// `draft-dflash2`, `draft-eagle3`). Each entry pairs the architecture with
/// the Speculative Kind it implies, so a Drafter whose Library record carries
/// no `drafter` metadata is still recognized as one (42). Nothing else is
/// detectable this way and nothing is claimed about it: llama.cpp's DSpark
/// Markov head and lilicorr scorer have no architecture of their own in that
/// table (they ride inside a Model of another architecture), and Radiance's
/// and Strata's drafters ship inside `.rad`/`.strata` containers.
pub const DRAFT_ONLY_ARCHITECTURES: [(&str, SpeculativeKind); 2] = [
    ("dflash", SpeculativeKind::Dflash),
    ("eagle3", SpeculativeKind::Eagle3),
];

/// The Speculative Kind a draft-only architecture states (see
/// [`DRAFT_ONLY_ARCHITECTURES`]); `None` for a runnable or unknown
/// architecture. Names compare case-insensitively, as [`Family::matches`]
/// does.
pub fn draft_only_kind(architecture: &str) -> Option<SpeculativeKind> {
    DRAFT_ONLY_ARCHITECTURES
        .iter()
        .find(|entry| entry.0.eq_ignore_ascii_case(architecture))
        .map(|entry| entry.1)
}

impl ModelRecord {
    /// Whether this Model only ever runs as a Drafter (42). One question,
    /// asked everywhere that decides whether a Model may be offered as a
    /// main Model or as a Drafter: stated either by the drafts-for
    /// relationship (16) or, when that metadata is missing, by a
    /// draft-only GGUF architecture the importer already read from the
    /// file's header.
    pub fn is_draft_only(&self) -> bool {
        self.drafter.is_some()
            || match &self.architecture {
                Some(a) => draft_only_kind(a).is_some(),
                None => false,
            }
    }
}

/// What a finished download hands to [`Library::add`].
#[derive(Debug, Clone)]
pub struct NewModel {
    pub name: String,
    pub family: Family,
    pub format: Format,
    /// From the file name; the GGUF header fills it in when missing.
    pub quantization: Option<String>,
    /// From the source; the GGUF header overrides it.
    pub architecture: Option<String>,
    /// Verified files, already in the staging directory, in shard order.
    pub files: Vec<ModelFile>,
    pub provenance: Provenance,
    /// False when the Model's identity is uncertain (an imported Model
    /// whose Family guess was never confirmed).
    pub verified: bool,
    /// See [`ModelRecord::drafter`].
    pub drafter: Option<DrafterOf>,
    /// See [`ModelRecord::built_in_speculative`]; the GGUF header adds MTP
    /// when it declares MTP layers.
    pub built_in_speculative: Vec<SpeculativeKind>,
    pub paired: Option<PairedRef>,
    /// See [`ModelRecord::vision`].
    pub vision: bool,
    /// See [`ModelRecord::kv_shape`].
    pub kv_shape: Option<KvShape>,
    /// See [`ModelRecord::vision_projector`] (17).
    pub vision_projector: Option<ModelFile>,
}

/// A Model found on disk.
#[derive(Debug, Clone)]
pub struct StoredModel {
    pub record: ModelRecord,
    /// Model directory relative to the root.
    pub path: PathBuf,
    /// Bytes the Model directory takes on disk (all its files).
    pub disk_usage_bytes: u64,
}

/// What deleting a Model from the Library freed (14).
#[derive(Debug, Clone)]
pub struct Removed {
    /// The Model as the Library had it.
    pub record: ModelRecord,
    /// Bytes its folder took.
    pub freed_bytes: u64,
}

#[derive(Debug)]
pub enum LibraryError {
    InvalidRoot(String),
    Io(String),
    /// Every name from `base` to `base-{MAX_NAME_SUFFIX}` is already taken
    /// (pathologically many copies of the same name).
    NameExhausted(String),
}

impl std::fmt::Display for LibraryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LibraryError::InvalidRoot(m) | LibraryError::Io(m) | LibraryError::NameExhausted(m) => {
                f.write_str(m)
            }
        }
    }
}

#[derive(Clone)]
pub struct Library {
    inner: Arc<Inner>,
}

struct Inner {
    settings_path: PathBuf,
    root: RwLock<PathBuf>,
    /// Whether the user ever saved a root (Settings or the first-run
    /// wizard, 22). The default root is only an offer until then.
    chosen: AtomicBool,
    events: EventBus,
    /// Serializes changes (adding Models, moving the root).
    write: Mutex<()>,
    /// Woken on every change to the Library (ticket 04's Setup Step runner
    /// waits on it). `notify_one` keeps a permit, so a change made while the
    /// runner scans is not lost.
    changed: Arc<tokio::sync::Notify>,
}

#[derive(Serialize, Deserialize)]
struct Settings {
    root: PathBuf,
}

impl Library {
    /// Open the Library whose root is saved under `config.data_dir`
    /// (default: `<data_dir>/models`) and publish it on the `library` topic.
    pub fn new(config: &ServiceConfig, events: &EventBus) -> Self {
        let settings_path = config.data_dir.join("library").join(SETTINGS_FILE);
        let saved = std::fs::read(&settings_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
            .map(|s| s.root);
        let chosen = saved.is_some();
        let root = saved.unwrap_or_else(|| config.data_dir.join("models"));
        let lib = Self {
            inner: Arc::new(Inner {
                settings_path,
                root: RwLock::new(root),
                chosen: AtomicBool::new(chosen),
                events: events.clone(),
                write: Mutex::new(()),
                changed: Arc::new(tokio::sync::Notify::new()),
            }),
        };
        lib.publish();
        lib
    }

    pub fn root(&self) -> PathBuf {
        self.inner.root.read().unwrap().clone()
    }

    /// Whether the user has chosen the root (saved it at least once), as
    /// opposed to the default the Library starts with. The first-run wizard
    /// (22) can't finish until this is true.
    pub fn root_chosen(&self) -> bool {
        self.inner.chosen.load(Ordering::SeqCst)
    }

    /// Where downloads write files before they become Models. On the same
    /// filesystem as the root, so moving a Model in is one rename.
    pub fn staging_area(&self) -> PathBuf {
        self.root().join(STAGING_DIR)
    }

    /// Where conversions write their output before it becomes a Model
    /// (28). On the root's filesystem too; kept apart from the download
    /// staging area, whose unowned folders are cleared at startup.
    pub fn conversion_area(&self) -> PathBuf {
        self.root().join(CONVERTING_DIR)
    }

    /// Make `path` the Library root. It must be absolute; it is created if
    /// missing and must be writable. Models under the old root stay there.
    pub fn set_root(&self, path: &Path) -> Result<(), LibraryError> {
        if !path.is_absolute() {
            return Err(LibraryError::InvalidRoot(format!(
                "`{}` is not an absolute path",
                path.display()
            )));
        }
        let _w = self.inner.write.lock().unwrap();
        std::fs::create_dir_all(path).map_err(|e| {
            LibraryError::InvalidRoot(format!("cannot create `{}`: {e}", path.display()))
        })?;
        let probe = path.join(".dalinar-write-test");
        std::fs::write(&probe, b"")
            .and_then(|()| std::fs::remove_file(&probe))
            .map_err(|e| {
                LibraryError::InvalidRoot(format!("`{}` is not writable: {e}", path.display()))
            })?;
        let settings = serde_json::to_vec_pretty(&Settings {
            root: path.to_owned(),
        })
        .expect("settings serialize");
        write_atomic(&self.inner.settings_path, &settings)
            .map_err(|e| LibraryError::Io(format!("cannot save the Library root: {e}")))?;
        *self.inner.root.write().unwrap() = path.to_owned();
        self.inner.chosen.store(true, Ordering::SeqCst);
        drop(_w);
        self.publish();
        Ok(())
    }

    /// Every Model under the current root, read from disk.
    pub fn models(&self) -> Vec<StoredModel> {
        let root = self.root();
        let mut out = Vec::new();
        scan(&root, &root, 0, &mut out);
        out
    }

    /// The Library Model with this id, if it is under the current root.
    pub fn model(&self, id: &str) -> Option<StoredModel> {
        self.models().into_iter().find(|m| m.record.id == id)
    }

    pub fn view(&self) -> LibraryView {
        LibraryView::new(&self.root(), self.models())
    }

    /// The id of a Library Model having any of these file checksums.
    pub fn model_with_any_sha256<'a>(
        &self,
        sha256: impl IntoIterator<Item = &'a str>,
    ) -> Option<String> {
        let wanted: Vec<String> = sha256.into_iter().map(str::to_ascii_lowercase).collect();
        if wanted.is_empty() {
            return None;
        }
        self.models()
            .into_iter()
            .find(|m| m.record.files.iter().any(|f| wanted.contains(&f.sha256)))
            .map(|m| m.record.id)
    }

    pub fn contains_any_sha256<'a>(&self, sha256: impl IntoIterator<Item = &'a str>) -> bool {
        self.model_with_any_sha256(sha256).is_some()
    }

    /// Take the Model with this id out of the Library for good: its own
    /// directory is deleted, and the `library` topic republishes what is
    /// left. Model Families and sibling Models are untouched, since a Model
    /// directory is the only thing it owns (14). `Ok(None)` when no Model has
    /// that id.
    pub fn remove(&self, id: &str) -> Result<Option<Removed>, LibraryError> {
        let io = |what: &str, e: std::io::Error| LibraryError::Io(format!("{what}: {e}"));
        let _w = self.inner.write.lock().unwrap();
        let root = self.root();
        let Some(model) = self.models().into_iter().find(|m| m.record.id == id) else {
            return Ok(None);
        };
        let dir = root.join(&model.path);
        // `path` came from scanning this very root, but deleting is the one
        // place a wrong turn is unrecoverable: refuse anything but a Model
        // directory inside the root.
        if model.path.as_os_str().is_empty()
            || dir == root
            || !dir.starts_with(&root)
            || !dir.join(META_FILE).is_file()
        {
            return Err(LibraryError::Io(format!(
                "refusing to delete `{}`: not a Model directory of `{}`",
                dir.display(),
                root.display()
            )));
        }
        std::fs::remove_dir_all(&dir).map_err(|e| io("deleting the Model folder", e))?;
        // Leave no empty Family folders behind.
        for family in dir.ancestors().take(3).skip(1) {
            if family == root || std::fs::remove_dir(family).is_err() {
                break;
            }
        }
        let freed_bytes = model.disk_usage_bytes;
        let name = model.record.name.clone();
        drop(_w);
        self.publish();
        tracing::info!(
            "deleted Model `{name}` ({id}) from the Library, freeing {freed_bytes} bytes"
        );
        Ok(Some(Removed {
            record: model.record,
            freed_bytes,
        }))
    }

    /// Turn the verified files in `staged` (a directory in the staging
    /// area) into a Library Model under its Family.
    pub fn add(&self, staged: &Path, new: NewModel) -> Result<ModelRecord, LibraryError> {
        let io = |what: &str, e: std::io::Error| LibraryError::Io(format!("{what}: {e}"));
        let _w = self.inner.write.lock().unwrap();
        let root = self.root();
        let existing = self.models();

        let mut quantization = new.quantization;
        let mut architecture = new.architecture;
        let mut built_in_speculative = new.built_in_speculative;
        if new.format == Format::Gguf
            && let Some(first) = new.files.first()
            && let Ok(header) = gguf::read_file(&staged.join(&first.name))
        {
            if let Some(a) = header.architecture() {
                architecture = Some(a.to_owned());
            }
            if quantization.is_none() {
                quantization = header.file_type().map(naming::file_type_name);
            }
            if gguf::has_mtp_layers(&header)
                && !built_in_speculative.contains(&SpeculativeKind::Mtp)
            {
                built_in_speculative.push(SpeculativeKind::Mtp);
            }
        }
        // A `.rad` container states its architecture plugin id in its
        // header (`arch_id`; `rad-info` prints it as `architecture`, e.g.
        // `architecture  qwen4exp`) — the way GGUF states `general.architecture`
        // (49), so Family identity (41) can bite for Radiance too.
        if new.format == Format::Rad
            && let Some(first) = new.files.first()
            && first.name.ends_with(".rad")
            && let Some(arch) = radfile::read_architecture(&staged.join(&first.name))
        {
            architecture = Some(arch);
        }

        let family_dir = root.join(family_path(&new.family.id));
        let base_dir = safe_component(&new.name);
        let base_id = slug(&new.name);
        let (id, dir) =
            free_name(&family_dir, &base_dir, &base_id, &existing).ok_or_else(|| {
                LibraryError::NameExhausted(format!(
                    "every name from `{base_id}` to `{base_id}-{MAX_NAME_SUFFIX}` is already \
                 taken; rename or remove an existing Model first"
                ))
            })?;

        let record = ModelRecord {
            id,
            name: new.name,
            family: new.family,
            format: new.format,
            quantization,
            architecture,
            size_bytes: new.files.iter().map(|f| f.size_bytes).sum(),
            files: new.files,
            provenance: new.provenance,
            verified: new.verified,
            added_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            drafter: new.drafter,
            built_in_speculative,
            paired: new.paired,
            vision: new.vision,
            kv_shape: new.kv_shape,
            vision_projector: new.vision_projector,
            setup_steps: Vec::new(),
        };
        let meta = serde_json::to_vec_pretty(&record).expect("record serializes");
        write_atomic(&staged.join(META_FILE), &meta).map_err(|e| io("writing metadata", e))?;
        // Durable before it counts as in the Library: every file's bytes,
        // then the folder entries, so a crash or power loss right after
        // (say, once an import deleted the originals) can't lose the Model
        // (SPEC-B-2).
        for f in &record.files {
            sync_file(&staged.join(&f.name)).map_err(|e| io("syncing the Model's files", e))?;
        }
        sync_file(&staged.join(META_FILE)).map_err(|e| io("syncing metadata", e))?;
        sync_file(staged).map_err(|e| io("syncing the Model folder", e))?;
        std::fs::create_dir_all(&family_dir).map_err(|e| io("creating the Family folder", e))?;
        std::fs::rename(staged, &dir).map_err(|e| io("moving the Model into the Library", e))?;
        for d in std::iter::once(family_dir.as_path()).chain(staged.parent()) {
            sync_file(d).map_err(|e| io("syncing the Library folders", e))?;
        }
        drop(_w);
        self.publish();
        Ok(record)
    }

    /// Push the current Library to streaming clients.
    pub fn publish(&self) {
        self.inner.events.set_state(LIBRARY_TOPIC, &self.view());
        self.inner.changed.notify_one();
    }

    /// Woken on every Library change (see [`Inner::changed`]).
    pub fn changed(&self) -> Arc<tokio::sync::Notify> {
        self.inner.changed.clone()
    }

    /// Record that a Setup Step succeeded on a Model (ticket 04): the record
    /// in the Model's folder gains the step, so the step never runs again.
    /// Recording a step twice keeps the first.
    pub fn record_setup_step(
        &self,
        model_id: &str,
        done: SetupStepDone,
    ) -> Result<(), LibraryError> {
        let io = |what: &str, e: std::io::Error| LibraryError::Io(format!("{what}: {e}"));
        let _w = self.inner.write.lock().unwrap();
        let root = self.root();
        let Some(model) = self.models().into_iter().find(|m| m.record.id == model_id) else {
            return Err(LibraryError::Io(format!("no Library Model `{model_id}`")));
        };
        let meta = root.join(&model.path).join(META_FILE);
        let mut record: ModelRecord = std::fs::read(&meta)
            .map_err(|e| io("reading metadata", e))
            .and_then(|b| {
                serde_json::from_slice(&b).map_err(|e| io("reading metadata", e.into()))
            })?;
        if !record.setup_steps.iter().any(|d| d.id == done.id) {
            record.setup_steps.push(done);
            let bytes = serde_json::to_vec_pretty(&record).expect("record serializes");
            write_atomic(&meta, &bytes).map_err(|e| io("writing metadata", e))?;
        }
        drop(_w);
        self.publish();
        Ok(())
    }
}

fn scan(root: &Path, dir: &Path, depth: usize, out: &mut Vec<StoredModel>) {
    let meta = dir.join(META_FILE);
    if depth > 0 && meta.is_file() {
        if let Some(record) = std::fs::read(&meta)
            .ok()
            .and_then(|b| serde_json::from_slice::<ModelRecord>(&b).ok())
        {
            out.push(StoredModel {
                record,
                path: dir.strip_prefix(root).unwrap_or(dir).to_owned(),
                disk_usage_bytes: dir_size(dir),
            });
        }
        return;
    }
    if depth >= MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for d in dirs {
        scan(root, &d, depth + 1, out);
    }
}

/// Total size of the files below `dir`.
fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// `Qwen/Qwen3.6-27B` → `Qwen/Qwen3.6-27B`, with every component made safe
/// as a single folder name.
/// A Family id the Library can hold: `org/Model` or `Model`, each part a
/// plain folder name. A deeper id would nest the Model below where the
/// Library scan looks ([`MAX_DEPTH`]), and the Model would vanish (SPEC-B-10).
pub fn check_family_id(family_id: &str) -> Result<(), String> {
    let parts: Vec<&str> = family_id.split('/').collect();
    let plain = |p: &&str| !p.trim().is_empty() && safe_component(p) == *p && *p != "..";
    if (1..=2).contains(&parts.len()) && parts.iter().all(plain) {
        Ok(())
    } else {
        Err(format!(
            "`{family_id}` is not a Model Family id: use `org/Model` or `Model` \
             (one or two plain folder names)"
        ))
    }
}

fn family_path(family_id: &str) -> PathBuf {
    family_id
        .split('/')
        .filter(|c| !c.is_empty())
        .map(safe_component)
        .collect()
}

/// A single, visible folder name: no separators, no `..`, no leading dot.
fn safe_component(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_start_matches('.').trim();
    if trimmed.is_empty() {
        "_".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// `Qwen3.6-27B-Q4_K_M` → `qwen3.6-27b-q4_k_m`.
fn slug(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9' | '.' | '_' | '-') => c,
            _ => '-',
        })
        .collect();
    let s = s.trim_matches(['-', '.']);
    if s.is_empty() {
        "model".to_owned()
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal [`StoredModel`] with the given id (its directory never
    /// has to exist on disk: [`free_name`] also refuses on a colliding id
    /// alone).
    fn stub(id: &str) -> StoredModel {
        StoredModel {
            record: ModelRecord {
                id: id.to_owned(),
                name: id.to_owned(),
                family: Family::from_id("Org/Model"),
                format: Format::Gguf,
                quantization: None,
                architecture: None,
                size_bytes: 0,
                files: Vec::new(),
                provenance: Provenance::Imported {
                    path: String::new(),
                },
                verified: true,
                added_at: 0,
                drafter: None,
                built_in_speculative: Vec::new(),
                paired: None,
                vision: false,
                kv_shape: None,
                vision_projector: None,
                setup_steps: Vec::new(),
            },
            path: PathBuf::from(id),
            disk_usage_bytes: 0,
        }
    }

    #[test]
    fn the_first_free_name_is_the_bare_name() {
        let found = free_name(Path::new("/nowhere"), "model", "model", &[]);
        assert_eq!(
            found,
            Some(("model".to_owned(), PathBuf::from("/nowhere/model")))
        );
    }

    #[test]
    fn a_taken_name_moves_to_the_next_numeric_suffix() {
        let existing = vec![stub("model"), stub("model-2")];
        let found = free_name(Path::new("/nowhere"), "model", "model", &existing);
        assert_eq!(
            found,
            Some(("model-3".to_owned(), PathBuf::from("/nowhere/model-3")))
        );
    }

    /// Every suffix up to the cap is already an existing Model's id: a
    /// pathological pile-up, refused rather than panicking (54).
    #[test]
    fn every_suffix_taken_reports_no_free_name_instead_of_panicking() {
        let existing: Vec<StoredModel> = (1..=MAX_NAME_SUFFIX)
            .map(|n| {
                if n == 1 {
                    stub("model")
                } else {
                    stub(&format!("model-{n}"))
                }
            })
            .collect();
        let found = free_name(Path::new("/nowhere"), "model", "model", &existing);
        assert_eq!(found, None);
    }
}
