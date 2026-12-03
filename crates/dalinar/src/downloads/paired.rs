//! Paired Models and their Drafters (16): turn what an Engine Manifest
//! declares (`[[paired_models]]`, their `drafters`) into a download job.
//! Only manifest data is read here, so a new Engine needs no code.

use super::{DownloadState, Job, JobFile, StartError, job_files};
use crate::catalog::manifest::{
    Conversion, EngineManifest, KvShape, ModelFormat, ModelLocation, SpeculativeKind,
};
use crate::library::naming::{model_name, quantization_from_name, split_shard};
use crate::library::{DrafterOf, Family, PairedRef};
use crate::model_source::models::models_in;
use crate::model_source::{FileRequest, ModelSource, SourceFile};
use futures_util::StreamExt;
use sha1::{Digest as _, Sha1};
use std::collections::HashMap;

/// Largest `SHA256SUMS` we will read (a repo's listing of checksums is a
/// few KB; anything far bigger is not one).
const MAX_SUMS_BYTES: usize = 4 << 20;

/// One manifest entry to download, and what the Library should record.
pub(super) struct Wanted {
    name: String,
    /// A `convert` Paired Model: not a plain download (28).
    conversion_required: bool,
    location: ModelLocation,
    format: ModelFormat,
    family: Family,
    /// The architecture the manifest states for the Model (ticket 03).
    architecture: Option<String>,
    drafter: Option<DrafterOf>,
    built_in_speculative: Vec<SpeculativeKind>,
    vision: bool,
    kv_shape: Option<KvShape>,
    paired: PairedRef,
}

impl Wanted {
    /// (EC-01) Which Model Source adapter must fetch this download: the
    /// location's own `kind`, or `None` for a direct URL (the primary
    /// adapter fetches those by URL).
    pub(super) fn source(&self) -> Option<crate::model_source::SourceName> {
        self.location.source_name()
    }
}

/// Look the Paired Model (and Drafter) up in the manifest.
pub(super) fn wanted(
    m: &EngineManifest,
    paired_model_id: &str,
    drafter_id: Option<&str>,
) -> Result<Wanted, StartError> {
    let pm = m
        .paired_models
        .iter()
        .find(|p| p.id == paired_model_id)
        .ok_or_else(|| {
            StartError::PairedModelNotFound(format!(
                "{} has no Paired Model `{paired_model_id}`",
                m.engine.name
            ))
        })?;
    let family = Family::from_id(&pm.family);
    let paired = PairedRef {
        engine_id: m.engine.id.clone(),
        paired_model_id: pm.id.clone(),
        drafter_id: drafter_id.map(str::to_owned),
    };
    let Some(drafter_id) = drafter_id else {
        return Ok(Wanted {
            name: pm.name.clone(),
            conversion_required: matches!(pm.conversion, Some(Conversion::Convert { .. })),
            location: pm.source.clone(),
            format: pm.format,
            family,
            architecture: pm.architecture.clone(),
            drafter: None,
            built_in_speculative: pm.built_in_speculative.clone(),
            vision: pm.vision,
            kv_shape: pm.kv_shape,
            paired,
        });
    };
    let d = pm
        .drafters
        .iter()
        .find(|d| d.id == drafter_id)
        .ok_or_else(|| {
            StartError::DrafterNotFound(format!("{} has no Drafter `{drafter_id}`", pm.name))
        })?;
    let kinds = d
        .speculative_method
        .as_deref()
        .and_then(|id| m.speculative_methods.iter().find(|s| s.id == id))
        .map(|s| vec![s.kind])
        .unwrap_or_default();
    Ok(Wanted {
        name: d.name.clone(),
        conversion_required: false,
        location: d.source.clone(),
        // Most Drafters are GGUF files next to a GGUF Paired Model; an
        // Engine whose Drafters are something else (a safetensors repo
        // loaded by folder) says so in the manifest's own `format`.
        format: d.format,
        drafter: Some(DrafterOf {
            family: family.clone(),
            kinds,
        }),
        family,
        architecture: None,
        built_in_speculative: vec![],
        vision: false,
        kv_shape: None,
        paired,
    })
}

