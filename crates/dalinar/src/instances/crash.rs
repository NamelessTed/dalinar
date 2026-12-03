//! Why an Engine's container ended: the crash reason shown to the user.
//!
//! System RAM exhaustion comes from the Container Runtime (`OOMKilled`).
//! Running out of VRAM is not a kernel OOM: the Engine logs an allocation
//! failure and exits non-zero, so it's recognized from the last log lines,
//! by the wording the Engine's own manifest declares
//! (`launch.vram_oom_markers`; ADR-0002: no Engine's wording in Rust).
//! A plain exit quotes the Engine's own last error line, the one its
//! manifest's `launch.error_markers` recognize (38).

use crate::catalog::manifest::LogMarker;
use crate::containers::{ContainerExit, RuntimeError};

/// `(code, message)` for an exit nobody asked for.
pub(super) fn classify(
    result: &Result<ContainerExit, RuntimeError>,
    log_tail: &[String],
    vram_oom_markers: &[LogMarker],
    error_markers: &[LogMarker],
) -> (&'static str, String) {
    match result {
        Ok(e) if e.oom_killed => (
            "out_of_memory",
            format!(
                "The Engine was killed for running out of system RAM (exit code {}).",
                e.code
            ),
        ),
        Ok(e)
            if log_tail
                .iter()
                .any(|l| vram_oom_markers.iter().any(|m| m.matches(l))) =>
        {
            (
                "out_of_vram",
                format!(
                    "The Engine ran out of VRAM on its Device (exit code {}).",
                    e.code
                ),
            )
        }
        Ok(e) => (
            "exited",
            match said(log_tail, error_markers) {
                Some(line) => format!(
                    "The Engine exited unexpectedly with code {}. It said: {line}",
                    e.code
                ),
                None => format!("The Engine exited unexpectedly with code {}.", e.code),
            },
        ),
        Err(e) => (
            "container_lost",
            format!("Lost track of the Engine's container: {}", e.message),
        ),
    }
}

/// The last log line that states the Engine's error, trimmed, at most
/// [`SAID_CHARS`] characters.
fn said(log_tail: &[String], error_markers: &[LogMarker]) -> Option<String> {
    let line = log_tail
        .iter()
        .rev()
        .find(|l| error_markers.iter().any(|m| m.matches(l)))?
        .trim();
    Some(match line.char_indices().nth(SAID_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_owned(),
    })
}

/// Enough for a full sentence and a path; a runaway line is cut.
const SAID_CHARS: usize = 600;
