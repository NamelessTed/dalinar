# dalinar-releases — Dalinar's Release Repo

This is the public **Release Repo** for Project Dalinar: the delivery truck
for every Dalinar update, published by Dalinar's author alone — **Publish**
is one deliberate act, signing on his NAS with the release key, never a push
from a build. The repo is **untrusted delivery**: finding it installs
nothing. Trust comes only from the minisign signature on each package,
verified on every Host against the release public key (minisign key ID
`252FA2114689C4A0`) shipped in every Dalinar package and in every Host's
`/etc/dalinar/self-update.toml` — that key is the trust root, so a stranger,
a tampered repo, or a malicious mirror can fetch and verify but can install
nothing. The **Release Location** URL is
`https://raw.githubusercontent.com/NamelessTed/dalinar-releases/main/releases/`
(the URL ends in `/`; a missing name returns a clean 404). Folder layout:
`releases/<package>.pkg.tar.zst` — every published package, kept forever
(rollback is manual by design); `releases/<package>.pkg.tar.zst.minisig` —
its minisign signature; and `releases/latest` — the file name of the current
package, flipped last at Publish so no Host ever sees an announcement whose
package is not yet on GitHub. The bootstrap installer (`install.sh`) lives in
this repo's root: a new machine clones this repo and runs `install.sh` to
self-install from here, and self-updates from then on.
