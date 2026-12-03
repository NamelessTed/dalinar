//! A Model Source serving small in-memory repos, changeable while running.
//!
//! ```ignore
//! let source = FakeModelSource::new().with(
//!     FakeRepo::new("unsloth/Qwen3.6-27B-GGUF")
//!         .base_model("Qwen/Qwen3.6-27B")
//!         .gguf("Qwen3.6-27B-Q4_K_M.gguf", gguf("qwen3").file_type(15)),
//! );
//! source.corrupt("unsloth/Qwen3.6-27B-GGUF", "Qwen3.6-27B-Q4_K_M.gguf");
//! ```
//!
//! Published checksums are the SHA-256 of each file's content, as Hugging
//! Face publishes them. `corrupt` and `interrupt` change what is *served*
//! without changing what is published.
//!
//! Downloads resume like Hugging Face's: a request with an offset gets the
//! file from that byte on. Gated repos behave like the Hub: no token →
//! token required; a token the fake doesn't know → rejected; a known token
//! whose account hasn't accepted the repo's licence → licence required.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use std::time::Duration;

use dalinar::model_source::{
    FileRequest, FileStream, ModelSource, SourceError, SourceErrorKind, SourceFile, SourceRepo,
};
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::gguf::Gguf;

/// Chunk size the fake streams files in, so progress has several steps.
pub const CHUNK: usize = 1024;

/// One repo for the fake to serve.
#[derive(Debug, Clone)]
pub struct FakeRepo {
    pub id: String,
    pub revision: String,
    pub tags: Vec<String>,
    pub architecture: Option<String>,
    pub gated: bool,
    /// Tokens whose account accepted the licence of this (gated) repo.
    pub licensed_tokens: Vec<String>,
    /// Path → content.
    pub files: Vec<(String, Bytes)>,
}

impl FakeRepo {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            revision: format!("{:040x}", fnv(id)),
            tags: vec!["gguf".into()],
            architecture: None,
            gated: false,
            licensed_tokens: vec![],
            files: vec![],
        }
    }

    pub fn tag(mut self, tag: &str) -> Self {
        self.tags.push(tag.to_owned());
        self
    }

    /// Mark the repo as a quantization of `base` (the tags Hugging Face
    /// derives from a model card's `base_model`).
    pub fn base_model(self, base: &str) -> Self {
        self.tag(&format!("base_model:{base}"))
            .tag(&format!("base_model:quantized:{base}"))
    }

    /// The architecture the source reports in its repo metadata.
    pub fn architecture(mut self, arch: &str) -> Self {
        self.architecture = Some(arch.to_owned());
        self
    }

    /// Downloads need a token whose account accepted the licence.
    pub fn gated(mut self) -> Self {
        self.gated = true;
        self
    }

    /// The account of `token` has accepted this gated repo's licence (the
    /// token is then a valid one).
    pub fn license_accepted_by(mut self, token: &str) -> Self {
        self.licensed_tokens.push(token.to_owned());
        self
    }

    pub fn file(mut self, path: &str, content: impl Into<Bytes>) -> Self {
        self.files.push((path.to_owned(), content.into()));
        self
    }

    pub fn gguf(self, path: &str, file: Gguf) -> Self {
        self.file(path, file.bytes())
    }

    /// The content of `path` (panics if missing).
    pub fn content(&self, path: &str) -> Bytes {
        self.files
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, c)| c.clone())
            .unwrap_or_else(|| panic!("{} has no file {path}", self.id))
    }

    fn to_source(&self) -> SourceRepo {
        SourceRepo {
            id: self.id.clone(),
            revision: self.revision.clone(),
            tags: self.tags.clone(),
            architecture: self.architecture.clone(),
            gated: self.gated,
            files: self
                .files
                .iter()
                .map(|(path, content)| SourceFile {
                    path: path.clone(),
                    size_bytes: content.len() as u64,
                    // Like Hugging Face: only LFS files (here: anything but
                    // small text files) have a published sha256.
                    sha256: is_lfs(path).then(|| sha256_hex(content)),
                    git_sha1: (!is_lfs(path)).then(|| git_blob_sha1(content)),
                })
                .collect(),
        }
    }
}

/// What the fake recorded about one download request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadCall {
    pub repo_id: String,
    pub revision: String,
    pub path: String,
    /// The byte the request asked to start at (0 = from the start).
    pub offset: u64,
    /// The Hugging Face token sent with it, if any.
    pub token: Option<String>,
}

