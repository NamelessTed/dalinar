//! The real Model Source: the Hugging Face Hub HTTP API.
//!
//! - search: `GET /api/models?search=<q>&filter=gguf&sort=downloads&direction=-1&limit=N`,
//!   then each hit's file list.
//! - repo: `GET /api/models/<repo>?blobs=true` (`siblings[]` with `size` and
//!   `lfs.sha256`; `sha` is the commit the list belongs to).
//! - download: `GET /<repo>/resolve/<revision>/<path>`, following the
//!   redirect to the CDN by hand. `Range: bytes=<offset>-` resumes (the CDN
//!   answers 206). The token goes in `Authorization: Bearer` to the Hub's
//!   own origin only, never to the CDN the Hub redirects to.
//!
//! - direct URLs (an Engine Manifest's off-Hub Paired Models, 16): `HEAD`
//!   for the size, `GET` with `Range` to resume, redirects followed, never a
//!   token.
//!
//! Errors: `X-Error-Code: GatedRepo` means gated: with 401 a token is
//! missing (or, when one was sent, rejected), with 403 the account hasn't
//! accepted the licence. 404 and a bare 401 mean the repo or file doesn't
//! exist (or is private); anything else, and network failures, mean the
//! source is unavailable. See `research/huggingface.md` in the agent notes
//! for the probed responses.

use std::time::Duration;

use futures_util::future::{BoxFuture, join_all};
use futures_util::{StreamExt, TryStreamExt};
use reqwest::header::{CONTENT_RANGE, LOCATION, RANGE};
use reqwest::{Response, StatusCode, Url};
use serde::Deserialize;

use super::{
    FileRequest, FileStream, ModelSource, SourceError, SourceErrorKind, SourceFile, SourceName,
    SourceRepo,
};

pub const DEFAULT_BASE_URL: &str = "https://huggingface.co";

/// How many repos one search looks at (each costs one more API call).
const SEARCH_LIMIT: usize = 12;

/// Redirects followed for one file (Hub → CDN is one; renames add one).
const MAX_REDIRECTS: usize = 5;

pub struct HuggingFace {
    base: Url,
    /// Which [`SourceName`] this instance answers as (EC-01): always
    /// Hugging Face, the only Model Source (59).
    source: SourceName,
    client: reqwest::Client,
    /// For file downloads: follows no redirects by itself, so the token is
    /// only ever attached to requests to the Hub.
    files: reqwest::Client,
}

impl Default for HuggingFace {
    fn default() -> Self {
        Self::new()
    }
}

impl HuggingFace {
    pub fn new() -> Self {
        Self::with_base_url(DEFAULT_BASE_URL)
    }

    /// Point at another Hub-compatible server (tests use a local one).
    pub fn with_base_url(base: &str) -> Self {
        Self::build(base, crate::model_source::SourceName::Huggingface)
    }

    fn build(base: &str, source: SourceName) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(concat!("dalinar/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .build()
            .expect("HTTP client builds");
        let files = reqwest::Client::builder()
            .user_agent(concat!("dalinar/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client builds");
        Self {
            base: Url::parse(base).expect("valid Hugging Face base URL"),
            source,
            client,
            files,
        }
    }

    /// Whether `url` is the Hub itself (where the token may go).
    fn is_hub(&self, url: &Url) -> bool {
        url.origin() == self.base.origin()
    }

    fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("base URL can have a path")
            .pop_if_empty()
            .extend(segments.iter().flat_map(|s| s.split('/')));
        url
    }

    async fn get(&self, url: Url) -> Result<Response, SourceError> {
        let resp = self
            .client
            .get(url)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| SourceError::unavailable(format!("Hugging Face is unreachable: {e}")))?;
        check(resp, false).await
    }
}

/// `sent_token`: whether the request carried a token (tells "token
/// missing" from "token rejected" on a gated 401).
async fn check(resp: Response, sent_token: bool) -> Result<Response, SourceError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let code = resp
        .headers()
        .get("x-error-code")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let message = resp
        .headers()
        .get("x-error-message")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let message = message.unwrap_or_else(|| format!("Hugging Face answered {status}"));
    let kind = match (status, code.as_str()) {
        (StatusCode::FORBIDDEN, "GatedRepo") => SourceErrorKind::LicenseRequired,
        (_, "GatedRepo") if sent_token => SourceErrorKind::TokenRejected,
        (_, "GatedRepo") => SourceErrorKind::TokenRequired,
        (StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED, _) => SourceErrorKind::NotFound,
        _ => SourceErrorKind::Unavailable,
    };
    Err(SourceError::new(kind, message))
}

#[derive(Deserialize)]
struct SearchHit {
    id: String,
}

