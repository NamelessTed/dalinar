//! Importer module: bring Models the Host already has into the Library.
//!
//! The user points Dalinar at a folder (LM Studio, a Hugging Face cache, a
//! downloads folder). `scan` walks it, detects every Model file's format,
//! architecture and quantization from its contents, and guesses its Model
//! Family from the file metadata and name. Import always makes a full copy
//! into the Library (never a move or reflink); the originals are only
//! deleted when the user asked for it and the copy was verified. Files
//! whose contents already sit in the Library are detected and not copied
//! again. A Model whose Family was never confirmed can be imported as
//! *unverified*: it stays usable, with its identity uncertain.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::events::EventBus;
use crate::library::naming;
use crate::library::{Family, Format, Library, ModelFile, NewModel, Provenance, gguf, radfile};

pub mod guess;
pub mod view;

use view::{
    FamilyGuess, ImportError as ImportErrorView, ImportItem, ImportJobView, ImportRequest,
    ImportState, ImportedModel, ImportsView, ScanView, ScannedModel,
};

/// The state topic imports report on (STD-2).
pub const TOPIC: &str = "imports";
/// Progress goes out at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// Deepest a Model file may sit below the chosen folder.
const MAX_DEPTH: usize = 6;

/// Why a scan or import was refused or failed.
#[derive(Debug)]
pub enum ImportError {
    /// The chosen folder is missing, relative or not a folder.
    InvalidScanPath(String),
    /// An import request was rejected before anything was copied.
    InvalidRequest(String),
    /// A Model's Family guess was never confirmed and the request did not
    /// accept it as unverified.
    FamilyNeedsConfirmation(String),
    /// Copying, verifying or adding a Model failed.
    Failed(String),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImportError::InvalidScanPath(m)
            | ImportError::InvalidRequest(m)
            | ImportError::FamilyNeedsConfirmation(m)
            | ImportError::Failed(m) => f.write_str(m),
        }
    }
}

/// One Model file (or shard group) found under a scanned folder.
#[derive(Debug, Clone, PartialEq)]
pub struct ScannedModelFound {
    /// The Model's files in shard order, absolute.
    pub files: Vec<PathBuf>,
    pub size_bytes: u64,
    pub format: Format,
    pub architecture: Option<String>,
    pub quantization: Option<String>,
    /// Suggested Model name: the file name without extension or shards.
    pub name: String,
    pub family: FamilyGuess,
}

impl ScannedModelFound {
    fn view(&self) -> ScannedModel {
        ScannedModel {
            files: self.files.clone(),
            size_bytes: self.size_bytes,
            format: self.format,
            architecture: self.architecture.clone(),
            quantization: self.quantization.clone(),
            name: self.name.clone(),
            family: self.family.clone(),
        }
    }
}

#[derive(Clone)]
pub struct Importer {
    /// Names staging directories so two imports never collide.
    staging_seq: Arc<AtomicU64>,
    /// Every import since the service started, oldest first.
    jobs: Arc<Mutex<Jobs>>,
    events: EventBus,
}

#[derive(Default)]
struct Jobs {
    list: Vec<ImportJobView>,
    next_id: u64,
}

/// A validated import request, ready to run.
pub struct Prepared {
    models: Vec<(ScannedModelFound, Family, bool)>,
    delete_originals: bool,
}

impl Importer {
    pub fn new(events: &EventBus) -> Self {
        let i = Self {
            staging_seq: Arc::default(),
            jobs: Arc::default(),
            events: events.clone(),
        };
        i.publish();
        i
    }

    pub fn view(&self) -> ImportsView {
        ImportsView {
            imports: self.jobs.lock().unwrap().list.clone(),
        }
    }