impl DownloadCall {
    /// A request for the whole file without a token.
    pub fn new(repo_id: &str, revision: &str, path: &str) -> Self {
        Self {
            repo_id: repo_id.into(),
            revision: revision.into(),
            path: path.into(),
            offset: 0,
            token: None,
        }
    }
}

#[derive(Default)]
struct State {
    repos: Vec<FakeRepo>,
    /// Files at direct URLs (off-Hub Paired Models, 16): URL → content.
    urls: Vec<(String, Bytes)>,
    unavailable: Option<String>,
    corrupt: BTreeMap<(String, String), ()>,
    /// One-shot breaks: the next transfer of the file breaks at this byte.
    interrupt: BTreeMap<(String, String), u64>,
    /// Valid tokens that haven't accepted any licence.
    tokens: Vec<String>,
    /// From the n-th download request of a file on (1-based), answer with
    /// this error instead, until cleared.
    failing: BTreeMap<(String, String), (usize, SourceErrorKind)>,
    /// Pause between chunks (to watch progress in `dalinar-dev`).
    throttle: Option<Duration>,
    searches: Vec<String>,
    downloads: Vec<DownloadCall>,
}

#[derive(Clone)]
pub struct FakeModelSource {
    /// Which Model Source this fake serves as (EC-01). Default: Hugging
    /// Face, like every existing test.
    name: dalinar::model_source::SourceName,
    state: Arc<Mutex<State>>,
    /// While `true`, every download stops after its first chunk.
    hold: Arc<watch::Sender<bool>>,
}

impl Default for FakeModelSource {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeModelSource {
    /// A source with no repos.
    pub fn new() -> Self {
        Self {
            name: dalinar::model_source::SourceName::Huggingface,
            state: Arc::default(),
            hold: Arc::new(watch::channel(false).0),
        }
    }

    /// Serve the repos as a different Model Source (EC-01).
    pub fn named(mut self, name: dalinar::model_source::SourceName) -> Self {
        self.name = name;
        self
    }

    pub fn with(self, repo: FakeRepo) -> Self {
        self.add(repo);
        self
    }

    pub fn add(&self, repo: FakeRepo) {
        self.state.lock().unwrap().repos.push(repo);
    }

    /// Serve `content` at a direct URL (a release asset, say). Downloads
    /// of it are recorded with `repo_id` and `revision` empty and the URL
    /// as `path`.
    pub fn with_url(self, url: &str, content: impl Into<Bytes>) -> Self {
        self.state
            .lock()
            .unwrap()
            .urls
            .push((url.to_owned(), content.into()));
        self
    }

    /// What the fake serves at `url` (panics if nothing).
    pub fn url_content(&self, url: &str) -> Bytes {
        self.state
            .lock()
            .unwrap()
            .urls
            .iter()
            .find(|(u, _)| u == url)
            .map(|(_, c)| c.clone())
            .unwrap_or_else(|| panic!("nothing at {url}"))
    }

    /// A network drop on a direct URL, like [`Self::interrupt`].
    pub fn interrupt_url(&self, url: &str, at_byte: u64) {
        self.interrupt("", url, at_byte);
    }

    /// Serve different bytes for `path` than its published checksum.
    pub fn corrupt(&self, repo_id: &str, path: &str) {
        self.state
            .lock()
            .unwrap()
            .corrupt
            .insert((repo_id.into(), path.into()), ());
    }

    /// A network drop: the next transfer of `path` breaks when it reaches
    /// byte `at_byte` of the file. Later transfers go through.
    pub fn interrupt(&self, repo_id: &str, path: &str, at_byte: u64) {
        self.state
            .lock()
            .unwrap()
            .interrupt
            .insert((repo_id.into(), path.into()), at_byte);
    }

    /// From the `nth` download request of `path` on (1-based), answer with
    /// an error of `kind` (a token revoked mid-download, a file removed
    /// from the repo, ...) until [`Self::clear_failures`].
    pub fn fail_requests_from(&self, repo_id: &str, path: &str, nth: usize, kind: SourceErrorKind) {
        self.state
            .lock()
            .unwrap()
            .failing
            .insert((repo_id.into(), path.into()), (nth, kind));
    }

    pub fn clear_failures(&self) {
        self.state.lock().unwrap().failing.clear();
    }

