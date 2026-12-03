#!/usr/bin/env bash
# Install or upgrade Dalinar on this PC with one command (ticket 32).
#
#   ./install.sh               the newest dalinar-*.pkg.tar.zst next to this script
#                              (or, if there is none, in the current folder);
#                              when no package is anywhere, this is treated as
#                              a clone of the Release Repo and bootstrap mode
#                              fetches `latest` from the Release Location,
#                              verifies the signature, installs the verified package
#   ./install.sh FOLDER|FILE   the newest package in FOLDER, or exactly FILE
#
# Every local-mode pick (adjacent newest, $PWD fallback, a named folder or
# file — ticket 53) is verified against the release key from its sibling
# `.minisig` before `pacman -U`, the same discipline bootstrap mode uses: an
# unsigned or mismatched package is refused and nothing installs.
#
# Run it as the user who will own the Models and Instances, not as root:
# `pacman -U` and the fresh-install copy of the self-update config run
# with sudo. On a fresh install it copies the package's canonical
# self-update config to /etc/dalinar/self-update.toml (root-owned, mode
# 644, as ADR-0010 requires); an existing config is never touched. Then,
# only for what isn't done yet: `loginctl enable-linger` (start at boot,
# before any login) and `systemctl --user enable --now dalinar.service`.
# Safe to re-run: an upgrade of an enabled service is just `pacman -U`
# (the package restarts the service itself). See README.md in this folder
# (ADR-0006, ADR-0008, ADR-0012).

set -euo pipefail

die() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }

# The Release Location and release public key a bootstrap install needs,
# embedded so a brand-new machine self-installs with nothing carried by
# hand (ADR-0012). DALINAR_RELEASE_LOCATION, DALINAR_RELEASE_KEY and
# DALINAR_MINISIGN are test seams (stub Release Location, stub key, stub
# minisign; crates/dalinar/tests/install_script.rs). DALINAR_MINISIGN is the
# shared seam with fetch-from-release-repo.sh.
release_location_default="https://raw.githubusercontent.com/NamelessTed/dalinar-releases/main/releases/"
release_key_default="RWSgxIlGEaIvJVn5Yf4I46lPC4DNhvv5qgcVmJkCVl5EdyJ/VhW7/9qO"

# Bootstrap mode (ticket 04): no package next to the script means this is a
# clone of the Release Repo. Fetch `latest`, download the package and its
# .minisig, and verify signature, key, and the signed trusted comment with
# fetch-from-release-repo.sh (the ticket 01 tool, next to this script).
# Every refusal — bad signature, foreign key, renamed package, truncated
# download, `latest` naming a missing package — stops here, before
# sudo pacman -U, so nothing installs. On success, stdout carries the
# verified package path; progress goes to stderr.
bootstrap_fetch() {
    local fetch="$here/fetch-from-release-repo.sh"
    local base key dir name pub mcmd
    base="${DALINAR_RELEASE_LOCATION:-$release_location_default}"
    key="${DALINAR_RELEASE_KEY:-$release_key_default}"
    [[ -f "$fetch" ]] || die "no fetch-from-release-repo.sh next to this script (run install.sh from a clone of the Release Repo)"
    command -v curl >/dev/null || die "bootstrap needs curl"
    command -v sha256sum >/dev/null || die "bootstrap needs coreutils (sha256sum)"
    mcmd="${DALINAR_MINISIGN:-minisign}"
    if ! command -v "$mcmd" >/dev/null; then
        # A brand-new machine has no minisign: the package ships it only as
        # optdepends, not as a dependency. Install it before verifying.
        echo "==> Installing minisign to verify the release signature" >&2
        sudo pacman -S --needed --noconfirm minisign
    fi
    dir="$(mktemp -d -t dalinar-bootstrap-XXXXXX)"
    bootstrap_dir="$dir"
    pub="$dir/minisign.pub"
    printf 'untrusted comment: the embedded release public key\n%s\n' "$key" > "$pub"
    echo "==> Fetching 'latest' from the Release Location" >&2
    # The fetch tool writes its progress on stdout; send it to the terminal
    # (stderr) so the function's stdout carries only the package path.
    "$fetch" "$base" --pubkey "$pub" --outdir "$dir" 1>&2 \
        || die "bootstrap refused: nothing installed (see the failure above)"
    name="$(tr -d '[:space:]' < "$dir/latest")"
    [[ -f "$dir/$name" ]] || die "bootstrap refused: the verified package is missing"
    echo "==> Verified by the release key: $name" >&2
    printf '%s' "$dir/$name"
}

if [[ "$(id -u)" == 0 ]]; then
    die "run this as the user who will own Dalinar, not as root (it asks sudo for pacman itself)"
fi

