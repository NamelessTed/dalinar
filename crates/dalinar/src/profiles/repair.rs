//! Keeping the broken flag honest without asking the user (14).
//!
//! A Launch Profile is marked broken when the Model or Engine Build it points
//! at goes away, and repairs itself the moment that Model or Build comes back
//! — re-downloaded, imported from a folder, or reinstalled. Nothing here
//! polls: the `library` and `engines` state topics already say what exists,
//! and [`Profiles::refresh`] recomputes the flags from that truth.

use tokio::sync::broadcast::error::RecvError;

use super::Profiles;
use crate::events::EventBus;
use crate::installer::ENGINES_TOPIC;
use crate::library::LIBRARY_TOPIC;

/// Watch what exists — the `library` state topic for Models, `engines` for
/// installed Engine Builds — and re-check the Launch Profiles each time one
/// of them moves.
pub async fn run(profiles: Profiles, events: EventBus) {
    let (_retained, mut received) = events.subscribe();
    heal_at_startup(&profiles).await;
    loop {
        match received.recv().await {
            Ok(event) if matches!(event.topic.as_str(), LIBRARY_TOPIC | ENGINES_TOPIC) => {
                refresh(&profiles).await;
            }
            Ok(_) => {}
            // We missed some changes; a rescan sees the truth either way.
            Err(RecvError::Lagged(missed)) => {
                tracing::debug!("broken-Profile watcher missed {missed} events, rescanning");
                refresh(&profiles).await;
            }
            Err(RecvError::Closed) => return,
        }
    }
}

/// The first pass: heal only, because the Engine images have not been looked
/// for yet and a Build would wrongly read as gone. See
/// [`Profiles::heal_at_startup`].
async fn heal_at_startup(profiles: &Profiles) {
    match rescan(profiles, Profiles::heal_at_startup).await {
        Ok(changed) => {
            if !changed.repaired.is_empty() {
                tracing::info!(
                    "{} Launch Profile(s) came back after the Model Library and installs were re-read",
                    changed.repaired.len()
                );
            }
        }
        Err(e) => log_rescan_failure("the first startup pass", e),
    }
}

async fn refresh(profiles: &Profiles) {
    if let Err(e) = rescan(profiles, Profiles::refresh).await {
        log_rescan_failure("a `library`/`engines` state change", e);
    }
}

/// `rescan`'s background task panicked or was cancelled (ticket 57): named
/// distinctly per caller, so it's never mistaken for "nothing changed", and
/// the caller (here) is the one deciding what to do about it rather than
/// `rescan` quietly handing back a default, unreadable result.
fn log_rescan_failure(trigger: &str, e: tokio::task::JoinError) {
    tracing::warn!("cannot re-check the Launch Profiles after {trigger}: {e}");
}

/// [`Profiles::rescan`] walks the Model Library, so it goes off the task's
/// thread.
async fn rescan(
    profiles: &Profiles,
    what: fn(&Profiles) -> super::Repaired,
) -> Result<super::Repaired, tokio::task::JoinError> {
    let profiles = profiles.clone();
    tokio::task::spawn_blocking(move || what(&profiles)).await
}

#[cfg(test)]
mod rescan_failure_tests {
    use super::log_rescan_failure;

    #[derive(Clone, Default)]
    struct CapturedLogs(std::sync::Arc<std::sync::Mutex<String>>);

    impl std::io::Write for CapturedLogs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(buf));
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn capture_logs(f: impl FnOnce()) -> String {
        let captured = CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        captured.0.lock().unwrap().clone()
    }

    async fn a_join_error() -> tokio::task::JoinError {
        tokio::spawn(async { panic!("boom") }).await.unwrap_err()
    }

    #[tokio::test]
    async fn a_rescan_failure_is_logged_with_its_trigger_named() {
        let e = a_join_error().await;
        let logs = capture_logs(|| log_rescan_failure("a test trigger", e));

        assert!(
            logs.contains("cannot re-check the Launch Profiles after a test trigger"),
            "{logs}"
        );
    }

    #[tokio::test]
    async fn startup_and_after_change_rescan_failures_say_different_things() {
        let startup_err = a_join_error().await;
        let startup_logs =
            capture_logs(|| log_rescan_failure("the first startup pass", startup_err));

        let change_err = a_join_error().await;
        let change_logs =
            capture_logs(|| log_rescan_failure("a `library`/`engines` state change", change_err));

        assert_ne!(startup_logs, change_logs);
        assert!(startup_logs.contains("startup"), "{startup_logs}");
        assert!(change_logs.contains("state change"), "{change_logs}");
    }
}