    /// Make every request fail as if the source were unreachable, and break
    /// transfers in flight at their next chunk.
    pub fn go_offline(&self, message: &str) {
        self.state.lock().unwrap().unavailable = Some(message.to_owned());
    }

    pub fn go_online(&self) {
        self.state.lock().unwrap().unavailable = None;
    }

    /// A valid Hugging Face token whose account accepted no licences.
    pub fn valid_token(&self, token: &str) {
        self.state.lock().unwrap().tokens.push(token.to_owned());
    }

    /// Wait this long before each chunk after the first.
    pub fn throttle(&self, per_chunk: Duration) {
        self.state.lock().unwrap().throttle = Some(per_chunk);
    }

    /// Stall every download after its first chunk until [`Self::release`].
    pub fn hold_downloads(&self) {
        self.hold.send_replace(true);
    }

    pub fn release(&self) {
        self.hold.send_replace(false);
    }

    /// Every query passed to `search`, in order.
    pub fn searches(&self) -> Vec<String> {
        self.state.lock().unwrap().searches.clone()
    }

    /// Every file download requested, in order.
    pub fn downloads(&self) -> Vec<DownloadCall> {
        self.state.lock().unwrap().downloads.clone()
    }

    fn check_online(&self) -> Result<(), SourceError> {
        match &self.state.lock().unwrap().unavailable {
            Some(m) => Err(SourceError::unavailable(m.clone())),
            None => Ok(()),
        }
    }
}

impl ModelSource for FakeModelSource {
    fn source_name(&self) -> dalinar::model_source::SourceName {
        self.name
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        format: Option<dalinar::library::Format>,
    ) -> BoxFuture<'a, Result<Vec<SourceRepo>, SourceError>> {
        // The fake answers every format like the real sources that can't
        // filter: the caller keeps the wanted format's Models.
        let _ = format;
        Box::pin(async move {
            self.check_online()?;
            let mut s = self.state.lock().unwrap();
            s.searches.push(query.to_owned());
            let q = query.to_lowercase();
            Ok(s.repos
                .iter()
                .filter(|r| r.id.to_lowercase().contains(&q))
                .map(FakeRepo::to_source)
                .collect())
        })
    }

    fn repo<'a>(&'a self, repo_id: &'a str) -> BoxFuture<'a, Result<SourceRepo, SourceError>> {
        Box::pin(async move {
            self.check_online()?;
            let s = self.state.lock().unwrap();
            s.repos
                .iter()
                .find(|r| r.id == repo_id)
                .map(FakeRepo::to_source)
                .ok_or_else(|| SourceError::not_found(format!("no repo {repo_id}")))
        })
    }

    fn repo_at<'a>(
        &'a self,
        repo_id: &'a str,
        revision: &'a str,
    ) -> BoxFuture<'a, Result<SourceRepo, SourceError>> {
        Box::pin(async move {
            self.check_online()?;
            let s = self.state.lock().unwrap();
            s.repos
                .iter()
                .find(|r| r.id == repo_id && r.revision == revision)
                .map(FakeRepo::to_source)
                .ok_or_else(|| {
                    SourceError::not_found(format!("no repo {repo_id} at revision {revision}"))
                })
        })
    }

    fn download<'a>(
        &'a self,
        request: FileRequest<'a>,
    ) -> BoxFuture<'a, Result<FileStream, SourceError>> {
        Box::pin(async move {
            let FileRequest {
                repo_id,
                revision,
                path,
                offset,
                token,
            } = request;
            self.check_online()?;
            let mut s = self.state.lock().unwrap();
            s.downloads.push(DownloadCall {
                repo_id: repo_id.into(),
                revision: revision.into(),
                path: path.into(),
                offset,
                token: token.map(str::to_owned),
            });
            let key = (repo_id.to_owned(), path.to_owned());
            if let Some(&(nth, kind)) = s.failing.get(&key) {
                let n = s
                    .downloads
                    .iter()
                    .filter(|d| d.repo_id == repo_id && d.path == path)
                    .count();
                if n >= nth {
                    return Err(SourceError::new(
                        kind,
                        format!("{path}: the source refused ({kind:?})"),
                    ));
                }
            }
            let repo = s
                .repos
                .iter()
                .find(|r| r.id == repo_id && r.revision == revision)
                .ok_or_else(|| SourceError::not_found(format!("no {repo_id}@{revision}")))?;
            if repo.gated {
                let known = |t: &str| {
                    s.tokens.iter().any(|k| k == t)
                        || s.repos
                            .iter()
                            .any(|r| r.licensed_tokens.iter().any(|k| k == t))
                };
                let kind = match token {
                    None => Some(SourceErrorKind::TokenRequired),
                    Some(t) if !known(t) => Some(SourceErrorKind::TokenRejected),
                    Some(t) if !repo.licensed_tokens.iter().any(|k| k == t) => {
                        Some(SourceErrorKind::LicenseRequired)
                    }
                    Some(_) => None,
                };
                if let Some(kind) = kind {
                    return Err(SourceError::new(
                        kind,
                        format!("Access to model {repo_id} is restricted."),
                    ));
                }
            }
            let mut content = repo
                .files
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, c)| c.to_vec())
                .ok_or_else(|| SourceError::not_found(format!("no file {path}")))?;
            let key = (repo_id.to_owned(), path.to_owned());
            if s.corrupt.contains_key(&key) {
                let mid = content.len() / 2;
                content[mid] ^= 0xff;
            }
            drop(s);

            let start = offset.min(content.len() as u64);
            let content = Bytes::from(content);
            let transfer = Transfer {
                state: self.state.clone(),
                hold: self.hold.subscribe(),
                key,
                content,
                pos: start,
                first: true,
                broken: false,
            };
            let bytes = futures_util::stream::unfold(transfer, Transfer::next).boxed();
            Ok(FileStream {
                offset: start,
                bytes,
            })
        })
    }

    fn url_file<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<SourceFile, SourceError>> {
        Box::pin(async move { self.url_file_now(url) })
    }

    fn download_url<'a>(
        &'a self,
        url: &'a str,
        offset: u64,
    ) -> BoxFuture<'a, Result<FileStream, SourceError>> {
        Box::pin(async move { self.download_url_now(url, offset) })
    }
}

