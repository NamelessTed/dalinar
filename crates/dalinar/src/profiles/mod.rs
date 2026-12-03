//! Launch Profiles: saved combinations of Engine, Engine Build, Model,
//! Devices and settings. An Instance is a running Launch Profile.
//!
//! Persisted as `<data_dir>/profiles/profiles.json` (written atomically).
//! Every change is pushed on the `launch_profiles` state topic, whose
//! payload is the same [`view::ProfilesView`] as `GET /api/launch-profiles`.
//!
//! A Profile stores only what the user chose: the context length (always),
//! values for any other setting they changed (`settings`), and the extra
//! arguments they typed in Advanced (`extra_args`). Settings left out take
//! the Engine's recommended default when an Instance starts, so a manifest
//! update moves them along.
//!
//! Creating a Profile checks it can launch *now*: the Engine is available,
//! the Build is installed, the Model is in the Library in a format the
//! Engine reads, each Device exists and suits the Build, and every setting
//! value fits the manifest's schema. The same check runs on edit, so an
//! out-of-range value can't be saved. Profiles are renamed, duplicated and
//! deleted here (07).
//!
//! A Profile whose Model left the Model Library, or whose Engine Build was
//! uninstalled, is **broken**: it is kept exactly as the user saved it,
//! marked with what it misses ([`Missing`]), and refused when started. Taking
//! away what a *running* Instance uses is refused outright; when nothing runs
//! on it the caller is first told which Profiles it would break
//! ([`Profiles::using_model`], [`Profiles::using_build`]). No flag is ever
//! set by hand: [`Profiles::refresh`] recomputes them from the Library and
//! what is installed, and [`repair`] runs it whenever either changes — so a
//! Model coming back, downloaded or imported, heals its Profiles by itself
//! (14). Several Devices take a Split Mode and optional per-Device
//! percentages, checked by [`placement`] (10). Later tickets extend this
//! seam: compatibility reasons (08).
//!
//! `autostart` (ticket 11): the Instance Supervisor starts these Profiles
//! when the service starts and restarts their crashed Instances.

pub mod repair;
pub mod view;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::catalog::Catalog;
use crate::catalog::launch::{
    SettingValues, context_length_setting, resolve_settings, split_extra_args,
};
use crate::compatibility::speculative;
use crate::devices::{DeviceProbe, HostSnapshot};
use crate::events::EventBus;
use crate::files::write_atomic;
use crate::installer::Installer;
use crate::library::Library;
use crate::placement::{self, Placement};
use view::{ProfileView, ProfilesView};

/// Event-bus topic carrying the current [`ProfilesView`].
pub const PROFILES_TOPIC: &str = "launch_profiles";

/// Longest Launch Profile name accepted.
const MAX_NAME_CHARS: usize = 120;

/// One saved Launch Profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaunchProfile {
    /// Stable id; never changes, even when the name does.
    pub id: String,
    /// Unique among Profiles; the Gateway model id of its Instance.
    pub name: String,
    pub engine_id: String,
    pub build_id: String,
    /// A Model in the Model Library.
    pub model_id: String,
    /// Device ids in priority order; the first is the Primary Device.
    pub devices: Vec<String>,
    /// With more than one Device: the Split Mode (an id from the Engine
    /// Manifest's `[multi_device]`). `None` with one Device (10).
    #[serde(default)]
    pub split_mode: Option<String>,
    /// The user's per-Device split in percent, in `devices` order. Empty:
    /// split by each Device's free VRAM when the Instance starts (10).
    #[serde(default)]
    pub split_percentages: Vec<u32>,
    /// Value of the Engine's context-length setting.
    pub context_length: u64,
    /// Values for the Engine's other settings that differ from what the
    /// user left at the default. Unset settings use the manifest default.
    #[serde(default)]
    pub settings: SettingValues,
    /// The speculative-decoding choice: a Speculative Method id from the
    /// Engine Manifest, `None` for Off (16).
    #[serde(default)]
    pub speculative_method: Option<String>,
    /// The Drafter (a Library Model) for a Method that needs one (16).
    #[serde(default)]
    pub drafter_model_id: Option<String>,
    /// The "read pictures" toggle (17): pass the Model's Vision Projector
    /// to the Engine through the manifest's `[vision]` arguments.
    #[serde(default)]
    pub read_pictures: bool,
    /// The Advanced extra-arguments field: flags this Engine Manifest
    /// doesn't declare, stored as the user typed them and split into
    /// arguments when the Instance launches ([`split_extra_args`]).
    #[serde(default)]
    pub extra_args: String,
    /// What this Profile lost since it was last checked. Non-empty means the
    /// Profile is **broken**: it is kept, unchanged, and can't start until
    /// what it misses comes back ([`Profiles::refresh`], 14).
    #[serde(default)]
    pub missing: Vec<Missing>,
    /// Unix seconds.
    pub created_at: u64,
    /// Start an Instance when the service starts, and restart it (up to a
    /// limit) when it crashes.
    #[serde(default)]
    pub autostart: bool,
    /// Pinned: sorts above the unpinned ones in the Launch Profiles list.
    /// Not configuration — duplicate never carries the pin over.
    #[serde(default)]
    pub pinned: bool,
    /// Locked: refuses edits and deletion until unlocked. Start, Stop,
    /// autostart and Duplicate are unaffected. Duplicate never carries the
    /// lock over.
    #[serde(default)]
    pub locked: bool,
}

