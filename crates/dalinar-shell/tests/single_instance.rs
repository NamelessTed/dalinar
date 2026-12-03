//! SPEC-C-19: one desktop shell per user session. A second launch (the app
//! menu entry while the autostarted shell sits in the tray) must not open a
//! second window and tray icon: it asks the running shell to show its
//! window, then exits.

use std::sync::mpsc;
use std::time::Duration;

use dalinar_shell::single_instance::{Claim, claim, runtime_dir_from, show_running};

#[test]
fn the_second_claim_finds_the_first_shell_running() {
    let dir = tempfile::tempdir().unwrap();
    let Claim::First(first) = claim(dir.path()).unwrap() else {
        panic!("the first shell gets the claim");
    };
    assert!(matches!(claim(dir.path()).unwrap(), Claim::Running));
    drop(first);
    // The claim is released with the shell (the kernel drops the lock even
    // if the shell crashes), so the next launch is the first again.
    assert!(matches!(claim(dir.path()).unwrap(), Claim::First(_)));
}

#[test]
fn a_second_launch_asks_the_running_shell_to_show_its_window() {
    let dir = tempfile::tempdir().unwrap();
    let Claim::First(first) = claim(dir.path()).unwrap() else {
        panic!("the first shell gets the claim");
    };
    let (tx, rx) = mpsc::channel();
    first.on_show(move || tx.send(()).unwrap());

    assert!(matches!(claim(dir.path()).unwrap(), Claim::Running));
    show_running(dir.path()).unwrap();
    rx.recv_timeout(Duration::from_secs(5))
        .expect("the running shell was asked to show its window");

    show_running(dir.path()).unwrap();
    rx.recv_timeout(Duration::from_secs(5))
        .expect("every later launch asks again");
}

#[test]
fn a_socket_left_by_a_crashed_shell_does_not_block_the_next_one() {
    let dir = tempfile::tempdir().unwrap();
    // A crashed shell leaves its socket file behind, but no lock holder.
    let stale = std::os::unix::net::UnixListener::bind(dir.path().join("dalinar-shell.sock"));
    drop(stale);
    let Claim::First(first) = claim(dir.path()).unwrap() else {
        panic!("a stale socket is not a running shell");
    };
    let (tx, rx) = mpsc::channel();
    first.on_show(move || tx.send(()).unwrap());
    show_running(dir.path()).unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn the_claim_lives_in_the_session_runtime_dir() {
    let env = |vars: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_owned())
        }
    };
    assert_eq!(
        runtime_dir_from(&env(&[
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("HOME", "/home/u")
        ])),
        std::path::PathBuf::from("/run/user/1000")
    );
    assert_eq!(
        runtime_dir_from(&env(&[("XDG_RUNTIME_DIR", ""), ("HOME", "/home/u")])),
        std::path::PathBuf::from("/home/u/.cache/dalinar")
    );
}
