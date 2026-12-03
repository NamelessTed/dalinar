//! A fake [`UpstreamSource`] for the upstream-version check
//! (engine-catalog-freshness 01). Defaults to "up to date"; tests override
//! the view to assert the topic payload.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use dalinar::upstream_check::{UpstreamCheckKind, UpstreamCheckView};

#[derive(Debug, Clone)]
pub struct FakeUpstreamSource {
    view: Arc<Mutex<UpstreamCheckView>>,
    seen: Arc<Mutex<Vec<(UpstreamCheckKind, String, String)>>>,
}

impl FakeUpstreamSource {
    /// Every Engine reports `UpstreamCheckView::up_to_date()`.
    pub fn up_to_date() -> Self {
        Self {
            view: Arc::new(Mutex::new(UpstreamCheckView::up_to_date())),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Every Engine reports `view`.
    pub fn with(view: UpstreamCheckView) -> Self {
        Self {
            view: Arc::new(Mutex::new(view)),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// What the fake was asked to check, in call order: (kind, reference, pinned).
    pub fn seen(&self) -> Vec<(UpstreamCheckKind, String, String)> {
        self.seen.lock().unwrap().clone()
    }
}

impl Default for FakeUpstreamSource {
    fn default() -> Self {
        Self::up_to_date()
    }
}

impl dalinar::upstream_check::UpstreamSource for FakeUpstreamSource {
    fn check<'a>(
        &'a self,
        kind: UpstreamCheckKind,
        reference: &'a str,
        pinned: &'a str,
        _pinned_digest: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = UpstreamCheckView> + Send + 'a>> {
        let view = self.view.lock().unwrap().clone();
        self.seen
            .lock()
            .unwrap()
            .push((kind, reference.to_owned(), pinned.to_owned()));
        Box::pin(async move { view })
    }
}