impl FakeModelSource {
    fn url_body(&self, url: &str) -> Result<Bytes, SourceError> {
        self.check_online()?;
        let s = self.state.lock().unwrap();
        s.urls
            .iter()
            .find(|(u, _)| u == url)
            .map(|(_, c)| c.clone())
            .ok_or_else(|| SourceError::not_found(format!("{url} answered 404 Not Found")))
    }

    fn url_file_now(&self, url: &str) -> Result<SourceFile, SourceError> {
        let content = self.url_body(url)?;
        Ok(SourceFile {
            path: url.to_owned(),
            size_bytes: content.len() as u64,
            sha256: None,
            git_sha1: None,
        })
    }

    fn download_url_now(&self, url: &str, offset: u64) -> Result<FileStream, SourceError> {
        self.check_online()?;
        self.state.lock().unwrap().downloads.push(DownloadCall {
            repo_id: String::new(),
            revision: String::new(),
            path: url.to_owned(),
            offset,
            token: None,
        });
        let content = self.url_body(url)?;
        let key = (String::new(), url.to_owned());
        let content = if self.state.lock().unwrap().corrupt.contains_key(&key) {
            let mut c = content.to_vec();
            let mid = c.len() / 2;
            c[mid] ^= 0xff;
            Bytes::from(c)
        } else {
            content
        };
        let start = offset.min(content.len() as u64);
        let transfer = Transfer {
            state: self.state.clone(),
            hold: self.hold.subscribe(),
            key,
            content,
            pos: start,
            first: true,
            broken: false,
        };
        Ok(FileStream {
            offset: start,
            bytes: futures_util::stream::unfold(transfer, Transfer::next).boxed(),
        })
    }
}

/// One transfer in flight, re-checking the fake's state before each chunk
/// so tests can break it mid-way.
struct Transfer {
    state: Arc<Mutex<State>>,
    hold: watch::Receiver<bool>,
    key: (String, String),
    content: Bytes,
    pos: u64,
    first: bool,
    broken: bool,
}