/// Ask the Model Source what the location holds (sizes, checksums, the
/// pinned revision) and build the queued job.
pub(super) async fn job(source: &dyn ModelSource, w: Wanted) -> Result<Job, StartError> {
    if w.conversion_required {
        return Err(StartError::ConversionRequired(format!(
            "{} is only offered as a checkpoint to convert on this Host; start its conversion instead",
            w.name
        )));
    }
    // A safetensors Paired Model with no `path` is the whole repo (28); a
    // safetensors Drafter's own `format` (added so its single-file path can
    // also fetch a sidecar `config.json`, below) always names one file, so
    // it must NOT be routed into `whole_repo_job` just because `format`
    // matches — only an actually-pathless safetensors location is the
    // whole-repo case.
    let names_whole_repo = matches!(
        &w.location,
        ModelLocation::Huggingface { path, .. } if path.is_empty()
    );
    if w.format == ModelFormat::Safetensors && names_whole_repo {
        return whole_repo_job(source, w).await;
    }
    let (repo_id, revision, architecture, files, key) = match &w.location {
        ModelLocation::Huggingface {
            repo,
            path,
            revision,
            ..
        } => {
            // `main` means "whatever the repo's own latest is" (repo()); any
            // other pin is an exact commit, fetched directly at that
            // revision (repo_at()) rather than the repo's current listing —
            // otherwise a pinned Drafter/single-file Model silently reads
            // whatever `main` has moved on to since the manifest was
            // written, and fails outright once upstream's current layout no
            // longer has `path` where the pin says it is (same bug
            // `whole_repo_job` below already avoids).
            let r = if revision == "main" {
                source.repo(repo).await.map_err(StartError::Source)?
            } else {
                source
                    .repo_at(repo, revision)
                    .await
                    .map_err(StartError::Source)?
            };
            // A Model's shards download together; a single file (a
            // Drafter, say) that isn't a Model on its own is taken as is.
            let files = match models_in(&r)
                .into_iter()
                .find(|m| m.files.iter().any(|f| &f.path == path))
            {
                Some(m) => m.files,
                None => vec![
                    r.files
                        .iter()
                        .find(|f| &f.path == path)
                        .cloned()
                        .ok_or(StartError::ModelNotFound)?,
                ],
            };
            let pinned = if revision == "main" {
                r.revision.clone()
            } else {
                revision.clone()
            };
            let key = split_shard(&files[0].path).0;
            let mut job_files = job_files(&files)?;
            // A safetensors Drafter (vLLM-style, loaded by folder) needs its
            // repo's `config.json` alongside the weight file, or the Engine
            // refuses it as "not a recognized configuration" at launch — the
            // single named `path` above is only ever the weight file. This
            // repo has no root `SHA256SUMS` (unlike a safetensors Paired
            // Model's whole-repo download), so `config.json` is verified by
            // whatever the listing itself publishes for it: a small text
            // file like this normally carries no sha256, only its git blob
            // id (same fallback `whole_repo_file` uses for a whole-repo
            // Model's own non-LFS files) — unlike the weight file above,
            // which still goes through `job_files`'s stricter sha256-only
            // check.
            if w.format == ModelFormat::Safetensors
                && !job_files.iter().any(|f| f.path == "config.json")
                && let Some(cfg) = r.files.iter().find(|f| f.path == "config.json")
            {
                let (sha256, git_sha1) = match &cfg.sha256 {
                    Some(s) => (s.to_ascii_lowercase(), None),
                    None => (
                        String::new(),
                        Some(
                            cfg.git_sha1
                                .clone()
                                .ok_or(StartError::ChecksumUnavailable)?,
                        ),
                    ),
                };
                job_files.push(JobFile {
                    path: cfg.path.clone(),
                    size_bytes: cfg.size_bytes,
                    sha256,
                    git_sha1,
                    direct_url: false,
                    save_as: None,
                });
            }
            (r.id, pinned, r.architecture, job_files, key)
        }
        ModelLocation::Url { url, sha256, .. } => {
            let f = source.url_file(url).await.map_err(StartError::Source)?;
            let sha256 = sha256
                .clone()
                .or(f.sha256)
                .ok_or(StartError::ChecksumUnavailable)?;
            let file = JobFile {
                path: url.clone(),
                size_bytes: f.size_bytes,
                sha256: sha256.to_ascii_lowercase(),
                git_sha1: None,
                direct_url: true,
                save_as: None,
            };
            let key = super::file_name(url);
            (url.clone(), String::new(), None, vec![file], key)
        }
    };
    let mut files = files;
    let mut key = key;
    if let Some(name) = w.location.save_as() {
        if files.len() != 1 {
            return Err(StartError::FormatUnsupported(
                "`save_as` names one file, but this Model has several".into(),
            ));
        }
        files[0].save_as = Some(name.to_owned());
        key = name.to_owned();
    }
    Ok(Job {
        id: String::new(),
        repo_id,
        revision,
        // The location's `kind` is the Model Source its bytes come from
        // (EC-01); a direct URL has no source of its own, so it keeps
        // the primary adapter to fetch it with.
        source: w
            .location
            .source_name()
            .unwrap_or(crate::model_source::SourceName::Huggingface),
        architecture: w.architecture.clone().or(architecture),
        model_name: model_name(&key),
        family: w.family,
        format: w.format,
        quantization: quantization_from_name(&key),
        files,
        state: DownloadState::Queued,
        error: None,
        model_id: None,
        downloaded_bytes: 0,
        paired: Some(w.paired),
        drafter: w.drafter,
        built_in_speculative: w.built_in_speculative,
        vision: w.vision,
        kv_shape: w.kv_shape,
        projector: None,
    })
}

