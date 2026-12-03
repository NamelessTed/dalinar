//! Model Source adapter: where Models are found and downloaded from.
//!
//! The outside world (Hugging Face's HTTP API, and the direct URLs an
//! Engine Manifest may name for its Paired Models) is reached only through
//! the [`ModelSource`] trait. The real adapter is [`huggingface::HuggingFace`];
//! tests use `dalinar_testkit::FakeModelSource`.
//!
//! The adapter only reports what the source publishes: repos, their files,
//! sizes and checksums, and the bytes of a file. Recognizing Models and
//! Model Families in those files ([`models`]), verifying checksums and
//! laying files out in the Model Library happen in Dalinar's own modules, so
//! every source behaves the same.

use bytes::Bytes;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use serde::{Deserialize, Serialize};

pub mod huggingface;
pub mod models;
pub mod search;

/// The name of a Model Source Dalinar speaks to (EC-01, 59). A manifest's
/// `[sources]` entries name one of these; the resolution rules
/// (name→id, file listing, checksums) are Dalinar's adapters in this
/// module, documented in `docs/dev/engine-manifests.md`.
///
/// Ticket 59 ratified Hugging Face as the only Model Source: the four
/// non-canonical adapters researched for EC-01 (an Hugging Face mirror,
/// ModelScope, Civitai, OCI `ai/*` repos) shipped with no manifest ever
/// referencing them, so they were removed rather than bundled. Adding a
/// source back is still data via this enum, same as EC-01 intended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceName {
    /// Hugging Face Hub (`https://huggingface.co`), the only Model Source.
    Huggingface,
}

impl SourceName {
    /// The name as it appears in manifests, downloads and the API.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Huggingface => "huggingface",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "huggingface" => Some(Self::Huggingface),
            _ => None,
        }
    }

    /// Only Hugging Face itself ever gets the Hugging Face token: the
    /// token is Hugging Face's account.
    pub fn takes_huggingface_token(self) -> bool {
        self == Self::Huggingface
    }

    /// The built-in origin Dalinar uses for this source when the manifest
    /// gives no `base_url` (EC-01).
    pub fn built_in_base_url(self) -> &'static str {
        match self {
            Self::Huggingface => "https://huggingface.co",
        }
    }
}

/// One repository at a Model Source, pinned to a revision.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceRepo {
    /// Canonical repo id, e.g. `unsloth/Qwen3.6-27B-GGUF`.
    pub id: String,
    /// The commit the file list below belongs to. Downloads use it so files
    /// cannot change underneath a download.
    pub revision: String,
    /// Source tags, e.g. `gguf`, `base_model:quantized:Qwen/Qwen3.6-27B`.
    pub tags: Vec<String>,
    /// Model architecture as reported by the source (e.g. `qwen3`), if any.
    pub architecture: Option<String>,
    /// Whether downloading needs an account that accepted the repo's terms.
    pub gated: bool,
    pub files: Vec<SourceFile>,
}

