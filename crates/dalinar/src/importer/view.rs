//! The JSON shape of Import: the scan result, the import request, and the
//! result of an import.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::library::Format;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScanView {
    /// The folder that was scanned.
    pub root: PathBuf,
    /// The Models found, by path.
    pub models: Vec<ScannedModel>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScannedModel {
    /// Every file of the Model, absolute, in shard order. The first holds
    /// the metadata.
    pub files: Vec<PathBuf>,
    pub size_bytes: u64,
    pub format: Format,
    pub architecture: Option<String>,
    pub quantization: Option<String>,
    /// Suggested Model name (file name without extension or shards).
    pub name: String,
    pub family: FamilyGuess,
}

/// The guessed Model Family, with whether the user must confirm it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FamilyGuess {
    pub id: String,
    pub name: String,
    pub needs_confirmation: bool,
}

/// A Family the user confirmed or corrected, sent back with an import.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FamilyInput {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ImportRequest {
    /// The Models the user chose from the scan.
    pub models: Vec<ImportItem>,
    /// Delete the originals after a verified copy. Off by default.
    #[serde(default)]
    pub delete_originals: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ImportItem {
    /// The Model's files, absolute, in shard order — as the scan reported.
    pub files: Vec<PathBuf>,
    /// The Model name to give it in the Library.
    pub name: String,
    /// The Family, confirmed or corrected. Omit it with `unverified: true`
    /// to import under the guess, marked unverified.
    #[serde(default)]
    pub family: Option<FamilyInput>,
    /// Skip confirming an unsure Family guess: the Model stays usable with
    /// its identity uncertain.
    #[serde(default)]
    pub unverified: bool,
}

/// Every import since the service started (`GET /api/imports`, the
/// `imports` topic).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportsView {
    pub imports: Vec<ImportJobView>,
}

/// One import: what `POST /api/import` answers (202) and how it goes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportJobView {
    pub id: String,
    pub state: ImportState,
    pub model_count: usize,
    /// Every byte of every chosen Model.
    pub total_bytes: u64,
    /// Originals read for their checksums (duplicate check, then verify).
    pub hashed_bytes: u64,
    /// Bytes copied into the Library's staging area (a duplicate counts as
    /// done without a copy).
    pub copied_bytes: u64,
    /// Copied bytes re-read and checked against the originals.
    pub verified_bytes: u64,
    /// The Model being imported now.
    pub current: Option<String>,
    /// The Models that made it so far, in request order.
    pub imported: Vec<ImportedModel>,
    pub error: Option<ImportError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportState {
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportError {
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportedModel {
    /// The Library Model's id — the existing one's, when `duplicate`.
    pub id: String,
    pub name: String,
    pub family_id: String,
    /// Contents already in the Library: nothing was copied again.
    pub duplicate: bool,
    /// Whether the original files were deleted.
    pub deleted_originals: bool,
}
