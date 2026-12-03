//! The Release Source adapter: the private release location Self-Update
//! reads (23). A location holds, for each release, the package and its
//! `<package>.minisig`, plus a one-line `latest` file naming the newest
//! package. Nothing read here is trusted: names are validated by
//! [`PackageFile`], signatures by the trusted key.
//!
//! Real: [`DirectoryReleases`] (a local directory) and [`HttpsReleases`]
//! (an `https://` base URL). Tests use the testkit's `FakeReleases`.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use dalinar_release::signature::MAX_SIGNATURE_BYTES;
use dalinar_release::{PackageFile, ReleaseLocation};
use futures_util::future::BoxFuture;
use futures_util::stream::{BoxStream, StreamExt};
use tokio::io::AsyncReadExt;

/// The name of the index file at the location.
pub const LATEST: &str = "latest";

/// Largest `latest` file read.
const MAX_INDEX_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseErrorKind {
    /// The location answered, but the file isn't there.
    NotFound,
    /// The location can't be reached or read.
    Unavailable,
    /// Bigger than allowed.
    TooLarge,
}

#[derive(Debug, Clone)]
pub struct ReleaseError {
    pub kind: ReleaseErrorKind,
    pub message: String,
}

impl ReleaseError {
    pub fn new(kind: ReleaseErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// A package being downloaded.
pub struct ReleaseDownload {
    /// The size, when the location says.
    pub size: Option<u64>,
    pub bytes: BoxStream<'static, Result<Bytes, ReleaseError>>,
}

/// Outside-world seam: the private release location.
pub trait ReleaseSource: Send + Sync + 'static {
    /// The `latest` file's content (the newest package's file name).
    fn latest(&self) -> BoxFuture<'_, Result<String, ReleaseError>>;

    /// The `.minisig` of a package.
    fn signature<'a>(
        &'a self,
        package: &'a PackageFile,
    ) -> BoxFuture<'a, Result<String, ReleaseError>>;

    /// Stream a package's bytes.
    fn package<'a>(
        &'a self,
        package: &'a PackageFile,
    ) -> BoxFuture<'a, Result<ReleaseDownload, ReleaseError>>;
}

/// The real source for a configured location.
pub fn for_location(location: &ReleaseLocation) -> Arc<dyn ReleaseSource> {
    match location {
        ReleaseLocation::Directory(dir) => Arc::new(DirectoryReleases::new(dir.clone())),
        ReleaseLocation::Https(url) => Arc::new(HttpsReleases::new(url.clone())),
    }
}

fn text(bytes: Vec<u8>, what: &str) -> Result<String, ReleaseError> {
    String::from_utf8(bytes).map_err(|_| {
        ReleaseError::new(ReleaseErrorKind::Unavailable, format!("{what} is not text"))
    })
}

// ------------------------------------------------------------- directory

/// Releases in a local directory (or a mounted share).
pub struct DirectoryReleases {
    dir: PathBuf,
}

impl DirectoryReleases {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    async fn open(&self, name: &str) -> Result<tokio::fs::File, ReleaseError> {
        let path = self.dir.join(name);
        tokio::fs::File::open(&path).await.map_err(|e| {
            let kind = if e.kind() == std::io::ErrorKind::NotFound {
                ReleaseErrorKind::NotFound
            } else {
                ReleaseErrorKind::Unavailable
            };
            ReleaseError::new(kind, format!("{}: {e}", path.display()))
        })
    }

    async fn read_small(&self, name: &str, max: usize) -> Result<String, ReleaseError> {
        let file = self.open(name).await?;
        let mut buf = Vec::new();
        file.take(max as u64 + 1)
            .read_to_end(&mut buf)
            .await
            .map_err(|e| ReleaseError::new(ReleaseErrorKind::Unavailable, e.to_string()))?;
        if buf.len() > max {
            return Err(ReleaseError::new(
                ReleaseErrorKind::TooLarge,
                format!("{name} is larger than {max} bytes"),
            ));
        }
        text(buf, name)
    }
}