#[derive(Deserialize)]
struct RepoJson {
    id: String,
    sha: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    /// `false`, `"auto"` or `"manual"`.
    #[serde(default)]
    gated: serde_json::Value,
    gguf: Option<GgufJson>,
    #[serde(default)]
    siblings: Vec<Sibling>,
}

#[derive(Deserialize)]
struct GgufJson {
    architecture: Option<String>,
}

#[derive(Deserialize)]
struct Sibling {
    rfilename: String,
    size: Option<u64>,
    lfs: Option<Lfs>,
    /// The git blob id (`?blobs=true`); the content's for non-LFS files,
    /// the pointer file's for LFS ones.
    #[serde(rename = "blobId")]
    blob_id: Option<String>,
}

#[derive(Deserialize)]
struct Lfs {
    sha256: Option<String>,
    size: Option<u64>,
}

impl RepoJson {
    fn into_repo(self) -> Result<SourceRepo, SourceError> {
        let revision = self.sha.ok_or_else(|| {
            SourceError::unavailable(format!("Hugging Face gave no revision for {}", self.id))
        })?;
        Ok(SourceRepo {
            id: self.id,
            revision,
            tags: self.tags,
            architecture: self.gguf.and_then(|g| g.architecture),
            gated: !matches!(
                self.gated,
                serde_json::Value::Bool(false) | serde_json::Value::Null
            ),
            files: self
                .siblings
                .into_iter()
                .map(|s| SourceFile {
                    size_bytes: s.lfs.as_ref().and_then(|l| l.size).or(s.size).unwrap_or(0),
                    git_sha1: if s.lfs.is_none() {
                        s.blob_id.map(|h| h.to_ascii_lowercase())
                    } else {
                        None
                    },
                    sha256: s.lfs.and_then(|l| l.sha256).map(|h| h.to_ascii_lowercase()),
                    path: s.rfilename,
                })
                .collect(),
        })
    }
}

fn bad_json(what: &str, e: reqwest::Error) -> SourceError {
    SourceError::unavailable(format!("unexpected {what} from Hugging Face: {e}"))
}

impl ModelSource for HuggingFace {
    fn source_name(&self) -> crate::model_source::SourceName {
        self.source
    }

    /// The Hub's library filter: `gguf` or `safetensors` (Discover lists
    /// GGUF unless asked for safetensors; an unasked format defaults to GGUF).
    fn search<'a>(
        &'a self,
        query: &'a str,
        format: Option<crate::library::Format>,
    ) -> BoxFuture<'a, Result<Vec<SourceRepo>, SourceError>> {
        let filter = match format {
            Some(crate::library::Format::Safetensors) => "safetensors",
            _ => "gguf",
        };
        Box::pin(async move {
            let mut url = self.url(&["api", "models"]);
            url.query_pairs_mut()
                .append_pair("search", query)
                .append_pair("filter", filter)
                .append_pair("sort", "downloads")
                .append_pair("direction", "-1")
                .append_pair("limit", &SEARCH_LIMIT.to_string());
            let hits: Vec<SearchHit> = self
                .get(url)
                .await?
                .json()
                .await
                .map_err(|e| bad_json("search results", e))?;
            let repos = join_all(hits.iter().map(|h| self.repo(&h.id))).await;
            let mut out = Vec::new();
            for (hit, repo) in hits.iter().zip(repos) {
                match repo {
                    Ok(r) => out.push(r),
                    Err(e) => tracing::debug!("skipping {} in search results: {e}", hit.id),
                }
            }
            Ok(out)
        })
    }

    fn repo<'a>(&'a self, repo_id: &'a str) -> BoxFuture<'a, Result<SourceRepo, SourceError>> {
        Box::pin(async move {
            let mut url = self.url(&["api", "models", repo_id]);
            url.query_pairs_mut().append_pair("blobs", "true");
            let json: RepoJson = self
                .get(url)
                .await?
                .json()
                .await
                .map_err(|e| bad_json("repo info", e))?;
            json.into_repo()
        })
    }

    fn repo_at<'a>(
        &'a self,
        repo_id: &'a str,
        revision: &'a str,
    ) -> BoxFuture<'a, Result<SourceRepo, SourceError>> {
        Box::pin(async move {
            let mut url = self.url(&["api", "models", repo_id, "revision", revision]);
            url.query_pairs_mut().append_pair("blobs", "true");
            let json: RepoJson = self
                .get(url)
                .await?
                .json()
                .await
                .map_err(|e| bad_json("repo info", e))?;
            json.into_repo()
        })
    }

    fn download<'a>(
        &'a self,
        request: FileRequest<'a>,
    ) -> BoxFuture<'a, Result<FileStream, SourceError>> {
        Box::pin(async move {
            let unreachable = |e: reqwest::Error| {
                SourceError::unavailable(format!("Hugging Face is unreachable: {e}"))
            };
            let mut url = self.url(&[request.repo_id, "resolve", request.revision, request.path]);
            let mut sent_token;
            let mut hops = 0;
            let resp = loop {
                // No overall timeout: Models are many GB. Stalls surface as
                // connection errors.
                let mut req = self.files.get(url.clone());
                if request.offset > 0 {
                    req = req.header(RANGE, format!("bytes={}-", request.offset));
                }
                sent_token = false;
                if let Some(token) = request.token
                    && self.source.takes_huggingface_token()
                    && self.is_hub(&url)
                {
                    req = req.bearer_auth(token);
                    sent_token = true;
                }
                let resp = req.send().await.map_err(unreachable)?;
                if !resp.status().is_redirection() {
                    break resp;
                }
                hops += 1;
                let next = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|l| l.to_str().ok())
                    .and_then(|l| url.join(l).ok());
                match next {
                    Some(next) if hops <= MAX_REDIRECTS => url = next,
                    _ => {
                        return Err(SourceError::unavailable(format!(
                            "Hugging Face sent a bad redirect for {}",
                            request.path
                        )));
                    }
                }
            };
            let resp = check(resp, sent_token).await?;
            let offset = if resp.status() == StatusCode::PARTIAL_CONTENT {
                let start = resp
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(content_range_start);
                match start {
                    Some(start) if start == request.offset => start,
                    _ => {
                        return Err(SourceError::unavailable(format!(
                            "Hugging Face resumed {} at the wrong place",
                            request.path
                        )));
                    }
                }
            } else {
                // A plain 200: the whole file.
                0
            };
            Ok(FileStream {
                offset,
                bytes: resp
                    .bytes_stream()
                    .map_err(|e| SourceError::unavailable(format!("download broke off: {e}")))
                    .boxed(),
            })
        })
    }

    fn url_file<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<SourceFile, SourceError>> {
        Box::pin(self.head_url(url))
    }

    fn download_url<'a>(
        &'a self,
        url: &'a str,
        offset: u64,
    ) -> BoxFuture<'a, Result<FileStream, SourceError>> {
        Box::pin(self.get_url(url, offset))
    }
}

