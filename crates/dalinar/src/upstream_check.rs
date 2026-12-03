//! Upstream-version checks (engine-catalog-freshness 01).
//!
//! A background task reads each Engine whose manifest declares an
//! `[upstream_check]` block and compares the pinned version against the
//! upstream source:
//!
//! * `github_tag` / `codeberg_tag`: the manifest's pinned commit (the Build's
//!   `version`) against the repo's latest tag or commit, via the platform's
//!   REST API (GitHub public API; Codeberg's Gitea-compatible API).
//! * `registry_tag`: the manifest's pinned image tag against the registry's
//!   current tag, via the same Docker Registry v2 API the installer uses
//!   for digests (anonymous pull token, `HEAD /v2/<repo>/manifests/<tag>`).
//!
//! The result is exposed on `GET /api/engines` and the `engines` topic
//! (through [`Installer`]'s `engines` publish) and shown on the Engines
//! page as a non-blocking badge — informational only, never an install or
//! re-pin action.
//!
//! The check sits behind [`UpstreamSource`], the same fakeability pattern
//! `self_update`'s `ReleaseSource` uses: tests install a fake, the real
//! service uses [`HttpUpstreamSource`].

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;

use crate::catalog::{CatalogEntry, EntryStatus};
use crate::installer::Installer;

/// `github_tag` / `codeberg_tag` / `registry_tag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamCheckKind {
    GithubTag,
    CodebergTag,
    RegistryTag,
}

impl UpstreamCheckKind {
    /// Parse the manifest's `kind` string; `None` for an unknown kind (the
    /// validator already reports it as a `Problem`).
    pub fn parse(kind: &str) -> Option<Self> {
        match kind {
            "github_tag" => Some(Self::GithubTag),
            "codeberg_tag" => Some(Self::CodebergTag),
            "registry_tag" => Some(Self::RegistryTag),
            _ => None,
        }
    }
}

/// What the upstream check found. `UpToDate` says the pinned version is the
/// latest the upstream serves; `NewerAvailable` names the newer version;
/// `Unreachable` says why it couldn't be checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamCheckState {
    UpToDate,
    NewerAvailable,
    Unreachable,
}

/// The checked result, serialized alongside each Build's install state.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpstreamCheckView {
    pub status: UpstreamCheckState,
    /// The newer version, when there is one (a tag name or a short commit SHA).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Why the upstream is unreachable (network error, 404, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl UpstreamCheckView {
    pub fn up_to_date() -> Self {
        Self {
            status: UpstreamCheckState::UpToDate,
            version: None,
            reason: None,
        }
    }

    pub fn newer_available(version: impl Into<String>) -> Self {
        Self {
            status: UpstreamCheckState::NewerAvailable,
            version: Some(version.into()),
            reason: None,
        }
    }

    pub fn unreachable(reason: impl Into<String>) -> Self {
        Self {
            status: UpstreamCheckState::Unreachable,
            version: None,
            reason: Some(reason.into()),
        }
    }
}

/// The outside-world seam: one check per configured Engine, per tick.
pub trait UpstreamSource: Send + Sync + 'static {
    fn check<'a>(
        &'a self,
        kind: UpstreamCheckKind,
        reference: &'a str,
        pinned: &'a str,
        pinned_digest: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = UpstreamCheckView> + Send + 'a>>;
}

/// The default: the platform's real REST API / the Docker Registry v2 API.
pub struct HttpUpstreamSource {
    client: reqwest::Client,
}

impl Default for HttpUpstreamSource {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpUpstreamSource {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .user_agent(concat!("dalinar/", env!("CARGO_PKG_VERSION")))
            .https_only(true)
            .connect_timeout(std::time::Duration::from_secs(20))
            .build()
            .expect("HTTP client");
        Self { client }
    }

    async fn get_json(&self, url: &str) -> Result<serde_json::Value, String> {
        let resp = self
            .client
            .get(url)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("{url}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("{url}: HTTP {}", resp.status()));
        }
        resp.json().await.map_err(|e| format!("{url}: {e}"))
    }