/// A safetensors Paired Model (ticket 03): the whole Hugging Face repo at its
/// pinned revision, every file kept at its path inside the Model's folder
/// (the runtime reads the repo's own layout). Each file is verified against
/// the repo's root `SHA256SUMS`; a file that the listing hashes but the
/// checksums file doesn't mention is refused, and so is a checksums line
/// that disagrees with the listing. Hidden files (`.gitattributes`) are git
/// metadata, not part of the Model, and are not downloaded.
async fn whole_repo_job(source: &dyn ModelSource, w: Wanted) -> Result<Job, StartError> {
    let (repo_id, pinned) = match &w.location {
        ModelLocation::Huggingface {
            repo,
            path,
            revision,
            ..
        } => {
            if !path.is_empty() {
                return Err(StartError::FormatUnsupported(
                    "a safetensors Paired Model is the whole repo: its source names no `path`"
                        .into(),
                ));
            }
            (repo.as_str(), revision.as_str())
        }
        ModelLocation::Url { .. } => {
            return Err(StartError::FormatUnsupported(
                "a safetensors Paired Model is a whole Hugging Face repo".into(),
            ));
        }
    };
    // `main` means "whatever the repo's own latest is" (repo()); any other
    // pin is an exact commit, fetched directly at that revision (repo_at())
    // rather than comparing against the repo's current latest -- a repo
    // that has moved on since the manifest was written must not break a
    // download of the exact bytes the manifest actually pinned.
    let r = if pinned == "main" {
        source.repo(repo_id).await.map_err(StartError::Source)?
    } else {
        source
            .repo_at(repo_id, pinned)
            .await
            .map_err(StartError::Source)?
    };
    let revision = if pinned == "main" {
        r.revision.clone()
    } else {
        pinned.to_owned()
    };

    // The repo's own checksums, read at the pinned revision and checked
    // against the git blob id the listing publishes for them — an extra
    // cross-check some publishers' tooling adds (Eliovp's repos: SPEC's own
    // `SHA256SUMS` convention), never required by the documented Model
    // Source contract (docs/dev/engine-manifests.md "Model Sources": the
    // listing's own `lfs.sha256`/git blob id is already a full checksum per
    // file). Most publishers — including the official, upstream repo this
    // Family's main Paired Model points at — never publish one at all, so
    // its absence here falls back to trusting the listing directly in
    // `whole_repo_file`, the same as every other download path already does.
    let sums_file = r.files.iter().find(|f| f.path == "SHA256SUMS");
    let published = match sums_file {
        Some(sums_file) => {
            let sums_bytes = read_small(source, &r.id, &revision, &sums_file.path).await?;
            if let Some(want) = &sums_file.git_sha1 {
                let got = git_blob_id(&sums_bytes);
                if &got != want {
                    return Err(StartError::ChecksumsDisagree(format!(
                        "SHA256SUMS is {got} at the pinned revision, but the listing says {want}"
                    )));
                }
            }
            parse_sums(&sums_bytes)?
        }
        None => HashMap::new(),
    };

    let mut files = Vec::new();
    for f in r.files.iter().filter(|f| !is_hidden(&f.path)) {
        if !is_safe_path(&f.path) {
            return Err(StartError::FormatUnsupported(format!(
                "{} is not a path Dalinar will store",
                f.path
            )));
        }
        files.push(whole_repo_file(f, &published)?);
    }
    let architecture = w.architecture.clone().or(r.architecture.clone());
    Ok(Job {
        id: String::new(),
        repo_id: r.id.clone(),
        revision,
        source: w
            .location
            .source_name()
            .unwrap_or(crate::model_source::SourceName::Huggingface),
        architecture,
        model_name: w.name.clone(),
        family: w.family,
        format: crate::library::Format::Safetensors,
        quantization: None,
        files,
        state: DownloadState::Queued,
        error: None,
        model_id: None,
        downloaded_bytes: 0,
        paired: Some(w.paired),
        drafter: None,
        built_in_speculative: w.built_in_speculative,
        vision: w.vision,
        kv_shape: w.kv_shape,
        projector: None,
    })
}

