//! pacman's version comparison: a port of libalpm's `alpm_pkg_vercmp`
//! (`[epoch:]version[-release]`, segments compared as rpmvercmp does).
//! Self-update offers a release only when it is newer than the running one
//! by this order, and the helper refuses anything not newer than what
//! pacman has installed.

use std::cmp::Ordering;

/// Compare two pacman versions, as `vercmp a b` does.
pub fn vercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let (e1, v1, r1) = parse_evr(a);
    let (e2, v2, r2) = parse_evr(b);
    let mut ret = rpmvercmp(e1, e2);
    if ret == Ordering::Equal {
        ret = rpmvercmp(v1, v2);
        if ret == Ordering::Equal
            && let (Some(r1), Some(r2)) = (r1, r2)
        {
            ret = rpmvercmp(r1, r2);
        }
    }
    ret
}

/// Split `epoch:version-release`. A missing epoch is `0`; the release is
/// whatever follows the last `-`.
fn parse_evr(evr: &str) -> (&str, &str, Option<&str>) {
    let digits = evr.bytes().take_while(u8::is_ascii_digit).count();
    let (epoch, rest) = if evr.as_bytes().get(digits) == Some(&b':') {
        let e = &evr[..digits];
        (if e.is_empty() { "0" } else { e }, &evr[digits + 1..])
    } else {
        ("0", evr)
    };
    match rest.rfind('-') {
        Some(i) => (epoch, &rest[..i], Some(&rest[i + 1..])),
        None => (epoch, rest, None),
    }
}

fn rpmvercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let (a, b) = (a.as_bytes(), b.as_bytes());
    // `one`/`two` walk each string; `p1`/`p2` mark where the previous
    // segment ended, so separator runs can be compared by length.
    let (mut one, mut two) = (0usize, 0usize);
    let (mut p1, mut p2) = (0usize, 0usize);
    let at = |s: &[u8], i: usize| s.get(i).copied().unwrap_or(0);

    while at(a, one) != 0 && at(b, two) != 0 {
        while at(a, one) != 0 && !at(a, one).is_ascii_alphanumeric() {
            one += 1;
        }
        while at(b, two) != 0 && !at(b, two).is_ascii_alphanumeric() {
            two += 1;
        }
        if at(a, one) == 0 || at(b, two) == 0 {
            break;
        }
        if one - p1 != two - p2 {
            return (one - p1).cmp(&(two - p2));
        }
        p1 = one;
        p2 = two;
        let isnum = at(a, p1).is_ascii_digit();
        if isnum {
            while at(a, p1).is_ascii_digit() {
                p1 += 1;
            }
            while at(b, p2).is_ascii_digit() {
                p2 += 1;
            }
        } else {
            while at(a, p1).is_ascii_alphabetic() {
                p1 += 1;
            }
            while at(b, p2).is_ascii_alphabetic() {
                p2 += 1;
            }
        }
        // `two` is empty here when the segments are of different kinds:
        // a numeric segment is always newer than an alpha one.
        if two == p2 {
            return if isnum {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        let (mut s1, mut s2) = (&a[one..p1], &b[two..p2]);
        if isnum {
            while s1.first() == Some(&b'0') {
                s1 = &s1[1..];
            }
            while s2.first() == Some(&b'0') {
                s2 = &s2[1..];
            }
            if s1.len() != s2.len() {
                return s1.len().cmp(&s2.len());
            }
        }
        match s1.cmp(s2) {
            Ordering::Equal => {}
            other => return other,
        }
        one = p1;
        two = p2;
    }

    let (c1, c2) = (at(a, one), at(b, two));
    if c1 == 0 && c2 == 0 {
        return Ordering::Equal;
    }
    // A remaining alpha segment never beats an empty string.
    if (c1 == 0 && !c2.is_ascii_alphabetic()) || c1.is_ascii_alphabetic() {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}
