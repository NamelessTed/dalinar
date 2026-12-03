//! Self-Update's security-critical pieces (23), shared by the service and
//! the root helper so both apply exactly the same rules:
//!
//! - [`package`]: release package file names (and the version in them).
//! - [`version`]: pacman's version order.
//! - [`signature`]: minisign signature checks against the trusted key.
//! - [`config`]: `/etc/dalinar/self-update.toml` (location + key).
//! - [`helper`]: the logic of `dalinar-update-helper`, run as root.
//! - [`sign`]: making signatures, for tests and fakes only.
//!
//! Decisions: `docs/adr/0010-self-update-signed-packages-root-helper.md`.

pub mod config;
pub mod helper;
pub mod package;
pub mod sign;
pub mod signature;
pub mod version;

pub use config::{ReleaseLocation, UpdateConfig};
pub use package::PackageFile;
pub use signature::{ReleaseSignature, SignatureError, TrustedKey};
pub use version::vercmp;