/// One thing a broken Profile points at that no longer exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Missing {
    /// No Model with this id in the Model Library: deleted, or the Library
    /// folder moved.
    Model,
    /// This Engine Build is not installed any more: uninstalled, or its
    /// image was removed under us.
    EngineBuild,
    /// The Profile's Drafter left the Model Library (16).
    Drafter,
}

impl Missing {
    /// How a sentence about a broken Profile names what it lost.
    fn label(self) -> &'static str {
        match self {
            Self::Model => "the Model",
            Self::EngineBuild => "the Engine Build",
            Self::Drafter => "the Drafter",
        }
    }
}

impl LaunchProfile {
    /// True when this Profile can't start because its Model or Engine Build
    /// went away. Never delete a broken Profile: it is the user's work, and
    /// it heals itself when what it misses comes back (14).
    pub fn broken(&self) -> bool {
        !self.missing.is_empty()
    }

    /// "the Model", "the Engine Build" or "the Model and the Engine Build".
    pub fn missing_words(&self) -> String {
        if self.missing.is_empty() {
            return String::new();
        }
        self.missing
            .iter()
            .map(|m| m.label())
            .collect::<Vec<_>>()
            .join(" and ")
    }
}

/// `POST /api/launch-profiles`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProfile {
    /// Defaults to `<model>@<engine>`.
    #[serde(default)]
    pub name: Option<String>,
    pub engine_id: String,
    pub build_id: String,
    pub model_id: String,
    pub devices: Vec<String>,
    /// Defaults to the first Split Mode valid for the Devices (10).
    #[serde(default)]
    pub split_mode: Option<String>,
    /// Empty: split by free VRAM at launch.
    #[serde(default)]
    pub split_percentages: Vec<u32>,
    /// Defaults to the Engine's recommended context length.
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub settings: SettingValues,
    /// Absent: Off.
    #[serde(default)]
    pub speculative_method: Option<String>,
    #[serde(default)]
    pub drafter_model_id: Option<String>,
    /// The "read pictures" toggle (17): absent means off.
    #[serde(default)]
    pub read_pictures: bool,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub extra_args: String,
}

/// `PUT /api/launch-profiles/{id}`: every field is optional and a field left
/// out keeps the Profile's current value. `settings` is different — naming it
/// replaces the whole map, so a setting dropped from the request goes back to
/// the Engine's recommended default.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditProfile {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub engine_id: Option<String>,
    #[serde(default)]
    pub build_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub devices: Option<Vec<String>>,
    /// Changing `devices` without naming these keeps the Split Mode if it
    /// still suits the new Devices (else takes the default) and goes back
    /// to splitting by free VRAM.
    #[serde(default)]
    pub split_mode: Option<String>,
    #[serde(default)]
    pub split_percentages: Option<Vec<u32>>,
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub settings: Option<SettingValues>,
    /// `null` turns speculative decoding off. Changing the Method without
    /// naming `drafter_model_id` keeps the Drafter only if the new Method
    /// needs one.
    #[serde(default, deserialize_with = "present")]
    pub speculative_method: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub drafter_model_id: Option<Option<String>>,
    #[serde(default)]
    pub extra_args: Option<String>,
    /// Doesn't change how the Profile launches, so it never re-checks it.
    #[serde(default)]
    pub autostart: Option<bool>,
    /// The "read pictures" toggle (17); like `autostart`, it never re-checks.
    #[serde(default)]
    pub read_pictures: Option<bool>,
}

impl EditProfile {
    /// Whether anything that decides how this Profile launches was named, in
    /// which case the merged Profile is checked like a new one.
    fn touches_launch(&self) -> bool {
        self.engine_id.is_some()
            || self.build_id.is_some()
            || self.model_id.is_some()
            || self.devices.is_some()
            || self.split_mode.is_some()
            || self.split_percentages.is_some()
            || self.context_length.is_some()
            || self.settings.is_some()
            || self.speculative_method.is_some()
            || self.drafter_model_id.is_some()
            || self.extra_args.is_some()
            || self.read_pictures.is_some()
    }
}

/// A field that is present (even as `null`) is `Some`, so an edit can tell
/// "clear it" from "leave it".
fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// Why a Profile can't be created.
#[derive(Debug)]
pub enum ProfileError {
    /// The request names something that doesn't exist or can't be used.
    /// `code` is a stable snake_case code for the API.
    Invalid {
        code: &'static str,
        message: String,
    },
    NameTaken(String),
    /// No Profile with that id.
    NotFound,
    Io(String),
}

impl ProfileError {
    fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::Invalid {
            code,
            message: message.into(),
        }
    }
}

#[derive(Clone)]
pub struct Profiles {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    catalog: Arc<Catalog>,
    installer: Installer,
    library: Library,
    device_probe: Arc<dyn DeviceProbe>,
    events: EventBus,
    profiles: Mutex<Vec<LaunchProfile>>,
}

#[derive(Default, Serialize, Deserialize)]
struct ProfilesFile {
    profiles: Vec<LaunchProfile>,
}