/// One file in a [`SourceRepo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    /// Path inside the repo, e.g. `Q8_0/Qwen3.6-27B-Q8_0-00001-of-00002.gguf`.
    pub path: String,
    pub size_bytes: u64,
    /// SHA-256 of the content (lowercase hex), when the source publishes it.
    pub sha256: Option<String>,
    /// For a file kept in git rather than LFS (small text files: configs,
    /// tokenizers, READMEs), its git blob id: the SHA-1 of
    /// `blob <size>\0<content>`. How a checkpoint's non-LFS files are
    /// verified (28).
    pub git_sha1: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceErrorKind {
    /// The repo, revision or file does not exist (or is private).
    NotFound,
    /// The repo is gated and no Hugging Face token was given.
    TokenRequired,
    /// The repo is gated and the source did not accept the token given
    /// (invalid, expired or revoked).
    TokenRejected,
    /// The repo is gated and the token's account has not accepted its
    /// licence (or its access request is still pending or was refused).
    LicenseRequired,
    /// The source could not be reached or failed (network, rate limit, 5xx).
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceError {
    pub kind: SourceErrorKind,
    pub message: String,
}

impl SourceError {
    pub fn new(kind: SourceErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(SourceErrorKind::NotFound, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(SourceErrorKind::Unavailable, message)
    }

    /// Whether trying again later may succeed (network trouble), as opposed
    /// to an answer that won't change by itself.
    pub fn is_transient(&self) -> bool {
        self.kind == SourceErrorKind::Unavailable
    }
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SourceError {}

/// The bytes of one file, in order. An `Err` item means the transfer broke.
pub type ByteStream = BoxStream<'static, Result<Bytes, SourceError>>;

/// What [`ModelSource::download`] fetches. Deliberately not `Debug`: it
/// carries the Hugging Face token, which is never logged.
#[derive(Clone, Copy)]
pub struct FileRequest<'a> {
    pub repo_id: &'a str,
    pub revision: &'a str,
    pub path: &'a str,
    /// The first byte wanted: 0 for a new transfer, the bytes already on
    /// disk when resuming.
    pub offset: u64,
    /// Hugging Face access token for gated repos. Sent to Hugging Face
    /// only, and only for this download.
    pub token: Option<&'a str>,
}

/// The bytes of a file from [`FileStream::offset`] on.
pub struct FileStream {
    /// Where `bytes` start in the file. Equal to the requested offset when
    /// the source resumed, 0 when it can only send the whole file.
    pub offset: u64,
    pub bytes: ByteStream,
}

/// Outside-world seam for finding and downloading Models.
pub trait ModelSource: Send + Sync + 'static {
    /// Which Model Source this adapter is (EC-01): downloads and searches
    /// route by it, and Library records keep it as provenance.
    fn source_name(&self) -> SourceName;

    /// Repos matching a free-text query, most relevant first, each with its
    /// file list. `format` (Discover filtered to safetensors, 33): the format
    /// the caller wants, or `None` when the caller named none. One method
    /// answers both asks — a source with a format filter narrows its query to
    /// it, a source without one ignores it and answers everything, which stays
    /// correct because the caller keeps only the wanted format's Models.
    fn search<'a>(
        &'a self,
        query: &'a str,
        format: Option<crate::library::Format>,
    ) -> BoxFuture<'a, Result<Vec<SourceRepo>, SourceError>>;

    /// One repo (at its latest revision) with its file list.
    fn repo<'a>(&'a self, repo_id: &'a str) -> BoxFuture<'a, Result<SourceRepo, SourceError>>;

    /// One repo at a pinned commit, with the file list of that commit (ticket
    /// 04: a base model's files at the revision a manifest names). A source
    /// that can't list a commit refuses it.
    fn repo_at<'a>(
        &'a self,
        repo_id: &'a str,
        revision: &'a str,
    ) -> BoxFuture<'a, Result<SourceRepo, SourceError>> {
        let _ = (repo_id, revision);
        Box::pin(async {
            Err(SourceError::not_found(
                "this Model Source can't list a repo at a pinned revision",
            ))
        })
    }

    /// Stream the content of a file at a pinned revision, from
    /// `request.offset` on when the source can resume.
    fn download<'a>(
        &'a self,
        request: FileRequest<'a>,
    ) -> BoxFuture<'a, Result<FileStream, SourceError>>;

    /// A file at a direct URL outside Hugging Face (a Paired Model's
    /// release asset, say; 16): its size, as the server reports it.
    /// `sha256` is `None` unless the server publishes one; the Engine
    /// Manifest carries the checksum such files are verified against.
    fn url_file<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<SourceFile, SourceError>>;

    /// Stream a file at a direct URL from `offset` on when the server can
    /// resume. No token of any kind is ever sent with it.
    fn download_url<'a>(
        &'a self,
        url: &'a str,
        offset: u64,
    ) -> BoxFuture<'a, Result<FileStream, SourceError>>;
}
