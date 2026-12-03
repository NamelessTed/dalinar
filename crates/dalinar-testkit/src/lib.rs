//! In-process test harness and fakes for the Dalinar service.
//!
//! Tests talk to the service only through its HTTP interface, exactly as the
//! web UI or a front-end would:
//!
//! ```ignore
//! let probe = FakeDeviceProbe::new(fake_host(vec![r9700(0), r9700(1)]));
//! let svc = TestHarness::builder().device_probe(probe).start().await;
//! let host: serde_json::Value = svc.get_json("/api/host").await;
//! ```

pub mod fakes;
pub mod flows;
mod harness;
pub mod remote;
pub mod sse;

pub use fakes::container_runtime::FakeContainerRuntime;
pub use fakes::device_probe::FakeDeviceProbe;
pub use fakes::host_system::FakeHostSystem;
pub use fakes::model_source::{FakeModelSource, FakeRepo};
pub use fakes::package_installer::FakePackageInstaller;
pub use fakes::releases::FakeReleases;
pub use fakes::upstream_source::FakeUpstreamSource;
pub use harness::{TestHarness, TestHarnessBuilder};
pub use remote::{Remote, RemoteSession};