    fn publish(&self) {
        self.events.set_state(TOPIC, &self.view());
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut ImportJobView)) {
        if let Some(j) = self
            .jobs
            .lock()
            .unwrap()
            .list
            .iter_mut()
            .find(|j| j.id == id)
        {
            f(j);
        }
    }

    /// Start a validated import (see [`Importer::prepare`]): returns at
    /// once with the import `running`; the copy runs on a blocking thread
    /// and reports on the `imports` topic until it is `completed` or
    /// `failed` (STD-2).
    pub fn start(&self, library: Library, prepared: Prepared) -> ImportJobView {
        let job = {
            let mut jobs = self.jobs.lock().unwrap();
            jobs.next_id += 1;
            let job = ImportJobView {
                id: format!("i-{}", jobs.next_id),
                state: ImportState::Running,
                model_count: prepared.models.len(),
                total_bytes: prepared.models.iter().map(|(m, _, _)| m.size_bytes).sum(),
                hashed_bytes: 0,
                copied_bytes: 0,
                verified_bytes: 0,
                current: prepared.models.first().map(|(m, _, _)| m.name.clone()),
                imported: vec![],
                error: None,
            };
            jobs.list.push(job.clone());
            job
        };
        self.publish();
        let this = self.clone();
        let id = job.id.clone();
        tokio::task::spawn_blocking(move || {
            let mut progress = Progress {
                importer: &this,
                id: &id,
                last: Instant::now(),
            };
            let result = this.run(&library, prepared, &mut progress);
            this.update(&id, |j| match result {
                Ok(()) => {
                    j.state = ImportState::Completed;
                    j.current = None;
                }
                Err(e) => {
                    j.state = ImportState::Failed;
                    j.error = Some(ImportErrorView {
                        code: "import_failed",
                        message: e.to_string(),
                    });
                }
            });
            this.publish();
        });
        job
    }

    /// Every Model file under `root`, detected from contents, in path
    /// order. `known` are the Families already in the Library, used to
    /// turn a matching Family guess into a confident answer.
    pub fn scan(&self, root: &Path, known: &[FamilyGuess]) -> Result<ScanView, ImportError> {
        if !root.is_absolute() {
            return Err(ImportError::InvalidScanPath(format!(
                "`{}` is not an absolute path",
                root.display()
            )));
        }
        if !root.is_dir() {
            return Err(ImportError::InvalidScanPath(format!(
                "`{}` is not a folder",
                root.display()
            )));
        }
        let mut found = Vec::new();
        for group in model_groups(root) {
            if let Some(m) = detect(&group, known) {
                found.push(m);
            }
        }
        Ok(ScanView {
            root: root.to_owned(),
            models: found.iter().map(ScannedModelFound::view).collect(),
        })
    }

    /// Validate an import request in full before anything is copied: every
    /// Model detected from its contents (never trusted from the request)
    /// and its Family settled. Blocking (reads the files' headers).
    pub fn prepare(&self, library: &Library, req: &ImportRequest) -> Result<Prepared, ImportError> {
        if req.models.is_empty() {
            return Err(ImportError::InvalidRequest(
                "no Models were chosen".to_owned(),
            ));
        }
        // Validate every choice first: a bad request must copy nothing.
        let known: Vec<FamilyGuess> = library
            .view()
            .families
            .iter()
            .map(|f| FamilyGuess {
                id: f.id.clone(),
                name: f.name.clone(),
                needs_confirmation: false,
            })
            .collect();
        let mut resolved = Vec::new();
        for item in &req.models {
            resolved.push(self.resolve(item, &known)?);
        }
        Ok(Prepared {
            models: resolved,
            delete_originals: req.delete_originals,
        })
    }

    /// Copy the prepared Models into the Library.
    ///
    /// Every Model is copied whole into the staging area under its final
    /// file names, its copies re-hashed against the originals, and only
    /// then moved in — a full copy, never a move or reflink. The originals
    /// are deleted only when the request asks and only after that verified
    /// copy is in the Library. A Model whose contents are already in the
    /// Library is not copied again. Each Model that made it is on the job's
    /// `imported` list as soon as it's in, so a later failure still reports
    /// it.
    fn run(
        &self,
        library: &Library,
        prepared: Prepared,
        progress: &mut Progress<'_>,
    ) -> Result<(), ImportError> {
        let delete = prepared.delete_originals;
        for (found, family, unverified) in prepared.models {
            progress.current(&found.name);
            let originals = found.files.clone();
            // Hash the originals once: these checksums both detect
            // duplicates and verify the copies.
            let mut files = Vec::new();
            for src in &found.files {
                let (size_bytes, sha256) =
                    crate::files::sha256_file(src, &mut |n| progress.add(Phase::Hashed, n))
                        .map_err(|e| ImportError::Failed(e.to_string()))?;
                let name = src
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "model.gguf".to_owned());
                files.push(ModelFile {
                    name,
                    size_bytes,
                    sha256,
                });
            }
            let shas: Vec<&str> = files.iter().map(|f| f.sha256.as_str()).collect();
            if let Some(existing) = library.model_with_any_sha256(shas.iter().copied()) {
                // Already in the Library: no copy, and the originals stay.
                progress.add(Phase::Copied, found.size_bytes);
                progress.add(Phase::Verified, found.size_bytes);
                progress.imported(ImportedModel {
                    id: existing,
                    name: found.name.clone(),
                    family_id: family.id.clone(),
                    duplicate: true,
                    deleted_originals: false,
                });
                continue;
            }

            let staged = self.staging_dir(library);
            // Removed however this Model ends: after `Library::add` it has
            // been renamed away, on every error path it is the leftovers.
            let _staging = Staging(staged.clone());
            std::fs::create_dir_all(&staged)
                .map_err(|e| ImportError::Failed(format!("staging: {e}")))?;
            for file in &files {
                let src = found
                    .files
                    .iter()
                    .find(|p| {
                        p.file_name()
                            .is_some_and(|n| n.to_string_lossy() == file.name)
                    })
                    .expect("file of this Model");
                // A full copy of every byte.
                if let Err(e) = copy_file(src, &staged.join(&file.name), &mut |n| {
                    progress.add(Phase::Copied, n)
                }) {
                    return Err(ImportError::Failed(format!("copying {src:?}: {e}")));
                }
            }
            // Verify the copy against the originals before it becomes a Model.
            for file in &files {
                let (_, sha) = crate::files::sha256_file(&staged.join(&file.name), &mut |n| {
                    progress.add(Phase::Verified, n)
                })
                .map_err(|e| ImportError::Failed(e.to_string()))?;
                if sha != file.sha256 {
                    return Err(ImportError::Failed(format!(
                        "the copy of {} did not verify against the original",
                        file.name
                    )));
                }
            }
            let provenance_path = found
                .files
                .first()
                .and_then(|p| p.parent())
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let record = library
                .add(
                    &staged,
                    NewModel {
                        name: found.name.clone(),
                        family: family.clone(),
                        format: found.format,
                        quantization: found.quantization.clone(),
                        architecture: found.architecture.clone(),
                        files: files.clone(),
                        provenance: Provenance::Imported {
                            path: provenance_path,
                        },
                        verified: !unverified,
                        drafter: None,
                        built_in_speculative: vec![],
                        paired: None,
                        vision: false,
                        kv_shape: None,
                        vision_projector: None,
                    },
                )
                .map_err(|e| ImportError::Failed(e.to_string()))?;
            // Verified copy in the Library: now, and only now, the
            // originals may go.
            // The Model is in: report it before anything else can fail, so
            // a failed delete below still says what was imported (SPEC-B-11).
            let mut failure = None;
            if delete {
                failure = originals.iter().find_map(|src| {
                    remove_original(src).err().map(|e| {
                        format!(
                            "the Model was imported, but the original {src:?} could not \
                             be deleted: {e}"
                        )
                    })
                });
            }
            progress.imported(ImportedModel {
                id: record.id,
                name: record.name,
                family_id: record.family.id,
                duplicate: false,
                deleted_originals: delete && failure.is_none(),
            });
            if let Some(message) = failure {
                return Err(ImportError::Failed(message));
            }
        }
        Ok(())
    }

    /// One chosen item: detected from contents (never trusted from the
    /// request) and with its Family settled.
    fn resolve(
        &self,
        item: &ImportItem,
        known: &[FamilyGuess],
    ) -> Result<(ScannedModelFound, Family, bool), ImportError> {
        if item.files.is_empty() {
            return Err(ImportError::InvalidRequest(format!(
                "{} names no files",
                item.name
            )));
        }
        for file in &item.files {
            if !file.is_absolute() || !file.is_file() {
                return Err(ImportError::InvalidRequest(format!(
                    "{} is not a file",
                    file.display()
                )));
            }
        }
        let format = if item
            .files
            .iter()
            .any(|f| naming::is_safetensors(&f.to_string_lossy()))
        {
            Format::Safetensors
        } else if item
            .files
            .iter()
            .any(|f| naming::is_rad(&f.to_string_lossy()))
        {
            Format::Rad
        } else {
            Format::Gguf
        };
        let mut files = item.files.clone();
        if format == Format::Safetensors {
            // Shards first, in shard order: the first file names the Model.
            files.sort_by_key(|f| {
                let p = f.to_string_lossy();
                let shard = naming::split_shard(&p).1.map_or(0, |(no, _)| no);
                (!naming::is_safetensors(&p), shard)
            });
        }
        let candidate = Candidate {
            files,
            name: item.name.clone(),
            format,
        };
        let found = detect(&candidate, known).ok_or_else(|| {
            ImportError::InvalidRequest(format!(
                "{} is not a readable Model (a GGUF file, or safetensors with their config.json)",
                item.name
            ))
        })?;
        let family = match (&item.family, item.unverified) {
            (Some(f), _) => {
                crate::library::check_family_id(&f.id).map_err(ImportError::InvalidRequest)?;
                Family {
                    id: f.id.clone(),
                    name: f.name.clone(),
                }
            }
            // Skipped confirmation: import under the guess, uncertain.
            (None, true) => Family {
                id: found.family.id.clone(),
                name: found.family.name.clone(),
            },
            (None, false) => {
                return Err(ImportError::FamilyNeedsConfirmation(format!(
                    "the Family guess for {} ({}) needs to be confirmed or corrected \
                     before import, or the Model imported as unverified",
                    item.name, found.family.id
                )));
            }
        };
        Ok((found, family, item.unverified))
    }

    fn staging_dir(&self, library: &Library) -> PathBuf {
        let seq = self.staging_seq.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        library
            .staging_area()
            .join(format!("import-{nanos:x}-{}", seq % 1_000_000))
    }
}

