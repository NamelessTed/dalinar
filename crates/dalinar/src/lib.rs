//! Dalinar service library.
//!
//! The binary (`src/main.rs`) wires real adapters; tests wire fakes through
//! `dalinar-testkit`. See `docs/dev/ARCHITECTURE.md` for the layout.

pub mod access;
pub mod adapters;
pub mod api;
pub mod catalog;
pub mod compatibility;
pub mod config;
pub mod containers;
pub mod converter;
pub mod devices;
pub mod downloads;
pub mod events;
pub mod files;
pub mod footprint;
pub mod gateway;
pub mod importer;
pub mod installer;
pub mod instances;
pub mod library;
pub mod model_source;
pub mod monitoring;
pub mod placement;
pub mod profiles;
pub mod secrets;
pub mod self_update;
pub mod server;
pub mod service;
pub mod setup;
pub mod setup_steps;
pub mod state;
pub mod ui;
pub mod upstream_check;

pub use adapters::Adapters;
pub use config::ServiceConfig;
pub use service::Service;