impl Profiles {
    /// Load the saved Profiles and publish the `launch_profiles` state.
    pub fn new(
        data_dir: &Path,
        catalog: Arc<Catalog>,
        installer: Installer,
        library: Library,
        device_probe: Arc<dyn DeviceProbe>,
        events: EventBus,
    ) -> Self {
        let path = data_dir.join("profiles").join("profiles.json");
        let profiles = load(&path);
        let this = Self {
            inner: Arc::new(Inner {
                path,
                catalog,
                installer,
                library,
                device_probe,
                events,
                profiles: Mutex::new(profiles),
            }),
        };
        this.publish();
        this
    }

    /// Every Profile, oldest first.
    pub fn list(&self) -> Vec<LaunchProfile> {
        self.inner.profiles.lock().unwrap().clone()
    }

    pub fn get(&self, id: &str) -> Option<LaunchProfile> {
        self.list().into_iter().find(|p| p.id == id)
    }

    /// `GET /api/launch-profiles` and the topic.
    pub fn view(&self) -> ProfilesView {
        ProfilesView::new(self.list(), &self.inner.catalog, &self.inner.library)
    }

    pub fn profile_view(&self, p: LaunchProfile) -> ProfileView {
        let models = self.inner.library.models();
        ProfileView::new(p, &self.inner.catalog, &models)
    }

    /// Validate and save a new Profile.
    pub async fn create(&self, new: NewProfile) -> Result<LaunchProfile, ProfileError> {
        let inner = self.inner.clone();
        let checked = tokio::task::spawn_blocking(move || {
            let host = inner
                .device_probe
                .snapshot()
                .map_err(|e| ProfileError::Io(e.to_string()))?;
            check(&inner, &Candidate::from(&new), &host).map(|ctx| (new, ctx))
        })
        .await
        .map_err(|e| ProfileError::Io(e.to_string()))?;
        let (new, checked) = checked?;

        let profile = {
            let mut profiles = self.inner.profiles.lock().unwrap();
            let name = match new.name.as_deref().map(str::trim) {
                Some(n) => {
                    validate_name(n)?;
                    if profiles.iter().any(|p| p.name == n) {
                        return Err(ProfileError::NameTaken(n.to_owned()));
                    }
                    n.to_owned()
                }
                None => free_name(&checked.default_name, &profiles),
            };
            let profile = LaunchProfile {
                id: new_id(&profiles),
                name,
                engine_id: new.engine_id,
                build_id: new.build_id,
                model_id: new.model_id,
                devices: new.devices,
                split_mode: checked.placement.split_mode.clone(),
                split_percentages: checked.placement.split_percentages.clone(),
                context_length: checked.context_length,
                settings: new.settings,
                speculative_method: new.speculative_method,
                drafter_model_id: checked.drafter_model_id.clone(),
                read_pictures: checked.read_pictures,
                extra_args: new.extra_args,
                // `check` just confirmed it can launch, so it misses nothing.
                missing: vec![],
                created_at: now_secs(),
                autostart: new.autostart,
                pinned: false,
                locked: false,
            };
            profiles.push(profile.clone());
            save(&self.inner.path, &profiles).map_err(|e| {
                profiles.pop();
                ProfileError::Io(format!("cannot save Launch Profiles: {e}"))
            })?;
            profile
        };
        self.publish();
        tracing::info!("created Launch Profile `{}` ({})", profile.name, profile.id);
        Ok(profile)
    }

    /// Switch a Profile's autostart flag and save it. `Ok(None)`: no such
    /// Profile.
    pub fn set_autostart(
        &self,
        id: &str,
        autostart: bool,
    ) -> Result<Option<LaunchProfile>, ProfileError> {
        let profile = {
            let mut profiles = self.inner.profiles.lock().unwrap();
            let Some(i) = profiles.iter().position(|p| p.id == id) else {
                return Ok(None);
            };
            let before = profiles[i].autostart;
            profiles[i].autostart = autostart;
            save(&self.inner.path, &profiles).map_err(|e| {
                profiles[i].autostart = before;
                ProfileError::Io(format!("cannot save Launch Profiles: {e}"))
            })?;
            profiles[i].clone()
        };
        self.publish();
        tracing::info!(
            "Launch Profile `{}`: autostart {}",
            profile.name,
            if autostart { "on" } else { "off" }
        );
        Ok(Some(profile))
    }

    /// Switch a Profile's lock flag and save it. `Ok(None)`: no such Profile.
    pub fn set_locked(
        &self,
        id: &str,
        locked: bool,
    ) -> Result<Option<LaunchProfile>, ProfileError> {
        let profile = {
            let mut profiles = self.inner.profiles.lock().unwrap();
            let Some(i) = profiles.iter().position(|p| p.id == id) else {
                return Ok(None);
            };
            let before = profiles[i].locked;
            profiles[i].locked = locked;
            save(&self.inner.path, &profiles).map_err(|e| {
                profiles[i].locked = before;
                ProfileError::Io(format!("cannot save Launch Profiles: {e}"))
            })?;
            profiles[i].clone()
        };
        self.publish();
        tracing::info!("Launch Profile `{}`: locked {}", profile.name, locked);
        Ok(Some(profile))
    }

