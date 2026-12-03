//! How the shell starts: with its window, or (at login) only in the tray.

use dalinar_shell::starts_hidden;

/// The XDG autostart entry runs `dalinar-shell --tray` (SPEC-C-11), so
/// logging in doesn't open a window; the menu entry opens one.
#[test]
fn the_tray_flag_starts_without_a_window() {
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(!starts_hidden(args(&["dalinar-shell"])));
    assert!(starts_hidden(args(&["dalinar-shell", "--tray"])));
    // The program name is not a flag.
    assert!(!starts_hidden(args(&["--tray"])));
}