/// A staging folder, removed when dropped.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Delete an original file. A symlink (a Hugging Face cache's snapshot
/// entry) goes with the file it points at, so the space is really freed
/// (SPEC-B-1).
fn remove_original(src: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(src)?.file_type().is_symlink() {
        let target = std::fs::canonicalize(src)?;
        std::fs::remove_file(&target)?;
    }
    std::fs::remove_file(src)
}

/// The repo a file sits in when it is inside a Hugging Face cache
/// (`…/models--<org>--<name>/snapshots/<rev>/<file>` → `org/name`), with
/// a format suffix (`-GGUF`) dropped as on download.
fn hugging_face_cache_repo(file: &Path) -> Option<String> {
    let dir = file.ancestors().find_map(|a| {
        a.file_name()?
            .to_str()?
            .strip_prefix("models--")
            .map(str::to_owned)
    })?;
    let (org, name) = dir.split_once("--")?;
    let name = name.replace("--", "/");
    let name = ["-GGUF", "-gguf", "_GGUF", "_gguf"]
        .iter()
        .find_map(|s| name.strip_suffix(s))
        .unwrap_or(&name)
        .to_owned();
    (!org.is_empty() && !name.is_empty() && !name.contains('/')).then(|| format!("{org}/{name}"))
}

/// Which byte count of an import a chunk adds to.
#[derive(Clone, Copy)]
enum Phase {
    /// The originals read once for their checksums.
    Hashed,
    Copied,
    /// The copies re-read against those checksums.
    Verified,
}

