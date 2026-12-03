//! Monitoring (18): what each running Instance is doing, pushed live.
//!
//! A background task, on its own ticker like the Device Probe's `host`
//! monitor, assembles one row per active Instance —
//!
//! - **tokens/sec, active requests** — scraped from the metrics endpoint
//!   the Engine's Manifest declares (`launch.metrics`). The manifest names
//!   which gauge answers which question, so the service never mentions a
//!   specific Engine; an Engine that declares nothing shows absence.
//! - **actual memory** — read back off the Host: the container's processes
//!   (Container Runtime) asked of the Device Probe's per-process DRM
//!   accounting. Never a number this module computed itself.
//! - **the Footprint Estimate** beside the actual number, through the
//!   [`FootprintEstimates`] seam: the Footprint Estimator (09,
//!   `crate::footprint`) unless a test replaces it.
//!
//! The row set goes to the `instance_metrics` topic as retained state
//! (same convention as `host`), and `GET /api/metrics` answers the latest
//! one. The dashboard subscribes; it never polls.

pub mod task;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::Serialize;

/// Streaming topic carrying the latest [`MetricsView`].
pub const INSTANCE_METRICS_TOPIC: &str = "instance_metrics";

/// One active Instance's live numbers. `None` always means "could not know"
/// (not declared, not reachable, not readable) — never a plausible zero.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstanceMetrics {
    pub instance_id: String,
    pub launch_profile_id: String,
    /// Generated (decode) tokens per second, right now.
    pub decode_tokens_per_second: Option<f64>,
    /// Prompt-processing (encode) tokens per second, right now.
    pub encode_tokens_per_second: Option<f64>,
    /// Requests the Engine is serving right now.
    pub active_requests: Option<u64>,
    /// VRAM the Instance's processes really hold, summed across Devices.
    pub memory_actual_bytes: Option<u64>,
    /// …and its split per Device (Device id = PCI address). Devices with
    /// no reading are absent.
    pub memory_by_device: BTreeMap<String, u64>,
    /// The Footprint Estimate's predicted VRAM (all Devices) to compare
    /// against; `None` when there is none (e.g. its Model is gone). It is
    /// the estimate made when the Instance started (SPEC-B-12): editing the
    /// Profile while it runs doesn't change what this Instance was given.
    pub memory_estimate_bytes: Option<u64>,
    /// …and per Device, like `memory_by_device`.
    pub memory_estimate_by_device: BTreeMap<String, u64>,
}

/// The whole dashboard row set, as pushed and as `GET /api/metrics` answers.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MetricsView {
    /// Active Instances, oldest first.
    pub instances: Vec<InstanceMetrics>,
}

/// Where the dashboard's comparison number comes from: the Footprint
/// Estimate's predicted VRAM for a Launch Profile, if one exists. It is always
/// `crate::footprint::Estimator`; the trait only keeps this module from
/// depending on that one (STD-6: not an adapter tests replace).
pub trait FootprintEstimates: Send + Sync + 'static {
    /// Predicted VRAM per Device (id = PCI address) for the Profile as it
    /// is now. Blocking (reads the Library and the Model's header).
    fn per_device(&self, launch_profile_id: &str) -> Option<BTreeMap<String, u64>>;
}

/// The latest scraped [`MetricsView`], kept for `GET /api/metrics` while
/// the task pushes it to the topic.
#[derive(Clone, Default)]
pub struct Monitoring {
    latest: Arc<Mutex<MetricsView>>,
}

impl Monitoring {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn view(&self) -> MetricsView {
        self.latest.lock().unwrap().clone()
    }

    pub(crate) fn set(&self, view: MetricsView) {
        *self.latest.lock().unwrap() = view;
    }
}
