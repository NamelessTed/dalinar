//! The tray menu: Open, the running Instances with their state, Kill All.
//!
//! Pure: the menu is built from the `instances` payload (`InstancesView`,
//! the same JSON as `GET /api/instances`), so the tray contents are testable
//! without a desktop session.

use serde_json::Value;

/// One tray entry, in menu order.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Open,
    Separator,
    /// A running Instance: its Launch Profile name and its state.
    Instance {
        id: String,
        label: String,
    },
    KillAll,
    Quit,
}

/// The full tray menu for an `InstancesView` payload. Only active Instances
/// (`starting`, `ready`, `stopping`, `restarting`) are listed — the tray
/// shows what is running.
pub fn items(instances: &Value) -> Vec<Item> {
    let mut menu = vec![Item::Open, Item::Separator];
    for i in instances["instances"].as_array().unwrap_or(&Vec::new()) {
        if !is_active(i["state"].as_str().unwrap_or("")) {
            continue;
        }
        menu.push(Item::Instance {
            id: i["id"].as_str().unwrap_or("").to_owned(),
            label: format!(
                "{} — {}",
                i["name"].as_str().unwrap_or("?"),
                state_label(i["state"].as_str().unwrap_or(""))
            ),
        });
    }
    menu.push(Item::Separator);
    menu.push(Item::KillAll);
    menu.push(Item::Quit);
    menu
}

/// What the tray menu shows now. Rebuilding a native menu closes it if the
/// user has it open, so the tray rebuilds only when the entries change
/// (SPEC-C-19); most `instances` payloads only move memory or request counts.
#[derive(Debug, Default)]
pub struct Shown(Option<Vec<Item>>);

impl Shown {
    /// The entries to build for `instances`, or `None` when the menu
    /// already shows exactly these.
    pub fn update(&mut self, instances: &Value) -> Option<Vec<Item>> {
        let next = items(instances);
        if self.0.as_ref() == Some(&next) {
            return None;
        }
        self.0 = Some(next.clone());
        Some(next)
    }

    /// Forget what is shown (building it failed): the next payload rebuilds.
    pub fn forget(&mut self) {
        self.0 = None;
    }
}

/// `InstanceState::is_active` in JSON terms.
fn is_active(state: &str) -> bool {
    matches!(state, "starting" | "ready" | "stopping" | "restarting")
}

fn state_label(state: &str) -> String {
    let mut out = state.to_owned();
    if let Some(first) = out.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    out
}
