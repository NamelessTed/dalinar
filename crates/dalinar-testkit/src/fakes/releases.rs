//! Fake Release Source (23): a private release location in memory, with
//! packages signed by the test release key ([`release_signer`]).
//!
//! ```ignore
//! let releases = FakeReleases::new();
//! let file = releases.publish("0.2.0-1");          // newer than the harness's 0.1.0-1
//! let svc = TestHarness::builder().releases(releases.clone()).start().await;
//! releases.requests();                              // what the service fetched
//! ```

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use dalinar::config::SelfUpdateSetting;
use dalinar::self_update::source::{
    ReleaseDownload, ReleaseError, ReleaseErrorKind, ReleaseSource,
};
use dalinar_release::sign::ReleaseSigner;
use dalinar_release::{PackageFile, UpdateConfig};
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use tokio::sync::watch;

/// The key test releases are signed with.
pub fn release_signer() -> ReleaseSigner {
    ReleaseSigner::from_seed([0x5a; 32], *b"dalinar1")
}

/// Another key: releases signed with it must never be offered.
pub fn stranger_signer() -> ReleaseSigner {
    ReleaseSigner::from_seed([0x66; 32], *b"stranger")
}

/// Self-Update configured for the test key and a (fake) location.
pub fn configured() -> SelfUpdateSetting {
    let text = format!(
        "location = \"/srv/dalinar-releases\"\npublic_key = \"{}\"\n",
        release_signer().public_key()
    );
    SelfUpdateSetting::Configured(Box::new(UpdateConfig::parse(&text).expect("test config")))
}

/// `dalinar-<version>-x86_64.pkg.tar.zst`.
pub fn package_name(version: &str) -> String {
    format!("dalinar-{version}-x86_64.pkg.tar.zst")
}

/// A package's bytes (~200 KiB, so a download takes several chunks).
pub fn package_bytes(version: &str) -> Vec<u8> {
    format!("fake dalinar package {version}\n")
        .repeat(8 * 1024)
        .into_bytes()
}

const CHUNK: usize = 16 * 1024;

#[derive(Clone)]
pub struct FakeReleases {
    state: Arc<Mutex<State>>,
    hold: Arc<watch::Sender<bool>>,
}

#[derive(Default)]
struct State {
    files: HashMap<String, Vec<u8>>,
    requests: Vec<String>,
    unavailable: Option<String>,
}

impl Default for FakeReleases {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeReleases {
    pub fn new() -> Self {
        Self {
            state: Arc::default(),
            hold: Arc::new(watch::channel(false).0),
        }
    }

    /// Publish a release signed by the test key and make it `latest`.
    pub fn publish(&self, version: &str) -> String {
        self.publish_signed_by(&release_signer(), version)
    }

    pub fn publish_signed_by(&self, signer: &ReleaseSigner, version: &str) -> String {
        let name = package_name(version);
        let bytes = package_bytes(version);
        let sig = signer.sign(&name, &bytes);
        self.put(&format!("{name}.minisig"), sig.into_bytes());
        self.put(&name, bytes);
        self.put("latest", format!("{name}\n").into_bytes());
        name
    }

    /// Any file at the location (e.g. a hand-made `latest` or signature).
    pub fn put(&self, name: &str, bytes: Vec<u8>) {
        self.state
            .lock()
            .unwrap()
            .files
            .insert(name.to_owned(), bytes);
    }

    /// Change a package's bytes after it was signed.
    pub fn tamper(&self, name: &str) {
        let mut s = self.state.lock().unwrap();
        let bytes = s.files.get_mut(name).expect("published package");
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
    }

    /// Every file name the service asked for, in order.
    pub fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }

    /// Package downloads send their first chunk, then wait for
    /// [`Self::release_downloads`].
    pub fn hold_downloads(&self) {
        self.hold.send_replace(true);
    }

    pub fn release_downloads(&self) {
        self.hold.send_replace(false);
    }

    /// The location can't be reached.
    pub fn set_unavailable(&self, message: Option<&str>) {
        self.state.lock().unwrap().unavailable = message.map(str::to_owned);
    }

    fn get(&self, name: &str) -> Result<Vec<u8>, ReleaseError> {
        let mut s = self.state.lock().unwrap();
        s.requests.push(name.to_owned());
        if let Some(m) = &s.unavailable {
            return Err(ReleaseError::new(ReleaseErrorKind::Unavailable, m.clone()));
        }
        s.files.get(name).cloned().ok_or_else(|| {
            ReleaseError::new(ReleaseErrorKind::NotFound, format!("{name}: not found"))
        })
    }

    fn text(&self, name: &str) -> Result<String, ReleaseError> {
        Ok(String::from_utf8_lossy(&self.get(name)?).into_owned())
    }
}

impl ReleaseSource for FakeReleases {
    fn latest(&self) -> BoxFuture<'_, Result<String, ReleaseError>> {
        Box::pin(async move { self.text("latest") })
    }

    fn signature<'a>(
        &'a self,
        package: &'a PackageFile,
    ) -> BoxFuture<'a, Result<String, ReleaseError>> {
        Box::pin(async move { self.text(&package.signature_name()) })
    }

    fn package<'a>(
        &'a self,
        package: &'a PackageFile,
    ) -> BoxFuture<'a, Result<ReleaseDownload, ReleaseError>> {
        Box::pin(async move {
            let bytes = self.get(package.file_name())?;
            let size = Some(bytes.len() as u64);
            let chunks: Vec<Bytes> = bytes.chunks(CHUNK).map(Bytes::copy_from_slice).collect();
            let hold = self.hold.subscribe();
            let stream = futures_util::stream::unfold(
                (chunks.into_iter(), 0usize, hold),
                |(mut it, n, mut hold)| async move {
                    if n == 1 {
                        let _ = hold.wait_for(|held| !held).await;
                    }
                    let chunk = it.next()?;
                    Some((Ok(chunk), (it, n + 1, hold)))
                },
            )
            .boxed();
            Ok(ReleaseDownload {
                size,
                bytes: stream,
            })
        })
    }
}