/// One repo file as a job file: its SHA-256 from the checksums file (the
/// listing must not contradict it), from the listing's own `lfs.sha256`
/// when no checksums file lists it (no `SHA256SUMS` published at all, or
/// one that exists but omits this file), or its git blob id for a small
/// file neither source checksums. Stored at its path in the folder.
fn whole_repo_file(
    f: &SourceFile,
    published: &HashMap<String, String>,
) -> Result<JobFile, StartError> {
    let (sha256, git_sha1) = match published.get(&f.path) {
        Some(sum) => {
            if f.sha256.as_deref().is_some_and(|l| l != sum) {
                return Err(StartError::ChecksumsDisagree(format!(
                    "{}: SHA256SUMS publishes {sum}, but the listing publishes {}",
                    f.path,
                    f.sha256.as_deref().unwrap_or_default()
                )));
            }
            (sum.clone(), None)
        }
        None => match (&f.sha256, &f.git_sha1) {
            (Some(l), _) => (l.to_ascii_lowercase(), None),
            (None, Some(blob)) => (String::new(), Some(blob.clone())),
            (None, None) => return Err(StartError::ChecksumUnavailable),
        },
    };
    Ok(JobFile {
        path: f.path.clone(),
        size_bytes: f.size_bytes,
        sha256,
        git_sha1,
        direct_url: false,
        save_as: Some(f.path.clone()),
    })
}

/// Hidden files and folders (`.gitattributes`, `.cache/…`) are git metadata.
fn is_hidden(path: &str) -> bool {
    path.split('/').any(|c| c.starts_with('.'))
}

/// A repo path Dalinar can store inside a Model's folder: relative, no
/// empty, `.` or `..` parts, no backslashes.
fn is_safe_path(path: &str) -> bool {
    !path.contains('\\')
        && !path.is_empty()
        && path
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

/// Parse a `SHA256SUMS` file: `<sha256>  ./<path>` per line (`sha256sum`
/// output: the `./` prefix and a `*` binary marker are optional). A line that
/// isn't a SHA-256 or a path that appears twice refuses the whole file.
fn parse_sums(text: &[u8]) -> Result<HashMap<String, String>, StartError> {
    let text = std::str::from_utf8(text)
        .map_err(|_| StartError::ChecksumsDisagree("SHA256SUMS is not text".into()))?;
    let mut out = HashMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (hash, path) = line.split_once(char::is_whitespace).ok_or_else(|| {
            StartError::ChecksumsDisagree(format!("SHA256SUMS line has no path: {line}"))
        })?;
        let hash = hash.to_ascii_lowercase();
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(StartError::ChecksumsDisagree(format!(
                "SHA256SUMS line is not a SHA-256: {line}"
            )));
        }
        let path = path
            .trim_start()
            .trim_start_matches('*')
            .trim_start_matches("./")
            .to_owned();
        if out.insert(path.clone(), hash).is_some() {
            return Err(StartError::ChecksumsDisagree(format!(
                "SHA256SUMS lists {path} twice"
            )));
        }
    }
    Ok(out)
}

/// A small file of a pinned repo, read whole (for its checksums).
async fn read_small(
    source: &dyn ModelSource,
    repo_id: &str,
    revision: &str,
    path: &str,
) -> Result<Vec<u8>, StartError> {
    let mut stream = source
        .download(FileRequest {
            repo_id,
            revision,
            path,
            offset: 0,
            token: None,
        })
        .await
        .map_err(StartError::Source)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.bytes.next().await {
        let chunk = chunk.map_err(StartError::Source)?;
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX_SUMS_BYTES {
            return Err(StartError::ChecksumsDisagree(format!(
                "{path} is larger than a checksums file can be"
            )));
        }
    }
    Ok(bytes)
}

/// The git blob id of `content` (SHA-1 of `blob <len>\0` then the bytes).
fn git_blob_id(content: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(format!("blob {}\0", content.len()).as_bytes());
    h.update(content);
    crate::files::hex(&h.finalize())
}