impl HuggingFace {
    fn url_unreachable(url: &str, e: reqwest::Error) -> SourceError {
        SourceError::unavailable(format!("{url} is unreachable: {e}"))
    }

    /// A non-success answer from a direct URL, as a [`SourceError`].
    fn url_error(url: &str, status: StatusCode) -> SourceError {
        let kind = match status {
            StatusCode::NOT_FOUND | StatusCode::GONE => SourceErrorKind::NotFound,
            _ => SourceErrorKind::Unavailable,
        };
        SourceError::new(kind, format!("{url} answered {status}"))
    }
}

/// Direct URLs (16): the shared client follows redirects (a release asset
/// redirects to its CDN) and never carries the Hugging Face token.
impl HuggingFace {
    pub(crate) async fn head_url(&self, url: &str) -> Result<SourceFile, SourceError> {
        let resp = self
            .client
            .head(url)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| Self::url_unreachable(url, e))?;
        if !resp.status().is_success() {
            return Err(Self::url_error(url, resp.status()));
        }
        let size = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| {
                SourceError::unavailable(format!("{url} doesn't say how big the file is"))
            })?;
        Ok(SourceFile {
            path: url.to_owned(),
            size_bytes: size,
            sha256: None,
            git_sha1: None,
        })
    }

    pub(crate) async fn get_url(&self, url: &str, offset: u64) -> Result<FileStream, SourceError> {
        let mut req = self.client.get(url);
        if offset > 0 {
            req = req.header(RANGE, format!("bytes={offset}-"));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| Self::url_unreachable(url, e))?;
        if !resp.status().is_success() {
            return Err(Self::url_error(url, resp.status()));
        }
        let start = if resp.status() == StatusCode::PARTIAL_CONTENT {
            resp.headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(content_range_start)
                .filter(|s| *s == offset)
                .ok_or_else(|| {
                    SourceError::unavailable(format!("{url} resumed at the wrong place"))
                })?
        } else {
            0
        };
        Ok(FileStream {
            offset: start,
            bytes: resp
                .bytes_stream()
                .map_err(|e| SourceError::unavailable(format!("download broke off: {e}")))
                .boxed(),
        })
    }
}

/// `bytes 1000-1999/5000` → 1000
fn content_range_start(v: &str) -> Option<u64> {
    v.strip_prefix("bytes ")?
        .split('-')
        .next()?
        .trim()
        .parse()
        .ok()
}
