//! The JSON shape of Model Source search results: Models grouped by Model
//! Family.

use serde::Serialize;

use super::SourceRepo;
use super::models::{SourceModel, models_in};
use crate::library::Format;

#[derive(Debug, Serialize)]
pub struct SearchView {
    pub query: String,
    /// (EC-01) Which Model Source answered, so the UI can label the
    /// results and offer the same source when it starts a download.
    pub source: String,
    /// Families in the order the source ranked their first repo.
    pub families: Vec<SearchFamilyView>,
}

#[derive(Debug, Serialize)]
pub struct SearchFamilyView {
    pub id: String,
    pub name: String,
    pub models: Vec<SearchModelView>,
}

#[derive(Debug, Serialize)]
pub struct SearchModelView {
    pub repo_id: String,
    /// The Model's first file; pass it with `repo_id` to `POST /api/downloads`.
    pub file: String,
    pub name: String,
    pub format: Format,
    pub quantization: Option<String>,
    pub architecture: Option<String>,
    pub size_bytes: u64,
    pub file_count: usize,
    pub gated: bool,
    /// Whether this exact Model is already in the Model Library.
    pub in_library: bool,
}

impl SearchView {
    /// Keep only the Models of `format`, and the Families that still have
    /// one.
    pub fn keep_format(&mut self, format: Format) {
        for f in &mut self.families {
            f.models.retain(|m| m.format == format);
        }
        self.families.retain(|f| !f.models.is_empty());
    }

    /// Group the Models of `repos` by Family. `in_library` tells whether a
    /// Model is already in the Library.
    pub fn new(
        query: &str,
        source: &str,
        repos: &[SourceRepo],
        in_library: impl Fn(&SourceModel) -> bool,
    ) -> Self {
        let mut families: Vec<SearchFamilyView> = Vec::new();
        for repo in repos {
            for m in models_in(repo) {
                let view = SearchModelView {
                    repo_id: repo.id.clone(),
                    file: m.primary_path().to_owned(),
                    name: m.name.clone(),
                    format: m.format,
                    quantization: m.quantization.clone(),
                    architecture: repo.architecture.clone(),
                    size_bytes: m.size_bytes(),
                    file_count: m.files.len(),
                    gated: repo.gated,
                    in_library: in_library(&m),
                };
                match families.iter_mut().find(|f| f.id == m.family.id) {
                    Some(f) => f.models.push(view),
                    None => families.push(SearchFamilyView {
                        id: m.family.id.clone(),
                        name: m.family.name.clone(),
                        models: vec![view],
                    }),
                }
            }
        }
        Self {
            query: query.to_owned(),
            source: source.to_owned(),
            families,
        }
    }
}
