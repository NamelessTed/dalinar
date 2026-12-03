//! Launch Profiles: `GET/POST /api/launch-profiles`,
//! `GET/PUT/DELETE /api/launch-profiles/{id}` and
//! `POST /api/launch-profiles/{id}/duplicate`, `PUT .../{id}/autostart`. Live on the `launch_profiles`
//! topic. Every rule about names, values and running Instances is enforced
//! here, not in the Web UI.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;

use super::ApiError;
use crate::profiles::view::{ProfileView, ProfilesView};
use crate::profiles::{EditProfile, NewProfile, ProfileError};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/launch-profiles", get(list).post(create))
        .route(
            "/api/launch-profiles/{id}",
            get(one).put(edit).delete(remove),
        )
        .route("/api/launch-profiles/{id}/duplicate", post(duplicate))
        .route("/api/launch-profiles/{id}/autostart", put(set_autostart))
        .route("/api/launch-profiles/{id}/pinned", put(set_pinned))
        .route("/api/launch-profiles/{id}/locked", put(set_locked))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AutostartRequest {
    autostart: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PinnedRequest {
    pinned: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LockedRequest {
    locked: bool,
}

/// Switch the autostart flag alone (11). Never re-checks the Profile, so a
/// broken Profile can still be switched off.
async fn set_autostart(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<AutostartRequest>,
) -> Result<Json<ProfileView>, ApiError> {
    let profile = state
        .profiles
        .set_autostart(&id, req.autostart)
        .map_err(|e| map_err(&e, &id))?
        .ok_or_else(|| not_found(&id))?;
    let profiles = state.profiles.clone();
    tokio::task::spawn_blocking(move || profiles.profile_view(profile))
        .await
        .map(Json)
        .map_err(|e| ApiError::internal("internal", e.to_string()))
}

/// Switch the pin flag alone. Never re-checks the Profile.
async fn set_pinned(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<PinnedRequest>,
) -> Result<Json<ProfileView>, ApiError> {
    let profile = state
        .profiles
        .set_pinned(&id, req.pinned)
        .map_err(|e| map_err(&e, &id))?
        .ok_or_else(|| not_found(&id))?;
    let profiles = state.profiles.clone();
    tokio::task::spawn_blocking(move || profiles.profile_view(profile))
        .await
        .map(Json)
        .map_err(|e| ApiError::internal("internal", e.to_string()))
}

/// Switch the lock flag alone. Never re-checks the Profile.
async fn set_locked(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<LockedRequest>,
) -> Result<Json<ProfileView>, ApiError> {
    let profile = state
        .profiles
        .set_locked(&id, req.locked)
        .map_err(|e| map_err(&e, &id))?
        .ok_or_else(|| not_found(&id))?;
    let profiles = state.profiles.clone();
    tokio::task::spawn_blocking(move || profiles.profile_view(profile))
        .await
        .map(Json)
        .map_err(|e| ApiError::internal("internal", e.to_string()))
}

async fn list(State(state): State<AppState>) -> Result<Json<ProfilesView>, ApiError> {
    let profiles = state.profiles.clone();
    tokio::task::spawn_blocking(move || profiles.view())
        .await
        .map(Json)
        .map_err(|e| ApiError::internal("internal", e.to_string()))
}

async fn one(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProfileView>, ApiError> {
    let profile = state.profiles.get(&id).ok_or_else(|| not_found(&id))?;
    let profiles = state.profiles.clone();
    tokio::task::spawn_blocking(move || profiles.profile_view(profile))
        .await
        .map(Json)
        .map_err(|e| ApiError::internal("internal", e.to_string()))
}

async fn create(
    State(state): State<AppState>,
    Json(new): Json<NewProfile>,
) -> Result<(StatusCode, Json<ProfileView>), ApiError> {
    // A running Instance keeps the name its Profile had when it started,
    // so that name stays taken until the Instance ends (`profiles` only
    // checks names against Profiles, and a renamed Profile frees its old
    // name there). Spec 78: every Instance stays identifiable in front-ends.
    if let Some(name) = new.name.as_deref().map(str::trim)
        && let Some(inst) = live_instance_named(&state, name, "")
    {
        return Err(name_in_live_instance(name, inst.as_str()));
    }
    let profile = state
        .profiles
        .create(new)
        .await
        .map_err(|e| map_err(&e, ""))?;
    let profiles = state.profiles.clone();
    let view = tokio::task::spawn_blocking(move || profiles.profile_view(profile))
        .await
        .map_err(|e| ApiError::internal("internal", e.to_string()))?;
    Ok((StatusCode::CREATED, Json(view)))
}

async fn edit(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(edit): Json<EditProfile>,
) -> Result<Json<ProfileView>, ApiError> {
    // Same rule as `create`: the new name may not belong to an active
    // Instance of another Profile. This Profile's own Instance keeps the
    // name it started with, so renaming the Profile it belongs to is
    // still allowed.
    if let Some(locked) = state.profiles.get(&id).filter(|p| p.locked) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "profile_locked",
            format!("Launch Profile `{}` is locked", locked.name),
        ));
    }
    if let Some(name) = edit.name.as_deref().map(str::trim)
        && let Some(inst) = live_instance_named(&state, name, &id)
    {
        return Err(name_in_live_instance(name, inst.as_str()));
    }
    let profile = state
        .profiles
        .edit(&id, edit)
        .await
        .map_err(|e| map_err(&e, &id))?;
    let profiles = state.profiles.clone();
    let view = tokio::task::spawn_blocking(move || profiles.profile_view(profile))
        .await
        .map_err(|e| ApiError::internal("internal", e.to_string()))?;
    Ok(Json(view))
}