/// Reports one running import's progress, throttled.
struct Progress<'a> {
    importer: &'a Importer,
    id: &'a str,
    last: Instant,
}

impl Progress<'_> {
    fn add(&mut self, phase: Phase, n: u64) {
        self.importer.update(self.id, |j| match phase {
            Phase::Hashed => j.hashed_bytes += n,
            Phase::Copied => j.copied_bytes += n,
            Phase::Verified => j.verified_bytes += n,
        });
        if self.last.elapsed() >= PROGRESS_EVERY {
            self.last = Instant::now();
            self.importer.publish();
        }
    }

    fn current(&mut self, name: &str) {
        self.importer
            .update(self.id, |j| j.current = Some(name.to_owned()));
        self.importer.publish();
    }

    fn imported(&mut self, m: ImportedModel) {
        self.importer.update(self.id, |j| j.imported.push(m));
        self.importer.publish();
    }
}

const CHUNK: usize = 1024 * 1024;

/// Copy every byte of `src` to a new file `dst`; `wrote` is told each
/// chunk's size.
fn copy_file(src: &Path, dst: &Path, wrote: &mut dyn FnMut(u64)) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut from = std::fs::File::open(src)?;
    let mut to = std::fs::File::create(dst)?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        to.write_all(&buf[..n])?;
        wrote(n as u64);
    }
    // On disk before it's re-read for verification and the originals may
    // go (SPEC-B-2).
    to.sync_all()
}