    /// The latest tag of a GitHub repo, best effort.
    async fn latest_tag(&self, base: &str, reference: &str) -> Result<String, String> {
        let url = format!("{base}/repos/{reference}/tags?per_page=1");
        let v = self.get_json(&url).await?;
        v.as_array()
            .and_then(|a| a.first())
            .and_then(|t| t.get("name"))
            .and_then(|n| n.as_str())
            .map(str::to_owned)
            .ok_or_else(|| format!("{url}: no tag in the reply"))
    }

    /// The latest commit of a GitHub repo, best effort.
    async fn latest_commit(&self, base: &str, reference: &str) -> Result<String, String> {
        let url = format!("{base}/repos/{reference}/commits?per_page=1");
        let v = self.get_json(&url).await?;
        v.as_array()
            .and_then(|a| a.first())
            .and_then(|c| c.get("sha"))
            .and_then(|s| s.as_str())
            .map(str::to_owned)
            .ok_or_else(|| format!("{url}: no commit in the reply"))
    }

    async fn github(&self, reference: &str, pinned: &str) -> UpstreamCheckView {
        self.tag_or_commit_check("https://api.github.com", reference, pinned)
            .await
    }

    async fn codeberg(&self, reference: &str, pinned: &str) -> UpstreamCheckView {
        self.tag_or_commit_check("https://codeberg.org/api/v1", reference, pinned)
            .await
    }

    async fn tag_or_commit_check(
        &self,
        base: &str,
        reference: &str,
        pinned: &str,
    ) -> UpstreamCheckView {
        let pinned_is_sha = pinned.len() >= 7 && pinned.chars().all(|c| c.is_ascii_hexdigit());
        if pinned_is_sha {
            // A pinned commit: compare against the repo's latest commit.
            return match self.latest_commit(base, reference).await {
                Ok(sha) => {
                    if pinned == sha || sha.starts_with(pinned) {
                        UpstreamCheckView::up_to_date()
                    } else {
                        let short = sha.chars().take(7).collect::<String>();
                        UpstreamCheckView::newer_available(short)
                    }
                }
                Err(reason) => UpstreamCheckView::unreachable(reason),
            };
        }
        // A pinned tag/release: the newest tag decides.
        match self.latest_tag(base, reference).await {
            Ok(tag) => {
                if tag == pinned {
                    UpstreamCheckView::up_to_date()
                } else {
                    UpstreamCheckView::newer_available(tag)
                }
            }
            Err(reason) => UpstreamCheckView::unreachable(reason),
        }
    }

    /// The Docker Registry v2 API, same anonymous-token flow the installer's
    /// digest check uses: `HEAD /v2/<repo>/manifests/<tag>` with a pull token
    /// fetched from the registry's `WWW-Authenticate` realm.
    async fn registry_tag(
        &self,
        reference: &str,
        pinned_tag: &str,
        pinned_digest: Option<&str>,
    ) -> UpstreamCheckView {
        let (host, repo, _tag) = split_reference(reference);
        let url = format!("https://{host}/v2/{repo}/manifests/{pinned_tag}");
        // The realm, from a 401's WWW-Authenticate header.
        let Ok(resp) = self.client.head(&url).header("Accept", "*/*").send().await else {
            return UpstreamCheckView::unreachable(format!("{url}: request failed"));
        };
        let status = resp.status();
        if status.as_u16() != 401 {
            // The registry answered directly (no auth needed).
            return self
                .registry_digest(Ok(resp), &url, pinned_digest, pinned_tag)
                .await;
        }
        let Some(challenge) = resp
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
        else {
            return UpstreamCheckView::unreachable(format!("{url}: HTTP 401 without a realm"));
        };
        let Some(realm) = auth_param(&challenge, "realm") else {
            return UpstreamCheckView::unreachable(format!(
                "{url}: HTTP 401 with no realm in {challenge}"
            ));
        };
        let scope =
            auth_param(&challenge, "scope").unwrap_or_else(|| format!("repository:{repo}:pull"));
        let service = auth_param(&challenge, "service").unwrap_or_default();
        let Some(token) = self.token(&realm, &service, &scope).await else {
            return UpstreamCheckView::unreachable(format!("{url}: no anonymous pull token"));
        };
        let resp = self
            .client
            .head(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "*/*")
            .send()
            .await;
        self.registry_digest(resp, &url, pinned_digest, pinned_tag)
            .await
    }

