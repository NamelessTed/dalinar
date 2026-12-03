//! Ticket 35: the desktop window remembers its size, place and
//! maximized state across restarts (`shell.json` under the config dir),
//! and never reopens somewhere no current screen can show.

use dalinar_shell::window_state;
use dalinar_shell::window_state::{Geometry, Monitor, Placement};

#[test]
fn a_saved_window_reopens_at_its_size_place_and_maximized_state() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("shell.json");
    let screens = [Monitor {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    }];

    let left = Geometry {
        position: Some((100, 80)),
        size: Some((1360, 900)),
        maximized: false,
    };
    window_state::save(&file, left).unwrap();
    let reopened = window_state::load(&file, &screens);
    assert_eq!(
        reopened,
        Placement {
            position: Some((100, 80)),
            width: 1360,
            height: 900,
            maximized: false
        }
    );

    // A window left maximized reopens maximized; the size and place
    // stored beside it are what un-maximizing comes back to.
    let zoomed = Geometry {
        position: Some((-400, 40)),
        size: Some((800, 600)),
        maximized: true,
    };
    window_state::save(&file, zoomed).unwrap();
    let reopened = window_state::load(&file, &screens);
    assert!(reopened.maximized);
    assert_eq!(reopened.position, Some((-400, 40)));
    assert_eq!(reopened.width, 800);
    assert_eq!(reopened.height, 600);
}

#[test]
fn a_missing_state_file_reopens_at_the_default_placement() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("shell.json");
    let screens = [Monitor {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    }];
    assert_eq!(
        window_state::load(&file, &screens),
        Placement::default_placement()
    );
    // Reading is not writing: nothing was stored, so nothing appears.
    assert!(!file.exists());
}

#[test]
fn a_place_off_every_screen_reopens_at_the_default_place() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("shell.json");
    let screens = [Monitor {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    }];
    window_state::save(
        &file,
        Geometry {
            position: Some((999999, 999999)),
            size: Some((1360, 900)),
            maximized: false,
        },
    )
    .unwrap();

    let reopened = window_state::load(&file, &screens);
    // The place falls back to the desktop's own; the size the user
    // left the window at is kept.
    assert_eq!(reopened.position, None);
    assert_eq!(reopened.width, 1360);
    assert_eq!(reopened.height, 900);
    assert!(!reopened.maximized);
}

#[test]
fn a_place_on_the_left_monitor_keeps_a_negative_position() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("shell.json");
    let screens = [
        Monitor {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        },
        Monitor {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        },
    ];
    window_state::save(
        &file,
        Geometry {
            position: Some((-800, 40)),
            size: Some((1280, 860)),
            maximized: false,
        },
    )
    .unwrap();
    assert_eq!(
        window_state::load(&file, &screens).position,
        Some((-800, 40))
    );
}

#[test]
fn a_corrupt_state_file_reopens_at_the_defaults_without_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("shell.json");
    let screens = [Monitor {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    }];
    std::fs::write(&file, "{ not json").unwrap();

    assert_eq!(
        window_state::load(&file, &screens),
        Placement::default_placement()
    );
    // The unreadable file is kept where it can be seen, not overwritten
    // blind by the next save.
    assert!(file.with_extension("json.bad").exists());
}

#[test]
fn a_partly_stored_state_file_fills_in_the_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("shell.json");
    let screens = [Monitor {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    }];
    std::fs::write(&file, "{\"maximized\": true}").unwrap();

    let reopened = window_state::load(&file, &screens);
    assert!(reopened.maximized);
    assert_eq!(reopened.position, None);
    assert_eq!(reopened.width, 1280);
    assert_eq!(reopened.height, 860);
}

#[test]
fn the_state_file_lives_under_the_config_dir() {
    let env = |vars: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_owned())
        }
    };
    assert_eq!(
        window_state::state_path_from(&env(&[
            ("XDG_CONFIG_HOME", "/etc/xdg"),
            ("HOME", "/home/u")
        ])),
        std::path::PathBuf::from("/etc/xdg/dalinar/shell.json")
    );
    assert_eq!(
        window_state::state_path_from(&env(&[("HOME", "/home/u")])),
        std::path::PathBuf::from("/home/u/.config/dalinar/shell.json")
    );
    assert_eq!(
        window_state::state_path_from(&env(&[("XDG_CONFIG_HOME", ""), ("HOME", "")])),
        std::path::PathBuf::from("./.config/dalinar/shell.json")
    );
}
