#!/usr/bin/env bash
# The Dalinar release package file-name rule (ticket 58): the one place it
# lives. `packaging/arch/publish.sh` and `packaging/nas/publish.sh` both
# `source` this file instead of carrying their own copy of the regex, so the
# two Publish paths can never drift apart on what counts as a valid name.
#
# Shape: dalinar-<pkgver>-<pkgrel>-<arch>.pkg.tar.zst (pacman's own naming;
# see crates/dalinar-release/src/package.rs for the Rust-side parser used by
# the running service, which accepts exactly the same shape).

DALINAR_PACKAGE_NAME_RE='^dalinar-[A-Za-z0-9._+]+-[0-9]+(\.[0-9]+)?-(x86_64|any)\.pkg\.tar\.zst$'

# is_dalinar_package_name <name> — true (exit 0) iff <name> is a well-formed
# Dalinar release package file name.
is_dalinar_package_name() {
    [[ $1 =~ $DALINAR_PACKAGE_NAME_RE ]]
}