impl Transfer {
    async fn next(mut self) -> Option<(Result<Bytes, SourceError>, Self)> {
        if self.broken || self.pos >= self.content.len() as u64 {
            return None;
        }
        if !self.first {
            let _ = self.hold.wait_for(|held| !held).await;
            let throttle = self.state.lock().unwrap().throttle;
            if let Some(d) = throttle {
                tokio::time::sleep(d).await;
            }
        }
        self.first = false;
        let mut end = (self.pos + CHUNK as u64).min(self.content.len() as u64);
        let broken = {
            let mut s = self.state.lock().unwrap();
            match s.interrupt.get(&self.key).copied() {
                _ if s.unavailable.is_some() => true,
                Some(at) if at <= self.pos => {
                    s.interrupt.remove(&self.key);
                    true
                }
                Some(at) => {
                    end = end.min(at);
                    false
                }
                None => false,
            }
        };
        if broken {
            self.broken = true;
            return Some((
                Err(SourceError::unavailable("connection reset by peer")),
                self,
            ));
        }
        let chunk = self.content.slice(self.pos as usize..end as usize);
        self.pos = end;
        Some((Ok(chunk), self))
    }
}

/// A source with a few small repos for `dalinar-dev` and UI work: two
/// Qwen3.6-27B quantizers (one Family), a Gemma repo, `bad/Broken-GGUF`
/// whose file never matches its checksum, and a gated Llama repo whose
/// licence the token `hf_dalinar_dev` accepted (`hf_dalinar_nolicence` is
/// valid but didn't).
pub fn sample_source() -> FakeModelSource {
    use super::gguf::gguf;
    let source = FakeModelSource::new()
        .with(
            FakeRepo::new("unsloth/Qwen3.6-27B-GGUF")
                .base_model("Qwen/Qwen3.6-27B")
                .architecture("qwen3")
                .gguf(
                    "Qwen3.6-27B-Q4_K_M.gguf",
                    gguf("qwen3").file_type(15).filler(600_000),
                )
                .gguf("Qwen3.6-27B-UD-Q3_K_XL.gguf", gguf("qwen3").filler(450_000))
                .gguf(
                    "Q8_0/Qwen3.6-27B-Q8_0-00001-of-00002.gguf",
                    gguf("qwen3").filler(500_000),
                )
                .gguf(
                    "Q8_0/Qwen3.6-27B-Q8_0-00002-of-00002.gguf",
                    gguf("qwen3").filler(500_000),
                )
                .gguf("mmproj-F16.gguf", gguf("clip").filler(50_000)),
        )
        .with(
            FakeRepo::new("bartowski/Qwen_Qwen3.6-27B-GGUF")
                .base_model("Qwen/Qwen3.6-27B")
                .gguf(
                    "Qwen_Qwen3.6-27B-IQ4_XS.gguf",
                    gguf("qwen3").filler(520_000),
                ),
        )
        .with(
            FakeRepo::new("ggml-org/gemma-4-E2B-it-GGUF")
                .base_model("google/gemma-4-E2B-it")
                .gguf("gemma-4-E2B-it-Q8_0.gguf", gguf("gemma4").filler(300_000)),
        )
        .with(
            FakeRepo::new("bad/Broken-GGUF")
                .gguf("Broken-Q4_0.gguf", gguf("llama").filler(200_000)),
        );
    source.add(
        FakeRepo::new("meta-llama/Llama-3.2-1B-Instruct-GGUF")
            .base_model("meta-llama/Llama-3.2-1B-Instruct")
            .gated()
            .license_accepted_by("hf_dalinar_dev")
            .gguf(
                "Llama-3.2-1B-Instruct-Q4_K_M.gguf",
                gguf("llama").file_type(15).filler(400_000),
            ),
    );
    source.valid_token("hf_dalinar_nolicence");
    source.corrupt("bad/Broken-GGUF", "Broken-Q4_0.gguf");
    source.add(inkling_repo());
    source
}

/// Two of Radiance's Paired Models where its manifest says they are (28),
/// with stand-in bytes: the preconverted MiniCPM5-2B IQ8R, and the
/// LFM3-1.7B checkpoint its "Convert" rows start from.
pub fn radiance_repos() -> Vec<FakeRepo> {
    let mut rad = b"RAD\0stand-in radiance container".to_vec();
    rad.resize(300_000, 0x5a);
    vec![
        FakeRepo::new("StillDeadcode/minicpm5-2b-iq8r")
            .base_model("openbmb/MiniCPM5-2B")
            .file("README.md", "# MiniCPM5-2B IQ8R for Radiance")
            .file("minicpm5-2b-iq8r.rad", rad),
        FakeRepo::new("LiquidAI/LFM3-1.7B")
            .file("README.md", "# LFM3-1.7B")
            .file("config.json", "{\"model_type\": \"lfm3\"}")
            .file("model.safetensors", vec![7u8; 400_000]),
    ]
}

