#!/usr/bin/env bash
# fetch-from-release-repo.sh — the verification tool for a Release Location
# (ticket 01, ADR-0012). Plain shell, no credentials: the Release Location is
# untrusted delivery, the release minisign key is the only trust.
#
# Full check (what a Host does at check time):
#   fetch-from-release-repo.sh <base-url> --pubkey <minisign.pub> [--source <local-package>]
#     fetches `latest`, then the package and its `.minisig`; verifies the
#     signature with the release public key (key and comment), and the signed
#     trusted comment must name this exact file (ADR-0010: a signature can't
#     be moved onto a renamed package); with --source checks the sha256 of
#     the fetched bytes against the source build (byte-identity).
#     --outdir <dir> puts the fetched files in <dir> (test seam, used by
#     install.sh bootstrap mode); default is a temp folder.
#     DALINAR_MINISIGN names the minisign command (test seam; default minisign).
#
# Single-file fetch (byte-identity proof for any name, 404 probe):
#   fetch-from-release-repo.sh <base-url> --file <name> [--sha256 <hex>]
#
# <base-url> is the Release Location URL and must end in `/`, e.g.
# https://raw.githubusercontent.com/NamelessTed/dalinar-releases/main/releases/
#
# Exit codes: 0 verified; 2 usage/network/HTTP-not-404 failure; 3 clean 404
# (nothing published / name absent); 4 signature verification failed;
# 5 sha256 byte-identity mismatch.
set -euo pipefail

base=""
pubkey_file=""
source_file=""
single_file=""
expect_sha=""
out_dir=""
minisign_cmd=${DALINAR_MINISIGN:-minisign}

die() { echo "fetch-from-release-repo: $*" >&2; exit 2; }

while [[ $# -gt 0 ]]; do
    case $1 in
        --pubkey) [[ $# -ge 2 ]] || die "--pubkey needs a file"; pubkey_file=$2; shift 2 ;;
        --source) [[ $# -ge 2 ]] || die "--source needs a file"; source_file=$2; shift 2 ;;
        --file)   [[ $# -ge 2 ]] || die "--file needs a name"; single_file=$2; shift 2 ;;
        --sha256) [[ $# -ge 2 ]] || die "--sha256 needs a hex digest"; expect_sha=$2; shift 2 ;;
        --outdir) [[ $# -ge 2 ]] || die "--outdir needs a directory"; out_dir=$2; shift 2 ;;
        -h|--help) sed -n '2,25p' "$0"; exit 0 ;;
        -*) die "unknown option $1" ;;
        *) [[ -z $base ]] || die "two base URLs given"; base=$1; shift ;;
    esac
done
[[ -n $base ]] || die "no base URL given"
[[ $base == */ ]] || die "base URL must end in '/' (Release Location URL): $base"
command -v curl >/dev/null || die "install curl"
command -v sha256sum >/dev/null || die "install coreutils (sha256sum)"

# fetch <url> <outfile> → prints the HTTP code; curl failure dies.
fetch() {
    local code
    code=$(curl -sS -o "$2" -w '%{http_code}' -- "$1") \
        || die "network failure fetching $1"
    printf '%s' "$code"
}

sha() { sha256sum "$1" | awk '{print $1}'; }

if [[ -n $single_file ]]; then
    url="$base$single_file"
    out=$(mktemp -t fetch-XXXXXX)
    code=$(fetch "$url" "$out")
    if [[ $code == 404 ]]; then
        echo "clean 404: '$single_file' is not in the Release Location"
        exit 3
    fi
    [[ $code == 200 ]] || die "HTTP $code fetching $url"
    got=$(sha "$out")
    bytes=$(wc -c < "$out")
    echo "fetched $url (HTTP 200, $bytes bytes) -> sha256 $got"
    if [[ -n $expect_sha ]]; then
        if [[ $got == "$expect_sha" ]]; then
            echo "byte-identity OK: sha256 matches expected $expect_sha"
        else
            echo "byte-identity MISMATCH: expected $expect_sha, got $got"
            exit 5
        fi
    fi
    exit 0
fi

# Full check: latest, package, .minisig, signature, byte-identity vs source.
[[ -n $pubkey_file ]] || die "full check needs --pubkey (the release public key)"
command -v "$minisign_cmd" >/dev/null || die "install minisign (pacman -S minisign)"
[[ -f $pubkey_file ]] || die "--pubkey file $pubkey_file not found"
pubkey=$(sed -n 2p "$pubkey_file")   # the RW… line, as in self-update.toml

dir=${out_dir:-}
if [[ -n $dir ]]; then mkdir -p "$dir"; else dir=$(mktemp -d -t fetch-rr-XXXXXX); fi
code=$(fetch "${base}latest" "$dir/latest")
if [[ $code == 404 ]]; then
    echo "nothing published: clean 404 on ${base}latest"
    exit 3
fi
[[ $code == 200 ]] || die "HTTP $code fetching ${base}latest"
name=$(tr -d '[:space:]' < "$dir/latest")
if [[ ! $name =~ ^dalinar-[A-Za-z0-9._+]+-[0-9]+(\.[0-9]+)?-(x86_64|any)\.pkg\.tar\.zst$ ]]; then
    die "latest names '$name' — not a dalinar package file name"
fi
echo "latest -> $name"

code=$(fetch "$base$name" "$dir/$name")
[[ $code == 200 ]] || die "HTTP $code fetching $base$name"
code=$(fetch "$base$name.minisig" "$dir/$name.minisig")
[[ $code == 200 ]] || die "HTTP $code fetching $base$name.minisig"
echo "fetched $base$name ($(wc -c < "$dir/$name") bytes)"
echo "fetched $base$name.minisig ($(wc -c < "$dir/$name.minisig") bytes)"

echo "verifying signature with public key:"
if ! "$minisign_cmd" -V -m "$dir/$name" -x "$dir/$name.minisig" -P "$pubkey"; then
    echo "SIGNATURE VERIFICATION FAILED for $name" >&2
    exit 4
fi
echo "signature OK for $name"

# ADR-0010 rule 2: the signed trusted comment must name this exact file
# (`file:<name>`, minisign's default), so a signature cannot be moved onto
# a renamed package. Same rule as crates/dalinar-release/src/signature.rs.
tc=$(sed -n 3p "$dir/$name.minisig")
case $tc in
    "trusted comment: "*) tc=${tc#trusted comment: } ;;
    *) echo "refusing: '$name.minisig' has no trusted comment line" >&2; exit 4 ;;
esac
bound=no
for f in $tc; do
    if [[ $f == "file:$name" ]]; then bound=yes; fi
done
if [[ $bound != yes ]]; then
    echo "refusing: the signature names '$tc', not '$name' — a renamed package cannot install" >&2
    exit 4
fi
echo "trusted comment binds the signature to exactly $name"

got=$(sha "$dir/$name")
echo "sha256 of fetched package: $got"
if [[ -n $source_file ]]; then
    src=$(sha "$source_file")
    echo "sha256 of source package $source_file: $src"
    if [[ $got == "$src" ]]; then
        echo "byte-identity OK: fetched bytes match the source build"
    else
        echo "byte-identity MISMATCH: fetched $got vs source $src"
        exit 5
    fi
fi
echo "package kept in $dir"
exit 0