    /// Switch a Profile's pin flag and save it. `Ok(None)`: no such Profile.
    pub fn set_pinned(
        &self,
        id: &str,
        pinned: bool,
    ) -> Result<Option<LaunchProfile>, ProfileError> {
        let profile = {
            let mut profiles = self.inner.profiles.lock().unwrap();
            let Some(i) = profiles.iter().position(|p| p.id == id) else {
                return Ok(None);
            };
            let before = profiles[i].pinned;
            profiles[i].pinned = pinned;
            save(&self.inner.path, &profiles).map_err(|e| {
                profiles[i].pinned = before;
                ProfileError::Io(format!("cannot save Launch Profiles: {e}"))
            })?;
            profiles[i].clone()
        };
        self.publish();
        tracing::info!("Launch Profile `{}`: pinned {}", profile.name, pinned);
        Ok(Some(profile))
    }

    /// Apply an edit. A field the request doesn't name keeps its value; the
    /// result is checked like a new Profile, so an out-of-range setting can't
    /// be saved even though it would only fail when an Instance starts.
    pub async fn edit(&self, id: &str, edit: EditProfile) -> Result<LaunchProfile, ProfileError> {
        let existing = self.get(id).ok_or(ProfileError::NotFound)?;
        let inner = self.inner.clone();
        let (saved, asked) = (existing.clone(), edit.clone());
        let checked = tokio::task::spawn_blocking(move || {
            if !asked.touches_launch() {
                return Ok(None);
            }
            let candidate = Candidate::merged(&saved, &asked);
            let host = inner
                .device_probe
                .snapshot()
                .map_err(|e| ProfileError::Io(e.to_string()))?;
            check(&inner, &candidate, &host).map(Some)
        })
        .await
        .map_err(|e| ProfileError::Io(e.to_string()))??;

        let (updated, healed) = {
            let mut profiles = self.inner.profiles.lock().unwrap();
            let at = profiles
                .iter()
                .position(|p| p.id == existing.id)
                .ok_or(ProfileError::NotFound)?;
            let candidate = Candidate::merged(&profiles[at], &edit);
            let mut updated = profiles[at].clone();
            updated.engine_id = candidate.engine_id;
            updated.build_id = candidate.build_id;
            updated.model_id = candidate.model_id;
            updated.devices = candidate.devices;
            updated.settings = candidate.settings;
            updated.speculative_method = candidate.speculative_method;
            updated.extra_args = candidate.extra_args;
            if let Some(autostart) = edit.autostart {
                updated.autostart = autostart;
            }
            if let Some(rp) = edit.read_pictures {
                updated.read_pictures = rp;
            }
            if let Some(c) = &checked {
                updated.read_pictures = c.read_pictures;
            }
            // Pointing a broken Profile at a Model or Build that exists is
            // how the user fixes one by hand, so the flag follows whatever
            // the edit now refers to (14).
            if let Some(c) = &checked {
                updated.drafter_model_id = c.drafter_model_id.clone();
                updated.context_length = c.context_length;
                updated.split_mode = c.placement.split_mode.clone();
                updated.split_percentages = c.placement.split_percentages.clone();
            }
            let missing = missing_of(&self.inner, &updated);
            let healed = profiles[at].broken() && missing.is_empty();
            updated.missing = missing;
            if let Some(name) = edit.name.as_deref().map(str::trim) {
                validate_name(name)?;
                if profiles
                    .iter()
                    .any(|p| p.id != updated.id && p.name == name)
                {
                    return Err(ProfileError::NameTaken(name.to_owned()));
                }
                updated.name = name.to_owned();
            }
            let previous = std::mem::replace(&mut profiles[at], updated.clone());
            save(&self.inner.path, &profiles).map_err(|e| {
                profiles[at] = previous;
                ProfileError::Io(format!("cannot save Launch Profiles: {e}"))
            })?;
            (updated, healed)
        };
        self.publish();
        tracing::info!("edited Launch Profile `{}` ({})", updated.name, updated.id);
        if healed {
            tracing::info!(
                "Launch Profile `{}` ({}) can launch again",
                updated.name,
                updated.id
            );
        }
        Ok(updated)
    }

    /// Save a copy of a Profile under its own name, everything else the same.
    pub fn duplicate(&self, id: &str) -> Result<LaunchProfile, ProfileError> {
        let source = self.get(id).ok_or(ProfileError::NotFound)?;
        let copy = {
            let mut profiles = self.inner.profiles.lock().unwrap();
            let mut copy = source.clone();
            copy.pinned = false;
            copy.locked = false;
            copy.id = new_id(&profiles);
            copy.name = free_name(&copy_name(&source.name), &profiles);
            copy.created_at = now_secs();
            profiles.push(copy.clone());
            save(&self.inner.path, &profiles).map_err(|e| {
                profiles.pop();
                ProfileError::Io(format!("cannot save Launch Profiles: {e}"))
            })?;
            copy
        };
        self.publish();
        tracing::info!(
            "duplicated Launch Profile `{}` as `{}`",
            source.name,
            copy.name
        );
        Ok(copy)
    }

