//! Recognizing Models and their Model Family in a source repo's files.

use super::{SourceFile, SourceRepo};
use crate::library::naming::{
    is_gguf, is_projector, is_safetensors, is_sidecar, is_support_file, model_name,
    quantization_from_name, split_shard,
};
use crate::library::{Family, Format};

/// One Model offered by a source repo: a single format and quantization,
/// possibly split into several shard files.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceModel {
    /// e.g. `Qwen3.6-27B-Q4_K_M` (file name without shard suffix and extension).
    pub name: String,
    pub family: Family,
    pub format: Format,
    pub quantization: Option<String>,
    /// Every file of the Model, in shard order. The first holds the metadata
    /// and identifies the Model in requests.
    pub files: Vec<SourceFile>,
    /// The Vision Projector offered next to the Model in the repo, if any
    /// (17). It is not a Model, but it downloads with one.
    pub projector: Option<SourceFile>,
}

impl SourceModel {
    pub fn size_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size_bytes).sum()
    }

    /// The path that identifies this Model in its repo (its first file).
    pub fn primary_path(&self) -> &str {
        &self.files[0].path
    }
}

/// The Models in a repo, in file order. Only GGUF Models for now; Vision
/// Projectors and other sidecar files are not Models.
pub fn models_in(repo: &SourceRepo) -> Vec<SourceModel> {
    let family = family_of(repo);
    let mut models: Vec<(String, SourceModel)> = Vec::new();
    for file in &repo.files {
        let format = if is_gguf(&file.path) {
            Format::Gguf
        } else if is_safetensors(&file.path) {
            Format::Safetensors
        } else {
            continue;
        };
        if is_sidecar(&file.path) {
            continue;
        }
        let (key, _) = split_shard(&file.path);
        if let Some(entry) = models.iter_mut().find(|(k, _)| *k == key) {
            entry.1.files.push(file.clone());
            continue;
        }
        models.push((
            key.clone(),
            SourceModel {
                name: model_name(&key),
                family: family.clone(),
                format,
                quantization: quantization_from_name(&key),
                files: vec![file.clone()],
                projector: None,
            },
        ));
    }
    for (_, m) in &mut models {
        m.files
            .sort_by_key(|f| split_shard(&f.path).1.map_or(0, |(no, _)| no));
        // A Vision Projector in the Model's folder belongs to it (17).
        m.projector = repo
            .files
            .iter()
            .find(|f| is_projector(&f.path) && parent_dir(&f.path) == parent_dir(&m.files[0].path))
            .cloned();
    }
    models.into_iter().map(|(_, m)| m).collect()
}

/// The small files a safetensors Model needs next to its shards to be
/// loadable (`config.json`, the tokenizer, the generation config, the shard
/// index, chat template, custom code): every non-hidden text-ish file in the
/// Model's folder (SPEC-C-1). Another format's weights, READMEs and images
/// stay behind. A GGUF Model carries all of this in its header: none.
pub fn support_files(repo: &SourceRepo, model: &SourceModel) -> Vec<SourceFile> {
    if model.format != Format::Safetensors {
        return vec![];
    }
    let dir = parent_dir(model.primary_path());
    repo.files
        .iter()
        .filter(|f| parent_dir(&f.path) == dir)
        .filter(|f| is_support_file(&f.path))
        .filter(|f| !model.files.iter().any(|m| m.path == f.path))
        .cloned()
        .collect()
}

/// The folder a repo path sits in (`Q8_0/x.gguf` → `Q8_0`, `x.gguf` → ``).
fn parent_dir(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// The Model Family a repo's Models belong to. Strongest evidence first:
/// the repo's `base_model` tags (the root of a quantization), then the repo
/// itself with its format suffix (`-GGUF`) removed.
pub fn family_of(repo: &SourceRepo) -> Family {
    let tagged = |prefix: &str| {
        repo.tags
            .iter()
            .find_map(|t| t.strip_prefix(prefix))
            .filter(|b| !b.is_empty() && !b.contains(':'))
    };
    let base = tagged("base_model:quantized:")
        .or_else(|| tagged("base_model:finetune:"))
        .or_else(|| tagged("base_model:adapter:"))
        .or_else(|| tagged("base_model:merge:"))
        .or_else(|| tagged("base_model:"));
    if let Some(base) = base {
        return Family::from_id(base);
    }
    let (owner, name) = repo.id.split_once('/').unwrap_or(("", &repo.id));
    let name = strip_format_suffix(name);
    if owner.is_empty() {
        Family::from_id(name)
    } else {
        Family::from_id(&format!("{owner}/{name}"))
    }
}

fn strip_format_suffix(name: &str) -> &str {
    for suffix in ["-gguf", "_gguf", ".gguf"] {
        let n = name.len().saturating_sub(suffix.len());
        if n > 0 && name.is_char_boundary(n) && name[n..].eq_ignore_ascii_case(suffix) {
            return &name[..n];
        }
    }
    name
}