    async fn registry_digest(
        &self,
        resp: Result<reqwest::Response, reqwest::Error>,
        url: &str,
        pinned_digest: Option<&str>,
        pinned_tag: &str,
    ) -> UpstreamCheckView {
        let Ok(resp) = resp else {
            return UpstreamCheckView::unreachable(format!("{url}: request failed"));
        };
        if resp.status().as_u16() == 404 {
            return UpstreamCheckView::unreachable(format!(
                "pinned tag `{pinned_tag}` not found in the registry"
            ));
        }
        if !resp.status().is_success() {
            return UpstreamCheckView::unreachable(format!("{url}: HTTP {}", resp.status()));
        }
        let current = resp
            .headers()
            .get("docker-content-digest")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        match (pinned_digest, current) {
            (Some(pin), Some(cur)) if pin == cur => UpstreamCheckView::up_to_date(),
            (Some(_), Some(_)) => {
                // The tag still resolves but its digest changed: upstream
                // re-published the pinned tag since the manifest was written.
                UpstreamCheckView::newer_available(pinned_tag)
            }
            (Some(_), None) => {
                UpstreamCheckView::unreachable(format!("{url}: no digest in the response"))
            }
            (None, _) => UpstreamCheckView::up_to_date(),
        }
    }

    async fn token(&self, realm: &str, service: &str, scope: &str) -> Option<String> {
        let mut url = reqwest::Url::parse(realm).ok()?;
        url.query_pairs_mut()
            .append_pair("service", service)
            .append_pair("scope", scope);
        let v = self.get_json(url.as_str()).await.ok()?;
        v.get("token")
            .or_else(|| v.get("access_token"))
            .and_then(|t| t.as_str())
            .map(str::to_owned)
    }
}

/// `registry/repo[:tag]` → (API host, repository, tag). Docker Hub's short
/// names get `library/` and its API host, matching the installer's digest
/// flow. Docker Hub's default tag is `latest`.
pub fn split_reference(reference: &str) -> (String, String, Option<String>) {
    let name = reference.split_once('@').map_or(reference, |(n, _)| n);
    let (registry, rest) = match name.split_once('/') {
        Some((first, rest)) if first.contains('.') || first.contains(':') => {
            (first.to_owned(), rest.to_owned())
        }
        _ => ("docker.io".to_owned(), name.to_owned()),
    };
    let last = rest.rfind('/').map_or(0, |i| i + 1);
    let (repo, tag) = match rest[last..].rfind(':') {
        Some(i) => (
            rest[..last + i].to_owned(),
            Some(rest[last + i + 1..].to_owned()),
        ),
        None => (rest.clone(), None),
    };
    if registry == "docker.io" {
        let repo = if repo.contains('/') {
            repo
        } else {
            format!("library/{repo}")
        };
        ("registry-1.docker.io".to_owned(), repo, tag)
    } else {
        (registry, repo, tag)
    }
}

/// The value of `key="value"` in a `WWW-Authenticate: Bearer …` header.
fn auth_param(header: &str, key: &str) -> Option<String> {
    let start = header.find(&format!("{key}=\""))? + key.len() + 2;
    let end = header[start..].find('"')? + start;
    Some(header[start..end].to_owned())
}