    /// Remove a saved Profile. Whoever calls this refuses first while an
    /// Instance of it is still running, since that Instance holds Devices.
    pub fn delete(&self, id: &str) -> Result<LaunchProfile, ProfileError> {
        let removed = {
            let mut profiles = self.inner.profiles.lock().unwrap();
            let at = profiles
                .iter()
                .position(|p| p.id == id)
                .ok_or(ProfileError::NotFound)?;
            let removed = profiles.remove(at);
            save(&self.inner.path, &profiles).map_err(|e| {
                profiles.insert(at, removed.clone());
                ProfileError::Io(format!("cannot save Launch Profiles: {e}"))
            })?;
            removed
        };
        self.publish();
        tracing::info!("deleted Launch Profile `{}` ({})", removed.name, removed.id);
        Ok(removed)
    }

    /// The saved Profiles that point at this Model, oldest first. Whoever
    /// deletes the Model refuses while an Instance of one of them runs, and
    /// warns with the rest before anything is marked (14).
    pub fn using_model(&self, model_id: &str) -> Vec<LaunchProfile> {
        self.list()
            .into_iter()
            .filter(|p| p.model_id == model_id || p.drafter_model_id.as_deref() == Some(model_id))
            .collect()
    }

    /// The saved Profiles that point at this Engine Build, oldest first.
    pub fn using_build(&self, engine_id: &str, build_id: &str) -> Vec<LaunchProfile> {
        self.list()
            .into_iter()
            .filter(|p| p.engine_id == engine_id && p.build_id == build_id)
            .collect()
    }

    /// Recompute what every Profile is missing against the Model Library and
    /// what is installed, and save the difference: a Profile whose Model or
    /// Engine Build went away is marked broken, and one whose Model or Build
    /// came back — re-downloaded, imported, or reinstalled — is repaired.
    /// Nothing else about a Profile moves: its id, name, Model id, Devices
    /// and settings survive intact, and a broken Profile is never deleted
    /// (14).
    ///
    /// This is the only thing that sets or clears the flag, so a repair needs
    /// no user action and no polling: [`repair`] calls it on every `library`
    /// and `engines` state change, and the callers that delete things call it
    /// so their reply can name what they broke.
    pub fn refresh(&self) -> Repaired {
        self.rescan(Policy::AfterChange)
    }

    /// [`Profiles::refresh`] restricted to healing, for the first pass at
    /// startup: a Build can read as missing then simply because the images
    /// have not been looked for yet, so marking a Profile broken at boot
    /// would flash a warning that isn't true. Only a Profile already marked
    /// broken is reconsidered, and only ever cleared.
    pub fn heal_at_startup(&self) -> Repaired {
        self.rescan(Policy::Startup)
    }

    fn rescan(&self, policy: Policy) -> Repaired {
        let mut changed = Repaired::default();
        {
            let mut profiles = self.inner.profiles.lock().unwrap();
            for profile in profiles.iter_mut() {
                let missing = missing_of(&self.inner, profile);
                if missing == profile.missing {
                    continue;
                }
                if missing.is_empty() {
                    if !policy.heals(profile) {
                        continue;
                    }
                    changed.repaired.push(profile.clone());
                } else {
                    if !policy.marks() {
                        continue;
                    }
                    changed.marked.push(profile.clone());
                }
                profile.missing = missing;
            }
            if changed.is_empty() {
                return changed;
            }
            if let Err(e) = save(&self.inner.path, &profiles) {
                tracing::warn!("cannot save the Launch Profiles' broken flags: {e}");
            }
        }
        for profile in &changed.marked {
            tracing::warn!(
                "Launch Profile `{}` ({}) is broken: {} is missing",
                profile.name,
                profile.id,
                profile.missing_words()
            );
        }
        for profile in &changed.repaired {
            tracing::info!(
                "Launch Profile `{}` ({}) can launch again",
                profile.name,
                profile.id
            );
        }
        self.publish();
        changed
    }

    /// Push the current Profiles to streaming clients (also when Models
    /// or installs change what the view shows).
    pub fn publish(&self) {
        self.inner.events.set_state(PROFILES_TOPIC, &self.view());
    }
}

/// What one [`Profiles::refresh`] moved (14).
#[derive(Debug, Default)]
pub struct Repaired {
    /// Profiles newly marked broken, in list order.
    pub marked: Vec<LaunchProfile>,
    /// Profiles whose Model or Engine Build came back, in list order.
    pub repaired: Vec<LaunchProfile>,
}

impl Repaired {
    fn is_empty(&self) -> bool {
        self.marked.is_empty() && self.repaired.is_empty()
    }
}

/// Whether a rescan may mark Profiles broken, or may only heal them.
#[derive(Debug, Clone, Copy)]
enum Policy {
    /// The Library or the installs just changed: mark and heal freely.
    AfterChange,
    /// The first pass at startup, while the Engine images have not been
    /// looked for yet: heal only.
    Startup,
}

impl Policy {
    fn marks(self) -> bool {
        matches!(self, Self::AfterChange)
    }

    fn heals(self, profile: &LaunchProfile) -> bool {
        match self {
            Self::AfterChange => true,
            Self::Startup => profile.broken(),
        }
    }
}

/// What `profile` misses right now. Only existence counts: a Model that is
/// in the Library but that this Build can't read stays a save-time problem
/// for [`check`], not a broken flag.
fn missing_of(inner: &Inner, profile: &LaunchProfile) -> Vec<Missing> {
    let mut missing = Vec::new();
    if inner
        .installer
        .installed(&profile.engine_id, &profile.build_id)
        .is_none()
    {
        missing.push(Missing::EngineBuild);
    }
    if inner.library.model(&profile.model_id).is_none() {
        missing.push(Missing::Model);
    }
    if let Some(d) = &profile.drafter_model_id
        && inner.library.model(d).is_none()
    {
        missing.push(Missing::Drafter);
    }
    missing
}