impl ReleaseSource for DirectoryReleases {
    fn latest(&self) -> BoxFuture<'_, Result<String, ReleaseError>> {
        Box::pin(self.read_small(LATEST, MAX_INDEX_BYTES))
    }

    fn signature<'a>(
        &'a self,
        package: &'a PackageFile,
    ) -> BoxFuture<'a, Result<String, ReleaseError>> {
        Box::pin(async move {
            self.read_small(&package.signature_name(), MAX_SIGNATURE_BYTES)
                .await
        })
    }

    fn package<'a>(
        &'a self,
        package: &'a PackageFile,
    ) -> BoxFuture<'a, Result<ReleaseDownload, ReleaseError>> {
        Box::pin(async move {
            let file = self.open(package.file_name()).await?;
            let size = file.metadata().await.ok().map(|m| m.len());
            let bytes = file_stream(file).boxed();
            Ok(ReleaseDownload { size, bytes })
        })
    }
}

/// A file as a stream of chunks.
fn file_stream(
    file: tokio::fs::File,
) -> impl futures_util::Stream<Item = Result<Bytes, ReleaseError>> + Send + 'static {
    futures_util::stream::unfold(Some(file), |state| async move {
        let mut file = state?;
        let mut buf = vec![0u8; 256 * 1024];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Bytes::from(buf)), Some(file)))
            }
            Err(e) => Some((
                Err(ReleaseError::new(
                    ReleaseErrorKind::Unavailable,
                    e.to_string(),
                )),
                None,
            )),
        }
    })
}

// ----------------------------------------------------------------- https

/// Releases under an `https://` base URL (ending in `/`).
pub struct HttpsReleases {
    base: String,
    client: reqwest::Client,
}

impl HttpsReleases {
    pub fn new(base: String) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(concat!("dalinar/", env!("CARGO_PKG_VERSION")))
            .https_only(true)
            .connect_timeout(std::time::Duration::from_secs(20))
            .build()
            .expect("HTTP client");
        Self { base, client }
    }

    /// Any base URL and client, e.g. plain HTTP to a local test server.
    /// The configured location is always `https://`.
    pub fn with_client(base: String, client: reqwest::Client) -> Self {
        Self { base, client }
    }

    async fn get(&self, name: &str) -> Result<reqwest::Response, ReleaseError> {
        let url = format!("{}{name}", self.base);
        let unavailable =
            |e: String| ReleaseError::new(ReleaseErrorKind::Unavailable, format!("{url}: {e}"));
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| unavailable(e.to_string()))?;
        match resp.status() {
            s if s.is_success() => Ok(resp),
            reqwest::StatusCode::NOT_FOUND => Err(ReleaseError::new(
                ReleaseErrorKind::NotFound,
                format!("{url}: not found"),
            )),
            s => Err(unavailable(format!("HTTP {s}"))),
        }
    }

    async fn read_small(&self, name: &str, max: usize) -> Result<String, ReleaseError> {
        let resp = self.get(name).await?;
        let mut stream = resp.bytes_stream();
        let mut buf = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|e| ReleaseError::new(ReleaseErrorKind::Unavailable, e.to_string()))?;
            buf.extend_from_slice(&chunk);
            if buf.len() > max {
                return Err(ReleaseError::new(
                    ReleaseErrorKind::TooLarge,
                    format!("{name} is larger than {max} bytes"),
                ));
            }
        }
        text(buf, name)
    }
}

impl ReleaseSource for HttpsReleases {
    fn latest(&self) -> BoxFuture<'_, Result<String, ReleaseError>> {
        Box::pin(self.read_small(LATEST, MAX_INDEX_BYTES))
    }

    fn signature<'a>(
        &'a self,
        package: &'a PackageFile,
    ) -> BoxFuture<'a, Result<String, ReleaseError>> {
        Box::pin(async move {
            self.read_small(&package.signature_name(), MAX_SIGNATURE_BYTES)
                .await
        })
    }

    fn package<'a>(
        &'a self,
        package: &'a PackageFile,
    ) -> BoxFuture<'a, Result<ReleaseDownload, ReleaseError>> {
        Box::pin(async move {
            let resp = self.get(package.file_name()).await?;
            let size = resp.content_length();
            let bytes = resp
                .bytes_stream()
                .map(|r| {
                    r.map_err(|e| ReleaseError::new(ReleaseErrorKind::Unavailable, e.to_string()))
                })
                .boxed();
            Ok(ReleaseDownload { size, bytes })
        })
    }
}
