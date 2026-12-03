//! Release package file names: `dalinar-<pkgver>-<pkgrel>-<arch>.pkg.tar.zst`.
//!
//! The name is the only place a release's version lives before the package
//! is opened, and it is what the signature's trusted comment names, so the
//! version a user approves is bound to the signed file. Anything else (a
//! path, another package, another compression) is refused.

use std::fmt;

/// The only package Self-Update installs.
pub const PACKAGE_NAME: &str = "dalinar";

/// A valid release package file name, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageFile {
    file_name: String,
    /// `pkgver-pkgrel`, as `pacman -Q` prints it.
    version: String,
}

/// Why a file name isn't a release package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotAPackage(pub String);

impl fmt::Display for NotAPackage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}` is not a Dalinar release package name", self.0)
    }
}

const SUFFIX: &str = ".pkg.tar.zst";
const ARCHES: &[&str] = &["x86_64", "any"];

impl PackageFile {
    /// Parse a bare file name (no directory).
    pub fn parse(file_name: &str) -> Result<Self, NotAPackage> {
        let bad = || NotAPackage(file_name.chars().take(200).collect());
        if file_name.len() > 200 {
            return Err(bad());
        }
        let stem = file_name.strip_suffix(SUFFIX).ok_or_else(bad)?;
        let rest = stem
            .strip_prefix(PACKAGE_NAME)
            .and_then(|r| r.strip_prefix('-'))
            .ok_or_else(bad)?;
        // <pkgver>-<pkgrel>-<arch>; pkgver never contains '-'.
        let mut parts = rest.rsplitn(3, '-');
        let (arch, pkgrel, pkgver) = match (parts.next(), parts.next(), parts.next()) {
            (Some(a), Some(r), Some(v)) => (a, r, v),
            _ => return Err(bad()),
        };
        if !ARCHES.contains(&arch) || !valid_pkgver(pkgver) || !valid_pkgrel(pkgrel) {
            return Err(bad());
        }
        Ok(Self {
            file_name: file_name.to_owned(),
            version: format!("{pkgver}-{pkgrel}"),
        })
    }

    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// `pkgver-pkgrel`, e.g. `0.2.0.r130.gabcdef0-1`.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The detached signature's file name: `<package>.minisig`.
    pub fn signature_name(&self) -> String {
        format!("{}.minisig", self.file_name)
    }
}

/// pacman's pkgver: letters, digits, `.`, `_`, `+` (no `-`, no `:` epoch,
/// which makepkg-built private packages never use); starts alphanumeric.
fn valid_pkgver(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 100
        && v.as_bytes()[0].is_ascii_alphanumeric()
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+".contains(&b))
}

/// pkgrel: digits, optionally `.digits`.
fn valid_pkgrel(r: &str) -> bool {
    let mut it = r.splitn(2, '.');
    let digits = |s: &str| !s.is_empty() && s.len() <= 8 && s.bytes().all(|b| b.is_ascii_digit());
    it.next().is_some_and(digits) && it.next().is_none_or(digits)
}