/// A copy of the Profile, with a name of its own.
async fn duplicate(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<ProfileView>), ApiError> {
    let profile = state
        .profiles
        .duplicate(&id)
        .map_err(|e| map_err(&e, &id))?;
    let profiles = state.profiles.clone();
    let view = tokio::task::spawn_blocking(move || profiles.profile_view(profile))
        .await
        .map_err(|e| ApiError::internal("internal", e.to_string()))?;
    Ok((StatusCode::CREATED, Json(view)))
}

/// Deleting a Profile doesn't stop anything: an Instance that is still
/// running holds its Devices, so it is refused until it has ended.
async fn remove(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if let Some(locked) = state.profiles.get(&id).filter(|p| p.locked) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "profile_locked",
            format!("Launch Profile `{}` is locked", locked.name),
        ));
    }
    let running = state
        .instances
        .view()
        .instances
        .iter()
        .any(|i| i.launch_profile_id == id && i.state.is_active());
    if running {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "profile_in_use",
            format!("{id} has an Instance still running; stop it first"),
        ));
    }
    state.profiles.delete(&id).map_err(|e| map_err(&e, &id))?;
    Ok(StatusCode::NO_CONTENT)
}

/// A name an active Instance already answers to, other than the Profile
/// being edited (`except_profile`): the Instance keeps the name its Profile
/// had when it started, so that name stays taken until the Instance ends.
fn live_instance_named(state: &AppState, name: &str, except_profile: &str) -> Option<String> {
    state
        .instances
        .view()
        .instances
        .iter()
        .find(|i| i.state.is_active() && i.name == name && i.launch_profile_id != except_profile)
        .map(|i| i.id.clone())
}

fn name_in_live_instance(name: &str, instance_id: &str) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "profile_name_in_use",
        format!(
            "An Instance named `{name}` is running ({instance_id}); its name stays taken until the Instance ends"
        ),
    )
}

/// How a [`ProfileError`] answers the Control API (`id` is for `NotFound`).
fn map_err(err: &ProfileError, id: &str) -> ApiError {
    match err {
        ProfileError::Invalid { code, message } => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, code, message.clone())
        }
        ProfileError::NameTaken(name) => ApiError::new(
            StatusCode::CONFLICT,
            "profile_name_taken",
            format!("A Launch Profile named `{name}` already exists"),
        ),
        ProfileError::NotFound => not_found(id),
        ProfileError::Io(m) => ApiError::internal("profile_io", m.clone()),
    }
}

fn not_found(id: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "profile_not_found",
        format!("No Launch Profile `{id}`"),
    )
}