# Local mode (ticket 53): a folder arg, a named file, the newest package
# adjacent to the script, or the $PWD fallback are not the Release Location
# bootstrap mode fetches from, so this re-proves the picked package against
# the release key itself before anything installs. Bootstrap mode already
# verified through fetch-from-release-repo.sh and is not re-checked here.
# DALINAR_RELEASE_KEY / DALINAR_MINISIGN are the same test seams bootstrap
# mode uses (crates/dalinar/tests/install_script.rs).
verify_local() {
    local pkg="$1" name sig key mcmd tc bound f
    name="$(basename "$pkg")"
    sig="$pkg.minisig"
    key="${DALINAR_RELEASE_KEY:-$release_key_default}"
    [[ -f "$sig" ]] \
        || die "refusing to install $name: no signature file ($name.minisig) next to it — nothing was installed"
    mcmd="${DALINAR_MINISIGN:-minisign}"
    if ! command -v "$mcmd" >/dev/null; then
        echo "==> Installing minisign to verify the release signature" >&2
        sudo pacman -S --needed --noconfirm minisign
    fi
    echo "verifying signature with public key:" >&2
    if ! "$mcmd" -V -m "$pkg" -x "$sig" -P "$key"; then
        die "refusing to install $name: signature verification failed — nothing was installed"
    fi
    tc="$(sed -n 3p "$sig")"
    case $tc in
        "trusted comment: "*) tc=${tc#trusted comment: } ;;
        *) die "refusing to install $name: its .minisig has no trusted comment line — nothing was installed" ;;
    esac
    bound=no
    for f in $tc; do
        [[ "$f" == "file:$name" ]] && bound=yes
    done
    if [[ $bound != yes ]]; then
        die "refusing to install $name: the signature names '$tc', not 'file:$name' — a renamed package cannot install — nothing was installed"
    fi
    echo "==> Verified by the release key: $name" >&2
}

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bootstrap_dir=""

# The newest dalinar package in a folder (version order, debug packages
# and signatures left out); empty if there is none.
newest_in() {
    local f
    for f in "$1"/dalinar-*.pkg.tar.zst; do
        [[ -f "$f" ]] || continue
        [[ "$(basename "$f")" == dalinar-debug-* ]] && continue
        printf '%s\n' "$f"
    done | sort -V | tail -n 1
}

pkg=""
if [[ $# -gt 0 ]]; then
    if [[ -d "$1" ]]; then
        pkg="$(newest_in "$(cd "$1" && pwd)")"
        [[ -n "$pkg" ]] || die "no dalinar-*.pkg.tar.zst in $1"
    elif [[ -f "$1" ]]; then
        pkg="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
    else
        die "$1: no such file or folder"
    fi
else
    pkg="$(newest_in "$here")"
    [[ -n "$pkg" ]] || pkg="$(newest_in "$PWD")"
    [[ -n "$pkg" ]] || pkg="$(bootstrap_fetch)"
fi

if [[ -z "$bootstrap_dir" ]]; then
    verify_local "$pkg"
fi

user="${USER:-$(id -un)}"
upgrade=no
pacman -Q dalinar >/dev/null 2>&1 && upgrade=yes

echo "==> Installing $(basename "$pkg")"
sudo pacman -U "$pkg"
if [[ -n "$bootstrap_dir" ]]; then rm -rf "$bootstrap_dir"; fi

# Self-update config (ticket 02, ADR-0012): copy the canonical example on
# a fresh install; never touch an existing /etc/dalinar/self-update.toml.
# DALINAR_ETC_DIR and DALINAR_EXAMPLE_DIR are test seams standing in for
# the root-owned /etc/dalinar and the packaged example folder; the real
# copy runs as root through sudo.
cfg_dir="${DALINAR_ETC_DIR:-/etc/dalinar}"
cfg="$cfg_dir/self-update.toml"
if [[ ! -f "$cfg" ]]; then
    example_dir="${DALINAR_EXAMPLE_DIR:-/usr/share/doc/dalinar}"
    example=""
    for cand in "$example_dir/self-update.toml.example" "$here/self-update.toml.example"; do
        if [[ -f "$cand" ]]; then example="$cand"; break; fi
    done
    [[ -n "$example" ]] || die "no self-update.toml.example to copy (in $example_dir or next to this script)"
    echo "==> Setting up self-update (copying the canonical config)"
    sudo install -d -m755 "$cfg_dir"
    sudo install -m644 "$example" "$cfg"
fi

if [[ "$(loginctl show-user "$user" -p Linger 2>/dev/null)" != "Linger=yes" ]]; then
    echo "==> Starting your user services at boot (lingering)"
    loginctl enable-linger
fi

if ! systemctl --user is-enabled --quiet dalinar.service 2>/dev/null; then
    echo "==> Enabling and starting dalinar.service"
    systemctl --user enable --now dalinar.service
fi

echo
if [[ $upgrade == yes ]]; then
    echo "Dalinar is upgraded. Open http://127.0.0.1:8400/"
else
    echo "Dalinar is installed and running. Open http://127.0.0.1:8400/"
    echo "The first-run wizard checks Podman, the GPUs and your groups."
    echo "Reboot once afterwards, so group and locked-memory changes reach the service."
fi