/// Where the fake Engine's manifest says its off-site Paired Model is.
pub const OFFSITE_URL: &str = "https://example.invalid/fake-offsite.gguf";

/// `unsloth/Inkling-2-Mini-GGUF` (27): the Inkling 2 Mini quants, its
/// DSpark Drafter, its Vision Projector, and the `Mainline_Support/`
/// copies with the `.gguf_file` extension, as the Unsloth manifest lists
/// them. The root files are the mainline `inkling2_loop` layout; the
/// `Mainline_Support/` copies are byte-identical.
pub fn inkling_repo() -> FakeRepo {
    use super::gguf::gguf;
    let target = || {
        gguf("inkling2_loop")
            .file_type(15)
            .u32("inkling2_loop.block_count", 24)
            .u32("inkling2_loop.attention.head_count", 32)
            .u32("inkling2_loop.attention.head_count_kv", 4)
            .u32("inkling2_loop.attention.key_length", 64)
            .u32("inkling2_loop.attention.value_length", 64)
            .u32("general.context_length", 1048576)
            .vocab(200_000)
            .filler(300_000)
    };
    FakeRepo::new("unsloth/Inkling-2-Mini-GGUF")
        .base_model("thinkingmachines/Inkling-2-Mini")
        .architecture("inkling2_loop")
        .gguf("Inkling-2-Mini-UD-Q4_K_XL.gguf", target())
        .gguf("Inkling-2-Mini-UD-Q3_K_XL.gguf", target().file_type(13))
        .gguf("mmproj-F16.gguf", gguf("clip").filler(50_000))
        .gguf(
            "dspark-Inkling-2-Mini-Q8_0.gguf",
            gguf("inkling2_dspark")
                .file_type(7)
                .u32("inkling2_dspark.block_count", 3)
                .filler(60_000),
        )
        .gguf(
            "Mainline_Support/Inkling-2-Mini-UD-Q4_K_XL.gguf_file",
            target(),
        )
        .gguf(
            "Mainline_Support/Inkling-2-Mini-UD-Q3_K_XL.gguf_file",
            target().file_type(13),
        )
}

/// The fake Engine's Paired Models (16) where its manifest says they are:
/// `dalinar-test/Fake-Tiny-GGUF` with the Fake Tiny Model, its Drafter and
/// its Vision Projector, and Fake Off-site at [`OFFSITE_URL`].
pub fn paired_source() -> FakeModelSource {
    use super::gguf::gguf;
    FakeModelSource::new()
        .with_url(
            OFFSITE_URL,
            gguf("llama").file_type(15).filler(4_000).bytes(),
        )
        .with(fake_tiny_repo())
}

/// `dalinar-test/Fake-Tiny-GGUF`: the fake Engine's Paired Model Fake Tiny,
/// its Drafter and its Vision Projector.
pub fn fake_tiny_repo() -> FakeRepo {
    use super::gguf::gguf;
    FakeRepo::new("dalinar-test/Fake-Tiny-GGUF")
        .gguf(
            "fake-tiny-Q4_K_M.gguf",
            gguf("llama").file_type(15).filler(6_000),
        )
        .gguf(
            "fake-tiny-draft-Q8_0.gguf",
            gguf("llama").file_type(7).filler(2_000),
        )
        .gguf("mmproj-F16.gguf", gguf("clip").filler(1_000))
}

/// Like Hugging Face: only LFS files (here: anything but small text files)
/// have a published sha256; the rest are verified by their git blob id.
fn is_lfs(path: &str) -> bool {
    // `SHA256SUMS` files are small text on Hugging Face too (no LFS pointer).
    let small_text = [".md", ".json", ".txt", ".jinja", ".py", "SHA256SUMS"];
    !small_text.iter().any(|ext| path.ends_with(ext)) && !path.starts_with('.')
}

/// A git blob id: SHA-1 of `blob <len>\0<content>` (Hugging Face's
/// `blobId` for a non-LFS file).
pub fn git_blob_sha1(data: &[u8]) -> String {
    use sha1::Sha1;
    let mut h = Sha1::new();
    h.update(format!("blob {}\0", data.len()).as_bytes());
    h.update(data);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Lowercase hex SHA-256, as Hugging Face publishes it (`lfs.sha256`).
pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn fnv(s: &str) -> u128 {
    let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
    for b in s.bytes() {
        h ^= u128::from(b);
        h = h.wrapping_mul(0x0000000001000000000000000000013B);
    }
    h
}
