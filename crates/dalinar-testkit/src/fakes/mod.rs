//! Fakes for the outside-world adapters. One file per adapter.

pub mod container_runtime;
pub mod device_probe;
pub mod devices;
pub mod engines;
pub mod fake_engine;
pub mod gguf;
pub mod host_system;
pub mod live_library;
pub mod model_source;
pub mod package_installer;
pub mod releases;
pub mod tar;
pub mod upstream_source;
