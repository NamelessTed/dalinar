//! Install records: which Engine Builds are installed, persisted as
//! `<data_dir>/installer/installs.json` (written atomically).

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One installed Engine Build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRecord {
    pub engine_id: String,
    pub build_id: String,
    /// The Build's pinned version at install time.
    pub version: String,
    /// The image reference that was pulled.
    pub image: String,
    /// The digest the image was verified against, if the manifest pins one.
    pub digest: Option<String>,
    /// The container runtime's image id.
    pub image_id: String,
    pub disk_bytes: u64,
    /// Seconds since the Unix epoch.
    pub installed_at: u64,
    /// The version Instances launch from. Older records are kept for
    /// rollback (ticket 15); a record loaded without this flag (an
    /// installs.json from before updates) is promoted to active on load.
    #[serde(default)]
    pub active: bool,
    /// The GPU architectures the installed image declares in the Build's
    /// `gpu_architectures_label`, when it has one (28).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_architectures: Option<Vec<String>>,
    /// A tarball Build (29): the directory its release archive was unpacked
    /// into, relative to this record store's directory (an absolute path
    /// would break when the data directory moves), and where the Engine
    /// Manifest says those files belong inside the container. `None` for an
    /// image Build, whose Engine is inside the image itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_container_path: Option<String>,
}

/// Where a record's unpacked files live, resolved against the store's
/// directory (29).
pub fn archive_path(record: &InstallRecord, dir: &Path) -> Option<PathBuf> {
    record.archive_dir.as_ref().map(|d| dir.join(d))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RecordsFile {
    installs: Vec<InstallRecord>,
}

pub struct RecordStore {
    path: PathBuf,
}

impl RecordStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("installs.json"),
        }
    }

    /// The directory records live in: where a tarball Build's unpacked files
    /// are resolved from (29).
    pub fn dir(&self) -> PathBuf {
        self.path
            .parent()
            .expect("records path has a parent")
            .to_owned()
    }

    /// Every record on disk. A missing file means nothing is installed. An
    /// unreadable file is moved aside (`installs.json.bad`) and logged, so a
    /// later save can't silently overwrite what it held.
    pub fn load(&self) -> Vec<InstallRecord> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return vec![],
            Err(e) => {
                tracing::warn!("cannot read {}: {e}", self.path.display());
                return vec![];
            }
        };
        match serde_json::from_str::<RecordsFile>(&text) {
            Ok(f) => f.installs,
            Err(e) => {
                let bad = self.path.with_extension("json.bad");
                tracing::warn!(
                    "{} is not a valid install record file ({e}); moved to {}",
                    self.path.display(),
                    bad.display()
                );
                let _ = std::fs::rename(&self.path, bad);
                vec![]
            }
        }
    }

    /// Replace the file with `records` (temp file + rename).
    pub fn save(&self, records: Vec<InstallRecord>) -> io::Result<()> {
        let data = serde_json::to_vec_pretty(&RecordsFile { installs: records })
            .expect("install records serialize");
        crate::files::write_atomic(&self.path, &data)
    }
}
