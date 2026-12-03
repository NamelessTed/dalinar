#!/usr/bin/env bash
# Build and publish the Mallard ROCm image — the ADR-0004 exception
# (docs/adr/0014-mallard-one-off-compiled-engine-exception.md).
#
# This is NOT part of Dalinar's own install/update pipeline, and it does not
# touch the NAS or minisign: it builds a container image and pushes it
# straight to GHCR, the same way any `podman build && podman push` would.
# Dalinar's installer only ever pulls a pinned `image = { reference, digest }`
# — identical to every other Engine — so nothing here changes how Dalinar
# itself installs or trusts images.
#
#   packaging/mallard/build-and-publish.sh [GHCR_NAMESPACE]
#
# Requires: podman logged in to ghcr.io already (`podman login ghcr.io`),
# curl, jq, python3. Prints the pushed image's registry digest and
# compressed size on success — paste both into crates/dalinar/engines/mallard.toml.
set -euo pipefail

# Pin an EXACT commit on the `mallard` branch — the branch moves, this
# script's output must not (spec: .scratch/mallard-engine/spec.md).
# Re-pin by bumping this and re-running; never build against a moving branch.
OBIT_COMMIT="84b3623f1836ec3f1a58fdce261e90e4ba1d9498"
OBIT_REPO="https://github.com/ObitDevelopment/obit_llama.cpp.git"
GHCR_NAMESPACE="${1:-namelessted}"
IMAGE_NAME="obit-mallard-llamacpp"
# One ROCm Build only, gfx1200 (the owner's RX 9060 XT) — not the fat
# 11-architecture default the Dockerfile ships (spec: "ROCm only, gfx1200").
ROCM_ARCH="gfx1200"
TAG="rocm-${ROCM_ARCH}-${OBIT_COMMIT:0:8}"
IMAGE_REF="ghcr.io/${GHCR_NAMESPACE}/${IMAGE_NAME}:${TAG}"

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
work="${DALINAR_MALLARD_BUILD_DIR:-$HOME/.cache/dalinar-mallard-build}"

die() { echo "build-and-publish: $*" >&2; exit 2; }

command -v podman >/dev/null || die "install podman"
command -v curl >/dev/null || die "install curl"
command -v jq >/dev/null || die "install jq"
command -v python3 >/dev/null || die "install python3"

mkdir -p "$work"
cd "$work"
if [[ -d obit_llama.cpp ]]; then
    git -C obit_llama.cpp fetch origin "$OBIT_COMMIT"
else
    git clone --filter=blob:none "$OBIT_REPO" obit_llama.cpp
fi
cd obit_llama.cpp
git checkout "$OBIT_COMMIT"

# Obit's own kernels have never been run through HIP before (status:
# "Untested" in MALLARD.md). This patch is Dalinar's own fix for the three
# classes of CUDA/HIP incompatibility found compiling it the first time
# (docs/adr/0014): __shfl*_sync calls missing the width arg HIP's shim macro
# requires explicitly (CUDA defaults it to 32 — value-preserving, not a
# behavior change), __ballot_sync needing an 8-byte mask literal under HIP's
# native (non-macro) template, and __cvta_generic_to_shared/cp.async PTX
# (genuinely CUDA-hardware-only) guarded out on HIP exactly like its only
# two call sites already were. See the patch file for the full diff and
# docs/adr/0014 for why Dalinar is doing this at all (the one-off exception).
echo "Applying packaging/mallard/0001-hip-rocm-portability.patch ..."
git apply --check "$here/0001-hip-rocm-portability.patch" || die "patch no longer applies cleanly — re-derive it against $OBIT_COMMIT"
git apply "$here/0001-hip-rocm-portability.patch"

echo "Building $IMAGE_REF (target: server, ${ROCM_ARCH} only) ..."
# --cpuset-cpus caps parallelism below the host's full core count: the
# Dockerfile's own `-j$(nproc)` can OOM a loaded desktop otherwise. Adjust
# for the build host's free RAM.
podman build -f .devops/rocm.Dockerfile --target server \
    --cpuset-cpus=0-7 \
    --build-arg ROCM_DOCKER_ARCH="$ROCM_ARCH" \
    --build-arg APP_VERSION="mallard-1.0-${OBIT_COMMIT:0:8}-patched" \
    --build-arg APP_REVISION="$OBIT_COMMIT" \
    -t "$IMAGE_REF" \
    .

echo "Pushing $IMAGE_REF ..."
podman push "$IMAGE_REF"

# The locally-reported `podman inspect ... Digest` is NOT necessarily the
# registry's digest (podman's push can re-encode the manifest). Read the
# authoritative digest back from the registry itself, the same way
# Dalinar's own image_pins test does for every other Engine.
authfile="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/containers/auth.json"
[[ -f "$authfile" ]] || authfile="$HOME/.config/containers/auth.json"
[[ -f "$authfile" ]] || die "no podman auth file found — podman login ghcr.io first"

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
echo "Paste into crates/dalinar/engines/mallard.toml [[builds]].image:"
echo "  image = { reference = \"$IMAGE_REF\", digest = \"$digest\", download_bytes = $bytes }"
echo "  version = \"$OBIT_COMMIT\""
echo
echo "Reminder: flip the package to Public on github.com (Profile -> Packages ->"
echo "$IMAGE_NAME -> Package settings -> Change visibility) — Dalinar's installer"
echo "pulls anonymously, with no stored credentials, same as every other Engine."
