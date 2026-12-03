//! The deletion rule (14), shared by every removal that can break a
//! Launch Profile: refuse while an Instance is in use, naming it; otherwise
//! list the Launch Profiles the removal would break and, unless `confirm`,
//! refuse with them. One rule, so Library and Installer can never disagree;
//! the removal and the Profile refresh happen only after it passes.

use axum::http::StatusCode;
use serde_json::json;

use super::ApiError;
use super::{running_json, running_words};
use crate::containers::RuntimeErrorKind;
use crate::installer::InstallerError;
use crate::installer::view::InstallState;
use crate::instances::view::InstanceView;
use crate::library::LibraryError;
use crate::profiles::LaunchProfile;
use crate::profiles::view::AffectedProfile;
use crate::state::AppState;

/// What is being removed: a Library Model, or an installed Engine Build.
pub(super) enum Target {
    Model { id: String },
    Build { engine: String, build: String },
}

/// The removal passed the rule: the space it freed, and the Launch Profiles
/// it left broken (they stay saved and heal themselves when the thing
/// comes back).
pub(super) struct Removal {
    pub(super) freed_bytes: u64,
    pub(super) affected: Vec<LaunchProfile>,
}

/// Apply the rule, then remove: the in-use refusal, the Profile warning
/// (unless `confirm`), then the actual removal and the Profile refresh.
pub(super) async fn remove(
    state: AppState,
    target: Target,
    confirm: bool,
) -> Result<Removal, ApiError> {
    let (running, affected, in_use_code, in_use_msg, break_code, break_msg) = match &target {
        Target::Model { id } => {
            let running = state.instances.running_on_model(id);
            let affected = state.profiles.using_model(id);
            let in_use_msg = format!(
                "Model `{id}` can't be deleted: it is in use by {}. Stop {} first.",
                running_words(&running),
                if running.len() == 1 { "it" } else { "them" }
            );
            let break_msg = format!(
                "Deleting Model `{id}` would break {} of its Launch Profiles: {}. They stay saved but can't start until the Model comes back. Delete it with ?confirm=true.",
                affected.len(),
                profile_words(&affected)
            );
            (
                running,
                affected,
                "model_in_use",
                in_use_msg,
                "model_used_by_profiles",
                break_msg,
            )
        }
        Target::Build { engine, build } => {
            let running = state.instances.running_on_build(engine, build);
            let affected = state.profiles.using_build(engine, build);
            let in_use_msg = format!(
                "Build `{build}` of Engine `{engine}` can't be uninstalled: it is in use by {}. Stop {} first.",
                running_words(&running),
                if running.len() == 1 { "it" } else { "them" }
            );
            let break_msg = format!(
                "Uninstalling Build `{build}` of Engine `{engine}` would break {} of its Launch Profiles: {}. They stay saved but can't start until the Build is installed again. Uninstall with ?confirm=true.",
                affected.len(),
                profile_words(&affected)
            );
            (
                running,
                affected,
                "build_in_use",
                in_use_msg,
                "build_used_by_profiles",
                break_msg,
            )
        }
    };
    if !running.is_empty() {
        return Err(in_use_refusal(in_use_code, in_use_msg, &running));
    }
    if !affected.is_empty() && !confirm {
        return Err(ApiError::new(StatusCode::CONFLICT, break_code, break_msg)
            .with_details(json!({ "affected_profiles": AffectedProfile::all(&affected) })));
    }

    let freed_bytes = match &target {
        Target::Model { id } => {
            let library = state.library.clone();
            let profiles = state.profiles.clone();
            let deleting = id.clone();
            tokio::task::spawn_blocking(move || -> Result<u64, ApiError> {
                let Some(removed) = library.remove(&deleting).map_err(library_error)? else {
                    return Err(model_not_found(&deleting));
                };
                // Mark whatever pointed at it, so the flag is already right in
                // the reply. A Model arriving later repairs it by itself, on
                // the `library` topic.
                profiles.refresh();
                Ok(removed.freed_bytes)
            })
            .await
            .map_err(|e| ApiError::internal("library_io", e.to_string()))??
        }
        Target::Build { engine, build } => {
            let done = state
                .installer
                .uninstall(engine, build)
                .await
                .map_err(|e| install_error(e, engine, build))?;
            let profiles = state.profiles.clone();
            if let Err(e) = tokio::task::spawn_blocking(move || profiles.refresh()).await {
                log_profile_refresh_join_failure(engine, build, &e);
            }
            done.freed_bytes
        }
    };
    Ok(Removal {
        freed_bytes,
        affected,
    })
}

/// The Profile-refresh background task after an uninstall panicked or was
/// cancelled (ticket 57): named distinctly rather than swallowed, so the
/// Launch Profiles may be stale (still believing the Build is installed)
/// until the next `library`/`engines` state change repairs them.
fn log_profile_refresh_join_failure(engine: &str, build: &str, e: &tokio::task::JoinError) {
    tracing::warn!(
        "Launch Profiles did not get refreshed after uninstalling Build `{build}` of Engine \
         `{engine}`: {e}"
    );
}

