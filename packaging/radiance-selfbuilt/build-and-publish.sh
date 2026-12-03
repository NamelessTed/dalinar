#!/usr/bin/env bash
# Build and publish the Radiance self-built ROCm image -- the second,
# separate ADR-0004 exception
# (docs/adr/0015-radiance-selfbuilt-second-compiled-engine-exception.md).
#
# This does NOT touch the existing `radiance` Engine/manifest/image in any
# way, and it is not part of Dalinar's own install/update pipeline -- it
# builds a container image and pushes it straight to GHCR, the same way
# any `podman build && podman push` would. Dalinar's installer only ever
# pulls a pinned `image = { reference, digest }`, identical to every other
# Engine.
#
#   packaging/radiance-selfbuilt/build-and-publish.sh [GHCR_NAMESPACE]
#
# Requires: podman logged in to ghcr.io already (`podman login ghcr.io`),
# curl, jq, python3, git. Prints the pushed image's registry digest and
# compressed size on success -- paste both into
# crates/dalinar/engines/radiance-selfbuilt.toml.
set -euo pipefail

# Pin an EXACT commit on codeberg.org/StillDeadcode/radiance's `main` branch
# (spec: .scratch/radiance-selfbuilt/spec.md; ADR-0015). Re-pin by bumping
# this and re-running -- never build against a moving branch.
RADIANCE_COMMIT="fe12b49"
RADIANCE_VERSION="2.4.1"
RADIANCE_REPO="https://codeberg.org/StillDeadcode/radiance.git"
GHCR_NAMESPACE="${1:-namelessted}"
IMAGE_NAME="radiance-selfbuilt"
# Strict superset of the official image's own default
# (gfx1201;gfx12-generic;gfx11-generic;gfx1151) plus gfx1200, the owner's
# RX 9060 XT -- never a narrower list than upstream's own, so the brother's
# gfx1201 setup loses nothing by this Engine existing (ADR-0015).
GPU_TARGETS="gfx1200;gfx1201;gfx12-generic;gfx11-generic;gfx1151"
TAG="rocm-gfx1200-gfx1201-${RADIANCE_COMMIT}"
IMAGE_REF="ghcr.io/${GHCR_NAMESPACE}/${IMAGE_NAME}:${TAG}"

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
work="${DALINAR_RADIANCE_BUILD_DIR:-$HOME/.cache/dalinar-radiance-selfbuilt-build}"

die() { echo "build-and-publish: $*" >&2; exit 2; }

command -v podman >/dev/null || die "install podman"
command -v curl >/dev/null || die "install curl"
command -v jq >/dev/null || die "install jq"
command -v python3 >/dev/null || die "install python3"

mkdir -p "$work"
cd "$work"
if [[ -d radiance ]]; then
    git -C radiance fetch origin
else
    git clone --filter=blob:none "$RADIANCE_REPO" radiance
fi
cd radiance
git checkout "$RADIANCE_COMMIT"

actual_version=$(git show "${RADIANCE_COMMIT}:CMakeLists.txt" | sed -n 's/^project(radiance VERSION \([0-9.]*\).*/\1/p')
[[ "$actual_version" == "$RADIANCE_VERSION" ]] || die "pinned commit reports version $actual_version, expected $RADIANCE_VERSION -- update RADIANCE_VERSION"

sha=$(git rev-parse --short=12 "${RADIANCE_COMMIT}^{commit}")

echo "Building $IMAGE_REF (GPU_TARGETS=$GPU_TARGETS) ..."
# docker/build.sh builds on `docker buildx`, which needs a running dockerd
# this host doesn't have socket access to without sudo -- build directly
# with podman instead (buildah's Dockerfile frontend understands the
# `# syntax=docker/dockerfile:1` multi-stage build this Dockerfile uses),
# same approach packaging/mallard/build-and-publish.sh already uses.
# `git archive` keeps the build context to committed files only, matching
# what docker/build.sh itself does.
git archive --format=tar "$sha" | podman build \
    --build-arg "GPU_TARGETS=${GPU_TARGETS}" \
    --build-arg "VERSION=${RADIANCE_VERSION}" \
    --build-arg "REVISION=${sha}" \
    -t "$IMAGE_REF" \
    -f Dockerfile \
    -

echo "Pushing $IMAGE_REF ..."
podman push "$IMAGE_REF"

# The locally-reported `podman inspect ... Digest` is NOT necessarily the
# registry's digest (podman's push can re-encode the manifest). Read the
# authoritative digest back from the registry itself, the same way every
# other pin in this project does.
authfile="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/containers/auth.json"
[[ -f "$authfile" ]] || authfile="$HOME/.config/containers/auth.json"
[[ -f "$authfile" ]] || die "no podman auth file found -- podman login ghcr.io first"

gh_user=$(python3 -c "import json,base64; d=json.load(open('$authfile')); print(base64.b64decode(d['auths']['ghcr.io']['auth']).decode().split(':',1)[0])")
gh_tok=$(python3 -c "import json,base64; d=json.load(open('$authfile')); print(base64.b64decode(d['auths']['ghcr.io']['auth']).decode().split(':',1)[1])")
bearer=$(curl -s -u "$gh_user:$gh_tok" \
    "https://ghcr.io/token?service=ghcr.io&scope=repository:${GHCR_NAMESPACE}/${IMAGE_NAME}:pull" | jq -r .token)

manifest=$(mktemp)
headers=$(mktemp)
trap 'rm -f "$manifest" "$headers"' EXIT
curl -s -H "Authorization: Bearer $bearer" \
    -H "Accept: application/vnd.oci.image.manifest.v1+json" \
    "https://ghcr.io/v2/${GHCR_NAMESPACE}/${IMAGE_NAME}/manifests/${TAG}" \
    -D "$headers" -o "$manifest"

digest=$(grep -i "docker-content-digest" "$headers" | awk '{print $2}' | tr -d '\r')
bytes=$(python3 -c "import json; d=json.load(open('$manifest')); print(sum(l['size'] for l in d.get('layers', [])))")

echo
echo "Published: $IMAGE_REF"
echo "Registry digest: $digest"
echo "Compressed download_bytes: $bytes"
echo
echo "Paste into crates/dalinar/engines/radiance-selfbuilt.toml [[builds]].image:"
echo "  image = { reference = \"$IMAGE_REF\", digest = \"$digest\", download_bytes = $bytes }"
echo "  version = \"${RADIANCE_COMMIT}\""
echo
echo "Reminder: flip the package to Public on github.com (Profile -> Packages ->"
echo "$IMAGE_NAME -> Package settings -> Change visibility) -- Dalinar's installer"
echo "pulls anonymously, with no stored credentials, same as every other Engine."