impl UpstreamSource for HttpUpstreamSource {
    fn check<'a>(
        &'a self,
        kind: UpstreamCheckKind,
        reference: &'a str,
        pinned: &'a str,
        pinned_digest: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = UpstreamCheckView> + Send + 'a>> {
        match kind {
            UpstreamCheckKind::GithubTag => {
                let reference = reference.to_owned();
                let pinned = pinned.to_owned();
                Box::pin(async move { self.github(&reference, &pinned).await })
            }
            UpstreamCheckKind::CodebergTag => {
                let reference = reference.to_owned();
                let pinned = pinned.to_owned();
                Box::pin(async move { self.codeberg(&reference, &pinned).await })
            }
            UpstreamCheckKind::RegistryTag => {
                let reference = reference.to_owned();
                let pinned = pinned.to_owned();
                let pinned_digest = pinned_digest.map(str::to_owned);
                Box::pin(async move {
                    self.registry_tag(&reference, &pinned, pinned_digest.as_deref())
                        .await
                })
            }
        }
    }
}

/// Spawn the checker's task, or a no-op task when no Engine declares an
/// `[upstream_check]` block.
pub async fn run(checker: Option<UpstreamChecker>) {
    if let Some(checker) = checker {
        checker.run().await;
    }
}

/// The background task: poll each configured Engine once on startup, then
/// every `interval`. Results go to [`Installer::apply_upstream_check`] and
/// are published on the `engines` topic with the install state.
#[derive(Clone)]
pub struct UpstreamChecker {
    catalog: Arc<crate::catalog::Catalog>,
    installer: Installer,
    source: Arc<dyn UpstreamSource>,
    interval: Duration,
}

impl UpstreamChecker {
    pub fn new(
        catalog: Arc<crate::catalog::Catalog>,
        installer: Installer,
        source: Arc<dyn UpstreamSource>,
        interval: Duration,
    ) -> Self {
        Self {
            catalog,
            installer,
            source,
            interval,
        }
    }

    /// Check every Engine with a `[upstream_check]` block, once.
    pub async fn check_once(&self) {
        for entry in self.catalog.engines() {
            let Some((kind, reference, pinned, pinned_digest)) = pinned_for(entry) else {
                continue;
            };
            let view = self
                .source
                .check(kind, &reference, &pinned, pinned_digest.as_deref())
                .await;
            self.installer.apply_upstream_check(&entry.id, view);
        }
    }

    /// Check every tick: on startup, then every `interval`. Runs forever.
    pub async fn run(self) {
        loop {
            self.check_once().await;
            tokio::time::sleep(self.interval).await;
        }
    }
}

/// The `(reference, pinned, pinned_digest)` for one Engine's `[upstream_check]`
/// block, or `None` when the Engine has none (or is unavailable).
fn pinned_for(entry: &CatalogEntry) -> Option<(UpstreamCheckKind, String, String, Option<String>)> {
    let m = match &entry.status {
        EntryStatus::Available(m) => m,
        EntryStatus::Unavailable(_) => return None,
    };
    let block = m.upstream_check.as_ref()?;
    let reference = block.reference.as_deref()?.trim().to_owned();
    let kind = UpstreamCheckKind::parse(&block.kind)?;
    // The Build whose pinned version describes this Engine's upstream state:
    // the first one (the UI shows builds in order).
    let build = m.builds.first()?;
    let pinned_digest;
    let pinned = match kind {
        UpstreamCheckKind::RegistryTag => {
            // The pinned image tag is what the registry's current tag is
            // compared against; the digest (when the manifest pins one) is
            // what makes the comparison a digest check.
            let image = build.image.as_ref()?;
            pinned_digest = image.digest.clone();
            let (_host, _repo, tag) = split_reference(&image.reference);
            tag.unwrap_or_else(|| build.version.clone())
        }
        UpstreamCheckKind::GithubTag | UpstreamCheckKind::CodebergTag => {
            pinned_digest = None;
            build.version.clone()
        }
    };
    Some((kind, reference, pinned, pinned_digest))
}
