#!/usr/bin/env bash
# Publish a Dalinar package to a private release location (ticket 23).
#
#   publish.sh <release dir> <dalinar-*.pkg.tar.zst> [minisign secret key]
#
# Copies the package into <release dir>, signs it with minisign (its default
# trusted comment names the file, which is what Dalinar checks), and points
# `latest` at it. Serve <release dir> over HTTPS, or use it directly as a
# local directory location. Key once: `minisign -G` (put the public key in
# /etc/dalinar/self-update.toml on each Host).
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=../release-package-name.sh
source "$here/../release-package-name.sh"

if [[ $# -lt 2 ]]; then
    sed -n '2,10p' "$0" >&2
    exit 2
fi
dir=$1
pkg=$2
key=${3:-$HOME/.minisign/minisign.key}
name=$(basename -- "$pkg")
if ! is_dalinar_package_name "$name"; then
    echo "publish.sh: $name is not a dalinar package file name" >&2
    exit 2
fi
command -v minisign >/dev/null || { echo "publish.sh: install minisign (pacman -S minisign)" >&2; exit 1; }

mkdir -p -- "$dir"
cp -- "$pkg" "$dir/$name.tmp"
mv -- "$dir/$name.tmp" "$dir/$name"
minisign -S -s "$key" -m "$dir/$name" -x "$dir/$name.minisig"
printf '%s\n' "$name" > "$dir/latest.tmp"
mv -- "$dir/latest.tmp" "$dir/latest"
echo "published $name to $dir"