/// One candidate Model: its files in shard order (a lone file for an
/// unsharded Model), plus the name implied by the file name.
#[derive(Debug)]
struct Candidate {
    files: Vec<PathBuf>,
    name: String,
    format: Format,
}

/// Every visible GGUF file below `root`, grouped into Models: shards of one
/// Model become one candidate, in shard order. Hidden entries and sidecars
/// (Vision Projectors, draft heads, imatrices) are skipped.
fn model_groups(root: &Path) -> Vec<Candidate> {
    let files = visible_files(root);
    let mut groups: std::collections::BTreeMap<String, Vec<(Option<u32>, PathBuf)>> =
        std::collections::BTreeMap::new();
    // Sidecars: by the header first (STD-12), llama.cpp's names as the
    // fallback for files whose header says nothing.
    let sidecar = |p: &Path| {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        naming::is_sidecar(&name)
            || crate::library::gguf::read_file(p)
                .is_ok_and(|h| crate::library::gguf::is_sidecar(&h))
    };
    for path in files.iter().filter(|p| {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        naming::is_gguf(&name) && !sidecar(p)
    }) {
        let path = path.clone();
        let key = path.to_string_lossy().into_owned();
        let (unsharded, shard) = naming::split_shard(&key);
        groups
            .entry(unsharded)
            .or_default()
            .push((shard.map(|(no, _)| no), path));
    }
    groups
        .into_values()
        .map(|mut members| {
            members.sort_by_key(|(no, _)| no.unwrap_or(0));
            let files = members.iter().map(|(_, p)| p.clone()).collect();
            let unsharded_path = members[0].1.to_string_lossy().into_owned();
            let (unsharded, _) = naming::split_shard(&unsharded_path);
            let name = naming::model_name(&unsharded);
            Candidate {
                files,
                name,
                format: Format::Gguf,
            }
        })
        .chain(safetensors_groups(&files))
        // Radiance containers (50): a `.rad` file states its own architecture
        // in its header, so it is a Model whatever the folder calls it.
        .chain(rad_groups(&files))
        // A Hugging Face cache links one blob from every snapshot that has
        // it: one Model (SPEC-B-1).
        .scan(std::collections::HashSet::new(), |seen, c| {
            let first = &c.files[0];
            let key = std::fs::canonicalize(first).unwrap_or_else(|_| first.clone());
            Some(seen.insert(key).then_some(c))
        })
        .flatten()
        .collect()
}

/// Folders holding a safetensors Model: `*.safetensors` shards next to a
/// `config.json` (SPEC-B-3). The shards come first, in shard order, then
/// the files the Model needs to load (config, tokenizer, ...). Named after
/// the folder, or the repo in a Hugging Face cache.
fn safetensors_groups(files: &[PathBuf]) -> Vec<Candidate> {
    let mut by_dir: std::collections::BTreeMap<&Path, Vec<&PathBuf>> =
        std::collections::BTreeMap::new();
    for f in files {
        if let Some(dir) = f.parent() {
            by_dir.entry(dir).or_default().push(f);
        }
    }
    let name_of = |p: &PathBuf| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    by_dir
        .into_iter()
        .filter_map(|(dir, members)| {
            if !members.iter().any(|p| name_of(p) == "config.json") {
                return None;
            }
            let mut shards: Vec<&PathBuf> = members
                .iter()
                .copied()
                .filter(|p| naming::is_safetensors(&name_of(p)))
                .collect();
            if shards.is_empty() {
                return None;
            }
            shards.sort_by_key(|p| naming::split_shard(&name_of(p)).1.map_or(0, |(no, _)| no));
            let support = members
                .iter()
                .copied()
                .filter(|p| naming::is_support_file(&name_of(p)));
            let files = shards.into_iter().chain(support).cloned().collect();
            let name = hugging_face_cache_repo(&dir.join("config.json"))
                .map(|r| r.rsplit('/').next().unwrap_or(&r).to_owned())
                .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))?;
            Some(Candidate {
                files,
                name,
                format: Format::Safetensors,
            })
        })
        .collect()
}