/// The in-use refusal: names the running Instances (14) so the user sees
/// which one to stop.
fn in_use_refusal(code: &'static str, message: String, running: &[InstanceView]) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, code, message)
        .with_details(json!({ "instances": running_json(running) }))
}

/// "`Name` (id), `Name` (id)" — the Profiles a removal would break.
fn profile_words(profiles: &[LaunchProfile]) -> String {
    profiles
        .iter()
        .map(|p| format!("`{}` ({})", p.name, p.id))
        .collect::<Vec<_>>()
        .join(", ")
}

fn model_not_found(id: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "model_not_found",
        format!("no Model `{id}` in the Model Library"),
    )
}

/// Library errors as the API reports them (shared by the Library routes).
pub(super) fn library_error(e: LibraryError) -> ApiError {
    match e {
        LibraryError::InvalidRoot(m) => {
            ApiError::new(StatusCode::BAD_REQUEST, "invalid_library_root", m)
        }
        LibraryError::Io(m) => ApiError::internal("library_io", m),
        LibraryError::NameExhausted(m) => {
            ApiError::new(StatusCode::CONFLICT, "model_name_exhausted", m)
        }
    }
}

/// Installer errors as the API reports them (shared by the install routes).
pub(super) fn install_error(e: InstallerError, id: &str, build: &str) -> ApiError {
    use StatusCode as S;
    match e {
        InstallerError::EngineNotFound => ApiError::new(
            S::NOT_FOUND,
            "engine_not_found",
            format!("no Engine `{id}` in the Engine Catalog"),
        ),
        InstallerError::EngineUnavailable => ApiError::new(
            S::CONFLICT,
            "engine_unavailable",
            format!("Engine `{id}` is unavailable: its Engine Manifest is invalid"),
        ),
        InstallerError::BuildNotFound => ApiError::new(
            S::NOT_FOUND,
            "build_not_found",
            format!("Engine `{id}` has no Build `{build}`"),
        ),
        InstallerError::InstallStepsUnsupported => ApiError::new(
            S::NOT_IMPLEMENTED,
            "install_steps_unsupported",
            format!(
                "Build `{build}` of `{id}` installs through install steps, which this Dalinar can't run yet"
            ),
        ),
        InstallerError::AlreadyInstalled => ApiError::new(
            S::CONFLICT,
            "already_installed",
            format!("Build `{build}` of `{id}` is already installed"),
        ),
        InstallerError::Busy(InstallState::Uninstalling) => ApiError::new(
            S::CONFLICT,
            "uninstall_in_progress",
            format!("Build `{build}` of `{id}` is being uninstalled"),
        ),
        InstallerError::Busy(_) => ApiError::new(
            S::CONFLICT,
            "install_in_progress",
            format!("Build `{build}` of `{id}` is being installed"),
        ),
        InstallerError::NotInstalled => ApiError::new(
            S::CONFLICT,
            "not_installed",
            format!("Build `{build}` of `{id}` is not installed"),
        ),
        InstallerError::UpdateNotAvailable => ApiError::new(
            S::CONFLICT,
            "update_not_available",
            format!("Build `{build}` of `{id}` is already at the pinned version"),
        ),
        InstallerError::RollbackNotAvailable => ApiError::new(
            S::CONFLICT,
            "rollback_not_available",
            format!("Build `{build}` of `{id}` has no previous version to roll back to"),
        ),
        InstallerError::Runtime(e) => match e.kind {
            RuntimeErrorKind::Unavailable => ApiError::new(
                S::SERVICE_UNAVAILABLE,
                "container_runtime_unavailable",
                e.message,
            ),
            _ => ApiError::internal(
                "uninstall_failed",
                format!(
                    "Removing the image of `{id}`/`{build}` failed: {}",
                    e.message
                ),
            ),
        },
    }
}

#[cfg(test)]
mod profile_refresh_join_failure_tests {
    use super::log_profile_refresh_join_failure;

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

    /// A real `JoinError`, from a task that actually panicked — the only way
    /// to get one is to make `tokio` hand us one.
    async fn a_join_error() -> tokio::task::JoinError {
        tokio::spawn(async { panic!("boom") }).await.unwrap_err()
    }

    #[tokio::test]
    async fn a_profile_refresh_join_failure_is_logged_distinctly_not_swallowed() {
        let e = a_join_error().await;
        let logs = capture_logs(|| log_profile_refresh_join_failure("fake-engine", "vulkan", &e));

        assert!(
            logs.contains("Launch Profiles did not get refreshed"),
            "{logs}"
        );
        assert!(logs.contains("fake-engine"), "{logs}");
        assert!(logs.contains("vulkan"), "{logs}");
    }
}