struct Checked {
    context_length: u64,
    /// The Drafter to save: dropped when the Method changed to one that
    /// needs none.
    drafter_model_id: Option<String>,
    /// "Read pictures" as saved: a kept toggle the new choices can't
    /// support is switched off (SPEC-B-9).
    read_pictures: bool,
    default_name: String,
    placement: Placement,
}

/// The launchable fields of a Profile, as new or as edited: what [`check`]
/// holds against the Engine Manifest, the Library and this Host.
struct Candidate {
    engine_id: String,
    build_id: String,
    model_id: String,
    devices: Vec<String>,
    split_mode: Option<String>,
    /// `split_mode` is only what the Profile had before its Devices
    /// changed: keep it if it suits them, otherwise take the default.
    split_mode_kept: bool,
    split_percentages: Vec<u32>,
    /// `None` takes the Engine's recommended context length.
    context_length: Option<u64>,
    settings: SettingValues,
    speculative_method: Option<String>,
    drafter_model_id: Option<String>,
    /// `drafter_model_id` is only what the Profile had before its Method
    /// changed: keep it if the new Method needs a Drafter.
    drafter_kept: bool,
    extra_args: String,
    read_pictures: bool,
    /// `read_pictures` is only what the Profile had before: switch it off
    /// rather than refuse when the new Engine or Model can't read pictures.
    read_pictures_kept: bool,
}

impl From<&NewProfile> for Candidate {
    fn from(new: &NewProfile) -> Self {
        Candidate {
            engine_id: new.engine_id.clone(),
            build_id: new.build_id.clone(),
            model_id: new.model_id.clone(),
            devices: new.devices.clone(),
            split_mode: new.split_mode.clone(),
            split_mode_kept: false,
            split_percentages: new.split_percentages.clone(),
            context_length: new.context_length,
            settings: new.settings.clone(),
            speculative_method: new.speculative_method.clone(),
            drafter_model_id: new.drafter_model_id.clone(),
            drafter_kept: false,
            extra_args: new.extra_args.clone(),
            read_pictures: new.read_pictures,
            read_pictures_kept: false,
        }
    }
}

impl Candidate {
    /// An edit applied to a saved Profile: fields the edit doesn't name keep
    /// their current value, except `settings`, which it replaces wholesale.
    fn merged(existing: &LaunchProfile, edit: &EditProfile) -> Self {
        Candidate {
            engine_id: edit
                .engine_id
                .clone()
                .unwrap_or_else(|| existing.engine_id.clone()),
            build_id: edit
                .build_id
                .clone()
                .unwrap_or_else(|| existing.build_id.clone()),
            model_id: edit
                .model_id
                .clone()
                .unwrap_or_else(|| existing.model_id.clone()),
            devices: edit
                .devices
                .clone()
                .unwrap_or_else(|| existing.devices.clone()),
            split_mode: edit
                .split_mode
                .clone()
                .or_else(|| existing.split_mode.clone()),
            split_mode_kept: edit.split_mode.is_none() && edit.devices.is_some(),
            split_percentages: match (&edit.split_percentages, &edit.devices) {
                (Some(p), _) => p.clone(),
                (None, Some(_)) => vec![],
                (None, None) => existing.split_percentages.clone(),
            },
            context_length: edit.context_length.or(Some(existing.context_length)),
            settings: edit
                .settings
                .clone()
                .unwrap_or_else(|| existing.settings.clone()),
            speculative_method: edit
                .speculative_method
                .clone()
                .unwrap_or_else(|| existing.speculative_method.clone()),
            drafter_model_id: edit
                .drafter_model_id
                .clone()
                .unwrap_or_else(|| existing.drafter_model_id.clone()),
            drafter_kept: edit.drafter_model_id.is_none() && edit.speculative_method.is_some(),
            extra_args: edit
                .extra_args
                .clone()
                .unwrap_or_else(|| existing.extra_args.clone()),
            read_pictures: edit.read_pictures.unwrap_or(existing.read_pictures),
            read_pictures_kept: edit.read_pictures.is_none(),
        }
    }
}

