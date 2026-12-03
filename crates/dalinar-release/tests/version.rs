//! pacman's version order (`vercmp`), which decides whether a release is newer.

use std::cmp::Ordering;

use dalinar_release::vercmp;

/// Expected values are what `/usr/bin/vercmp` (pacman 7) prints for each pair.
const PAIRS: &[(&str, &str, i8)] = &[
    ("1.5.0", "1.5.0", 0),
    ("1.5.1", "1.5.0", 1),
    ("1.5.1", "1.5", 1),
    ("1.5.0-1", "1.5.0-2", -1),
    ("1.5.0-1", "1.5.1-1", -1),
    ("1.5.0-2", "1.5.1-1", -1),
    ("1.0a", "1.0alpha", -1),
    ("1.0alpha", "1.0b", -1),
    ("1.0b", "1.0beta", -1),
    ("1.0beta", "1.0pre", -1),
    ("1.0pre", "1.0rc", -1),
    ("1.0rc", "1.0", -1),
    ("1.0", "1.0.a", -1),
    ("1.0.a", "1.0.1", -1),
    ("1.0", "1.0a", 1),
    ("1.5.0-1", "1.5.0", 0),
    ("1:1.0", "2.0", 1),
    ("1.0", "1.0-1", 0),
    ("0.1.0", "0.1.0.r120.gabcdef0", -1),
    ("0.1.0.r100.g92d1299-1", "0.1.0.r101.g0000000-1", -1),
    ("0.1.0.r100.g92d1299-1", "0.1.0.r99.gffffff0-1", 1),
    ("0.1.0.r100.g92d1299-1", "0.1.0.r100.g92d1299-2", -1),
    ("0.2.0.r1.gaaaaaaa-1", "0.1.0.r500.gbbbbbbb-1", 1),
    ("1.0.0", "1.0..0", -1),
    ("1.001", "1.1", 0),
    ("1.0_1", "1.0.1", 0),
    ("2.0", "10.0", -1),
    ("1.2.3-1.1", "1.2.3-1", 1),
    ("a", "1", -1),
    ("1.0-1", "1.0-1.1", -1),
];

fn expected(n: i8) -> Ordering {
    n.cmp(&0)
}

#[test]
fn orders_versions_as_pacman_does() {
    for &(a, b, want) in PAIRS {
        assert_eq!(vercmp(a, b), expected(want), "vercmp {a} {b}");
        assert_eq!(vercmp(b, a), expected(want).reverse(), "vercmp {b} {a}");
    }
}

/// Cross-check against the real `vercmp` when this Host has pacman.
#[test]
#[ignore = "needs /usr/bin/vercmp (pacman)"]
fn agrees_with_the_real_vercmp() {
    for &(a, b, _) in PAIRS {
        let out = std::process::Command::new("/usr/bin/vercmp")
            .args([a, b])
            .output()
            .expect("run vercmp");
        let n: i8 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        assert_eq!(vercmp(a, b), expected(n), "vercmp {a} {b}");
    }
}
