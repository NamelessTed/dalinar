//! Where the shell's window opens and how big it is (ticket 35): the
//! geometry lives in `shell.json` under the config dir —
//! `$XDG_CONFIG_HOME/dalinar`, else `~/.config/dalinar` (the same XDG
//! shape as the service's data dir and `single_instance.runtime_dir`:
//! the environment is read through an injected getter; `$HOME` is never
//! hardcoded) — written when the window is hidden to the tray or the
//! shell quits, read back when the window is created.
//!
//! Numbers are the client-area size and position in physical pixels:
//! Tauri's `inner_position`/`inner_size` and `set_position`/`set_size`
//! are inverses of each other, so the window round-trips exactly with
//! no title-bar math. `position: null` is ticket 20's placement (the
//! desktop manager places the window). Maximized state is a boolean
//! flag: while it is set the size and place are ignored, but they are
//! stored beside it so un-maximizing after a restart comes back to them.
//!
//! Everything is pure: a path and a monitor list in, a placement out,
//! so the rules — defaults on a missing or corrupt file, the off-screen
//! fallback — run without a desktop session.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Ticket 20's window size: the default when nothing usable was stored.
pub const DEFAULT_WIDTH: u32 = 1280;
pub const DEFAULT_HEIGHT: u32 = 860;

const STATE: &str = "shell.json";

/// A screen, in physical pixels: `position`/`size` as Tauri reports its
/// `Monitor`s.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Monitor {
    /// Does this screen contain `(x, y)`?
    pub fn covers(&self, x: i32, y: i32) -> bool {
        x >= self.x
            && x < self.x + self.width as i32
            && y >= self.y
            && y < self.y + self.height as i32
    }
}

/// Where the window should open: the placement read from the state
/// file, with unusable parts already filled in from the defaults.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Placement {
    /// The window's client-area top-left corner in physical pixels
    /// (`inner_position`), or `null` for the desktop's own placement.
    pub position: Option<(i32, i32)>,
    /// The client-area size in physical pixels (`inner_size`); a stored
    /// 0 is replaced with the default on load.
    pub width: u32,
    pub height: u32,
    /// Maximized: the window fills its screen; the size and place above
    /// apply only once it is not maximized.
    pub maximized: bool,
}

impl Placement {
    /// Ticket 20's placement: default size, desktop's own place,
    /// not maximized.
    pub fn default_placement() -> Placement {
        Placement {
            position: None,
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            maximized: false,
        }
    }
}

/// The window's geometry as Tauri can read it right now: an unreadable
/// corner or size is `None`, and then the stored file is left alone
/// rather than overwritten with a hole.
#[derive(Debug, Clone, PartialEq)]
pub struct Geometry {
    pub position: Option<(i32, i32)>,
    pub size: Option<(u32, u32)>,
    pub maximized: bool,
}

/// Where the state file lives: `$XDG_CONFIG_HOME/dalinar/shell.json`,
/// else `~/.config/dalinar/shell.json`.
pub fn state_path() -> PathBuf {
    state_path_from(&|name| std::env::var(name).ok())
}

/// The same, reading the environment through `get` (testable).
pub fn state_path_from(get: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let set = |name| get(name).filter(|v| !v.is_empty());
    match set("XDG_CONFIG_HOME") {
        Some(dir) => PathBuf::from(dir).join("dalinar").join(STATE),
        None => PathBuf::from(set("HOME").unwrap_or_else(|| ".".to_owned()))
            .join(".config")
            .join("dalinar")
            .join(STATE),
    }
}

/// The placement to open the window at, read from `path` and checked
/// against the screens that exist now. A missing file and unreadable or
/// corrupt JSON give the default placement; a saved position on none of
/// `monitors` keeps its size but reverts to the default place, so the
/// window never reopens invisible. An empty `monitors` (the screens
/// could not be read) keeps the saved place rather than dropping it.
pub fn load(path: &Path, monitors: &[Monitor]) -> Placement {
    let mut placed = match read(path) {
        None => return Placement::default_placement(),
        Some(placed) => placed,
    };
    if !on_screen(&placed, monitors) {
        placed.position = None;
    }
    if placed.width == 0 {
        placed.width = DEFAULT_WIDTH;
    }
    if placed.height == 0 {
        placed.height = DEFAULT_HEIGHT;
    }
    placed
}

/// Would the window be visible? A maximized window always is; a saved
/// corner must land on at least one of the current screens.
pub fn on_screen(placed: &Placement, monitors: &[Monitor]) -> bool {
    if placed.maximized || monitors.is_empty() {
        return true;
    }
    match placed.position {
        None => true,
        Some((x, y)) => monitors.iter().any(|m| m.covers(x, y)),
    }
}

/// Store the window's current geometry for the next launch, from what
/// Tauri could read. A window whose size Tauri cannot measure does not
/// replace the last good place.
pub fn save(path: &Path, geometry: Geometry) -> io::Result<()> {
    let (width, height) = match geometry.size {
        None => return Ok(()),
        Some(size) => size,
    };
    let placed = Placement {
        position: geometry.position,
        width,
        height,
        maximized: geometry.maximized,
    };
    let data = serde_json::to_vec_pretty(&placed).map_err(json_io)?;
    dalinar::files::write_atomic(path, &data)
}

/// Read and parse the state file; missing, unreadable or corrupt is
/// `None`. A corrupt file is moved aside (`shell.json.bad`) so the next
/// save cannot silently overwrite what it held — the installer's
/// install records get the same treatment.
fn read(path: &Path) -> Option<Placement> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(e) => {
            eprintln!("dalinar-shell: cannot read {}: {e}", path.display());
            return None;
        }
    };
    match serde_json::from_str::<Placement>(&text) {
        Ok(placed) => Some(placed),
        Err(e) => {
            eprintln!(
                "dalinar-shell: {} is not valid window state ({e}); opening at the defaults",
                path.display()
            );
            let _ = fs::rename(path, path.with_extension("json.bad"));
            None
        }
    }
}

fn json_io(e: serde_json::Error) -> io::Error {
    io::Error::other(e.to_string())
}