fn check(inner: &Inner, new: &Candidate, host: &HostSnapshot) -> Result<Checked, ProfileError> {
    use ProfileError as E;
    let catalog = &inner.catalog;
    let entry = catalog.engine(&new.engine_id).ok_or_else(|| {
        E::invalid(
            "engine_not_found",
            format!("No Engine `{}` in the Engine Catalog", new.engine_id),
        )
    })?;
    let m = catalog.manifest(&entry.id).ok_or_else(|| {
        E::invalid(
            "engine_unavailable",
            format!(
                "Engine `{}` is unavailable: its manifest is invalid",
                entry.id
            ),
        )
    })?;
    let build = m
        .builds
        .iter()
        .find(|b| b.id == new.build_id)
        .ok_or_else(|| {
            E::invalid(
                "build_not_found",
                format!("{} has no Build `{}`", m.engine.name, new.build_id),
            )
        })?;
    let build = &inner.installer.effective_build(&m.engine.id, build);
    if inner.installer.installed(&m.engine.id, &build.id).is_none() {
        return Err(E::invalid(
            "build_not_installed",
            format!("{} {} is not installed", m.engine.name, build.name),
        ));
    }

    let model = inner.library.model(&new.model_id).ok_or_else(|| {
        E::invalid(
            "model_not_found",
            format!("No Model `{}` in the Model Library", new.model_id),
        )
    })?;
    let format = model.record.format;
    if !m.models.formats.contains(&format) {
        return Err(E::invalid(
            "model_format_unsupported",
            format!(
                "{} can't run {}: it reads {} Models",
                m.engine.name,
                model.record.name,
                m.models
                    .formats
                    .iter()
                    .map(|f| format!("{f:?}").to_uppercase())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }

    // The rest of the resolver's rules (the architectures the Engine
    // accepts): an Incompatible Model is refused, an uncertain one isn't.
    if let (crate::compatibility::view::Status::Incompatible, reason) =
        crate::compatibility::model_status(m, &model.record)
    {
        return Err(E::invalid(
            "model_incompatible",
            reason.unwrap_or_else(|| format!("{} can't run {}", m.engine.name, model.record.name)),
        ));
    }

    if new.devices.is_empty() {
        return Err(E::invalid("no_devices", "Choose a Device to run on"));
    }
    let mut devices = Vec::new();
    for id in &new.devices {
        let d = host.devices.iter().find(|d| &d.id == id).ok_or_else(|| {
            E::invalid("device_not_found", format!("No Device `{id}` on this Host"))
        })?;
        if let Some(why) = placement::device_reason(m, build, d) {
            return Err(E::invalid("device_unsuitable", why));
        }
        devices.push(d.clone());
    }
    let mut split_mode = new.split_mode.as_deref();
    if new.split_mode_kept
        && !placement::valid_split_modes(m, build, &devices)
            .iter()
            .any(|s| Some(s.id.as_str()) == split_mode)
    {
        split_mode = None;
    }
    let placement = placement::resolve(m, build, &devices, split_mode, &new.split_percentages)
        .map_err(|e| E::invalid(e.code, e.message))?;

    let ctx_setting = context_length_setting(m).ok_or_else(|| {
        E::invalid(
            "engine_unavailable",
            format!(
                "Engine `{}` is unavailable: its manifest has no context-length setting",
                new.engine_id
            ),
        )
    })?;
    let context_length = match new.context_length {
        Some(c) => c,
        None => ctx_setting.default.as_u64().unwrap_or_default(),
    };
    // The save's check keeps its own judgement: here the values are the
    // Profile's settings alone (the Model's `default_from_model` values are
    // merged only for the conflict check below), so which Family a scoped
    // value belongs to is not yet known the way the launch will know it.
    // Nothing is attributed to a pick here (45); the launch refuses what
    // it can judge properly.
    let unpicked = SettingValues::new();
    let values = resolve_settings(m, context_length, &new.settings, &unpicked).map_err(|e| {
        let code = if e.setting == ctx_setting.id {
            "invalid_context_length"
        } else {
            "invalid_setting"
        };
        E::invalid(code, e.message)
    })?;
    // EC-07 (38): a Profile that activates both sides of a declared conflict
    // is refused with the conflict's reason, so the launch never sends a
    // combination the Engine rejects. Judged like the editor: the values
    // the launch uses — these with the Model's `default_from_model` merged
    // in — plus the chosen Speculative Method (16).
    let judged = {
        let mut v = crate::catalog::launch::model_defaults(m, &model.record);
        v.retain(|id, _| values.contains_key(id));
        for (id, val) in values {
            v.insert(id.clone(), val.clone());
        }
        v
    };
    // EC-08: a Profile whose placement Split Mode activates both sides of a
    // `kind = "split_mode"` conflict is refused with the Engine's reason too
    // (EC-07 (38)): `placement.split_mode` is what the launch runs — the
    // Profile's answer, else the default valid for its Devices.
    if let Some(reason) = crate::catalog::launch::conflict_reason(
        m,
        &judged,
        new.speculative_method.as_ref(),
        placement.split_mode.as_deref(),
        Some(&model.record),
    ) {
        return Err(E::invalid("setting_conflict", reason));
    }
    // EC-09: a Profile that picks an option loading a file the Model does
    // not have is refused with the files named, so the launch never asks
    // the Engine to read a path the Model's folder does not carry.
    let missing_files = crate::catalog::launch::missing_setting_files(m, &judged, &model.record);
    if !missing_files.is_empty() {
        return Err(E::invalid(
            "model_file_missing",
            format!(
                "{} has no {}",
                model.record.name,
                missing_files
                    .iter()
                    .map(|f| format!("`{f}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    // Flags outside the manifest are the user's, but they still have to be
    // parsable: refuse an unclosed quote instead of launching half of one.
    split_extra_args(&new.extra_args).map_err(|m| E::invalid("invalid_extra_args", m))?;
    let drafter_model_id = check_speculative(inner, m, build, &model, new)?;
    // The same rules as `/api/vision-options` (17), so the editor's toggle
    // and the save can't disagree (SPEC-B-9).
    let vision = crate::compatibility::vision::options(m, &model.record);
    let read_pictures = match (new.read_pictures, vision.enabled) {
        (true, false) if !new.read_pictures_kept => {
            return Err(E::invalid(
                "read_pictures_unavailable",
                vision.reason.unwrap_or_default(),
            ));
        }
        (read, enabled) => read && enabled,
    };

    let engine_slug: String = m
        .engine
        .name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .collect();
    Ok(Checked {
        context_length,
        drafter_model_id,
        read_pictures,
        default_name: format!("{}@{engine_slug}", model.record.id),
        placement,
    })
}

/// The speculative-decoding choice (16), by the same rules as
/// `POST /api/speculative-options`. Returns the Drafter to save.
fn check_speculative(
    inner: &Inner,
    m: &crate::catalog::EngineManifest,
    build: &crate::catalog::manifest::Build,
    model: &crate::library::StoredModel,
    new: &Candidate,
) -> Result<Option<String>, ProfileError> {
    use ProfileError as E;
    let Some(id) = &new.speculative_method else {
        if new.drafter_model_id.is_some() && !new.drafter_kept {
            return Err(E::invalid(
                "drafter_not_needed",
                "Speculative decoding is off, so no Drafter is used",
            ));
        }
        return Ok(None);
    };
    let method = m
        .speculative_methods
        .iter()
        .find(|s| &s.id == id)
        .ok_or_else(|| {
            E::invalid(
                "speculative_method_not_found",
                format!("{} has no Speculative Method `{id}`", m.engine.name),
            )
        })?;
    let reasons = speculative::method_reasons(m, method, Some(&build.id), &model.record);
    if let Some(why) = reasons.into_iter().next() {
        return Err(E::invalid("speculative_method_unavailable", why));
    }
    if !method.needs_drafter {
        if new.drafter_model_id.is_some() && !new.drafter_kept {
            return Err(E::invalid(
                "drafter_not_needed",
                format!("{} needs no Drafter", method.name),
            ));
        }
        return Ok(None);
    }
    let drafter_id = new.drafter_model_id.as_ref().ok_or_else(|| {
        E::invalid(
            "drafter_required",
            format!("{} needs a Drafter: choose one", method.name),
        )
    })?;
    let drafter = inner.library.model(drafter_id).ok_or_else(|| {
        E::invalid(
            "drafter_not_found",
            format!("No Drafter `{drafter_id}` in the Model Library"),
        )
    })?;
    if let Some(why) = speculative::drafter_reason(method, &model.record, &drafter.record) {
        return Err(E::invalid("drafter_unsuitable", why));
    }
    Ok(Some(drafter_id.clone()))
}

fn validate_name(name: &str) -> Result<(), ProfileError> {
    if name.is_empty() {
        return Err(ProfileError::invalid(
            "invalid_name",
            "The name can't be empty",
        ));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(ProfileError::invalid(
            "invalid_name",
            format!("The name is longer than {MAX_NAME_CHARS} characters"),
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(ProfileError::invalid(
            "invalid_name",
            "The name can't contain control characters",
        ));
    }
    Ok(())
}

/// The name a copy of `base` starts from, kept inside the name limit.
fn copy_name(base: &str) -> String {
    const SUFFIX: &str = " copy";
    let budget = MAX_NAME_CHARS.saturating_sub(SUFFIX.chars().count());
    let head: String = base.chars().take(budget).collect();
    format!("{head}{SUFFIX}")
}

/// `base`, or `base-2`, `base-3`, ... whichever is free.
fn free_name(base: &str, profiles: &[LaunchProfile]) -> String {
    (1..)
        .map(|n| {
            if n == 1 {
                base.to_owned()
            } else {
                format!("{base}-{n}")
            }
        })
        .find(|name| !profiles.iter().any(|p| &p.name == name))
        .expect("some suffix is free")
}

/// `p-<8 hex>`, unique among `profiles`.
fn new_id(profiles: &[LaunchProfile]) -> String {
    loop {
        let id = format!("p-{}", short_random_hex());
        if !profiles.iter().any(|p| p.id == id) {
            return id;
        }
    }
}

/// 8 hex digits, different on every call.
pub(crate) fn short_random_hex() -> String {
    use sha2::Digest;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let digest = sha2::Sha256::digest(format!("{nanos}:{n}:{}", std::process::id()));
    crate::files::hex(&digest[..4])
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn load(path: &Path) -> Vec<LaunchProfile> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return vec![],
        Err(e) => {
            tracing::warn!("cannot read {}: {e}", path.display());
            return vec![];
        }
    };
    match serde_json::from_str::<ProfilesFile>(&text) {
        Ok(f) => f.profiles,
        Err(e) => {
            // Keep the unreadable file for the user; never overwrite it.
            let bad = path.with_extension("json.bad");
            tracing::warn!(
                "{} is not a valid Launch Profile file ({e}); moved to {}",
                path.display(),
                bad.display()
            );
            let _ = std::fs::rename(path, bad);
            vec![]
        }
    }
}

fn save(path: &Path, profiles: &[LaunchProfile]) -> std::io::Result<()> {
    let data = serde_json::to_vec_pretty(&ProfilesFile {
        profiles: profiles.to_vec(),
    })
    .expect("profiles serialize");
    write_atomic(path, &data)
}
