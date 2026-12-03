//! The tray menu: Open, the running Instances with their state, Kill All.

use serde_json::json;

use dalinar_shell::tray::{Item, Shown, items};

#[test]
fn tray_menu_lists_running_instances_with_their_state() {
    let instances = json!({"instances": [
        {"id": "i-1", "name": "Aria", "state": "ready"},
        {"id": "i-2", "name": "Kaladin", "state": "starting"},
        {"id": "i-3", "name": "Szeth", "state": "stopped"}
    ]});
    let menu = items(&instances);
    assert_eq!(menu[0], Item::Open);
    assert_eq!(menu[1], Item::Separator);
    assert_eq!(
        menu[2],
        Item::Instance {
            id: "i-1".into(),
            label: "Aria — Ready".into()
        }
    );
    assert_eq!(
        menu[3],
        Item::Instance {
            id: "i-2".into(),
            label: "Kaladin — Starting".into()
        }
    );
    assert_eq!(menu[4], Item::Separator);
    assert_eq!(menu[5], Item::KillAll);
    assert_eq!(menu[6], Item::Quit);
}

/// SPEC-C-19: rebuilding a native menu closes it if the user has it open,
/// so the tray rebuilds only when the entries change, not on every
/// `instances` payload (each one also carries memory and request counts).
#[test]
fn the_menu_is_rebuilt_only_when_its_entries_change() {
    let mut shown = Shown::default();
    let ready = json!({"instances": [
        {"id": "i-1", "name": "Aria", "state": "ready", "memory_bytes": 1}
    ]});
    assert!(
        shown.update(&ready).is_some(),
        "the first payload builds the menu"
    );
    let same_entries = json!({"instances": [
        {"id": "i-1", "name": "Aria", "state": "ready", "memory_bytes": 2}
    ]});
    assert!(
        shown.update(&same_entries).is_none(),
        "nothing the menu shows changed"
    );
    let stopping = json!({"instances": [
        {"id": "i-1", "name": "Aria", "state": "stopping"}
    ]});
    let entries = shown.update(&stopping).expect("the state label changed");
    assert!(entries.contains(&Item::Instance {
        id: "i-1".into(),
        label: "Aria — Stopping".into()
    }));
}
