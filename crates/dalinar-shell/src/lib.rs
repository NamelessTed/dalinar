//! The Dalinar desktop shell: a native window wrapping the web UI served by
//! the local service, plus a tray icon (ticket 20).
//!
//! The shell never starts, stops, or restarts the service: quitting the shell
//! leaves `dalinar.service` and every Instance running. It talks to the
//! service only through its public HTTP interface.

pub mod readiness;
pub mod service;
pub mod single_instance;
pub mod tray;
pub mod window_state;

/// Whether the shell starts in the tray with its window hidden: `--tray`,
/// which the XDG autostart entry passes (SPEC-C-11). `args` includes the
/// program name, as `std::env::args()` does.
pub fn starts_hidden(args: impl IntoIterator<Item = String>) -> bool {
    args.into_iter().skip(1).any(|a| a == "--tray")
}