/// Radiance containers (50): every `.rad` file is one Model on its own — a
/// container is self-contained (its header carries the architecture, 49),
/// so there are no shards and no sidecars to group or skip.
fn rad_groups(files: &[PathBuf]) -> Vec<Candidate> {
    files
        .iter()
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            naming::is_rad(&name)
        })
        .map(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            Candidate {
                files: vec![p.clone()],
                name: naming::model_name(&name).to_owned(),
                format: Format::Rad,
            }
        })
        .collect()
}

/// Every visible file below `root` (symlinked files included), in path
/// order.
fn visible_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk_into(root, 0, &mut out);
    out.sort();
    out
}

fn walk_into(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth >= MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = e.path();
        let Ok(t) = e.file_type() else { continue };
        // Folders are walked only when they are real (no link loops); a
        // file may be a symlink, as in a Hugging Face cache, whose
        // `snapshots/<rev>/` entries link to `blobs/<sha>` (SPEC-B-1).
        let is_file =
            t.is_file() || (t.is_symlink() && std::fs::metadata(&path).is_ok_and(|m| m.is_file()));
        if t.is_dir() {
            walk_into(&path, depth + 1, out);
        } else if is_file {
            out.push(path);
        }
    }
}

/// Detect one candidate Model from its contents; `None` when it isn't one:
/// a GGUF Model needs a GGUF container (only the first shard carries the
/// metadata, so the first readable file is the one read), a safetensors
/// Model its `config.json` (the architecture is its `model_type`), a
/// Radiance Model its `.rad` container header (the architecture is its
/// `arch_id`, 49/50 — `library/radfile.rs` reads it, nothing here does).
fn detect(candidate: &Candidate, known: &[FamilyGuess]) -> Option<ScannedModelFound> {
    let mut size_bytes = 0;
    for file in &candidate.files {
        let meta = std::fs::metadata(file).ok()?;
        if !meta.is_file() {
            return None;
        }
        size_bytes += meta.len();
    }
    let repo = candidate
        .files
        .first()
        .and_then(|f| hugging_face_cache_repo(f));
    // The cache folder names the repo: a strong Family hint, unless the
    // Library already has this base model's Family.
    let family = |header_name: Option<&str>| match &repo {
        Some(repo) => guess::guess_from_repo(repo, known),
        None => guess::guess_family(&candidate.name, header_name, known),
    };
    if candidate.format == Format::Safetensors {
        let config = candidate
            .files
            .iter()
            .find(|f| f.file_name().is_some_and(|n| n == "config.json"))?;
        let config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(config).ok()?).ok()?;
        if !candidate
            .files
            .first()
            .is_some_and(|f| naming::is_safetensors(&f.to_string_lossy()))
        {
            return None;
        }
        return Some(ScannedModelFound {
            files: candidate.files.clone(),
            size_bytes,
            format: Format::Safetensors,
            architecture: config["model_type"].as_str().map(str::to_owned),
            quantization: naming::quantization_from_name(&candidate.name),
            name: candidate.name.clone(),
            family: family(None),
        });
    }
    if candidate.format == Format::Rad {
        // A Radiance container states its own architecture in its header
        // (`arch_id`, 49): `radfile::read_architecture` is the only reader,
        // so the file — never the name — decides. A header Dalinar cannot
        // read (a truncated or absent `arch_id`) leaves the architecture
        // `None`: an honest unknown, not a guess from a sibling Model.
        let first = candidate.files.first()?;
        return Some(ScannedModelFound {
            files: candidate.files.clone(),
            size_bytes,
            format: Format::Rad,
            architecture: radfile::read_architecture(first),
            quantization: naming::quantization_from_name(&candidate.name),
            name: candidate.name.clone(),
            family: family(None),
        });
    }
    let header = candidate
        .files
        .iter()
        .find_map(|f| gguf::read_file(f).ok())?;
    let quantization = header
        .file_type()
        .map(naming::file_type_name)
        // Headers of some merged or imatrix'd files omit `general.file_type`.
        .or_else(|| naming::quantization_from_name(&candidate.name));
    Some(ScannedModelFound {
        files: candidate.files.clone(),
        size_bytes,
        format: Format::Gguf,
        architecture: header.architecture().map(str::to_owned),
        quantization,
        name: candidate.name.clone(),
        family: family(header.string("general.name")),
    })
}
