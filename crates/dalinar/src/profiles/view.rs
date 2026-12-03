//! The JSON shape of Launch Profiles, shared by `GET /api/launch-profiles`
//! and the `launch_profiles` topic.

use serde::Serialize;

use super::LaunchProfile;
use crate::catalog::Catalog;
use crate::library::{Library, StoredModel};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProfilesView {
    pub profiles: Vec<ProfileView>,
}

impl ProfilesView {
    pub fn new(profiles: Vec<LaunchProfile>, catalog: &Catalog, library: &Library) -> Self {
        let models = library.models();
        let mut profiles = profiles;
        profiles.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Self {
            profiles: profiles
                .into_iter()
                .map(|p| ProfileView::new(p, catalog, &models))
                .collect(),
        }
    }
}

/// A Launch Profile plus display names of what it refers to (`None` when
/// that Engine, Build or Model is gone), and whether it is broken.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProfileView {
    #[serde(flatten)]
    pub profile: LaunchProfile,
    pub engine_name: Option<String>,
    pub build_name: Option<String>,
    pub model_name: Option<String>,
    /// The Drafter's name, while it is in the Library (16).
    pub drafter_name: Option<String>,
    /// True when the Profile lost its Model or Engine Build: it stays saved,
    /// exactly as the user left it, and can't start until that comes back
    /// (`missing` says what it waits for, 14).
    pub broken: bool,
}

/// A Launch Profile a refused deletion names, so the UI can list exactly
/// what will break before it lets the user confirm (14).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AffectedProfile {
    pub id: String,
    pub name: String,
}

impl AffectedProfile {
    pub fn new(profile: &LaunchProfile) -> Self {
        Self {
            id: profile.id.clone(),
            name: profile.name.clone(),
        }
    }

    /// The list as it appears in an error's `affected_profiles`.
    pub fn all(profiles: &[LaunchProfile]) -> Vec<Self> {
        profiles.iter().map(Self::new).collect()
    }
}

impl ProfileView {
    pub fn new(profile: LaunchProfile, catalog: &Catalog, models: &[StoredModel]) -> Self {
        let manifest = catalog.manifest(&profile.engine_id);
        let engine_name = manifest.map(|m| m.engine.name.clone());
        let build_name = manifest.and_then(|m| {
            m.builds
                .iter()
                .find(|b| b.id == profile.build_id)
                .map(|b| b.name.clone())
        });
        let model_name = models
            .iter()
            .find(|m| m.record.id == profile.model_id)
            .map(|m| m.record.name.clone());
        let drafter_name = profile.drafter_model_id.as_ref().and_then(|d| {
            models
                .iter()
                .find(|m| &m.record.id == d)
                .map(|m| m.record.name.clone())
        });
        let broken = profile.broken();
        Self {
            profile,
            engine_name,
            build_name,
            model_name,
            drafter_name,
            broken,
        }
    }
}
