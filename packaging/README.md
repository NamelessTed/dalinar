# Packaging and releasing Dalinar — the full pipeline

The trail from a build on the desktop to an update on every Host:
**build → push to staging → Publish → Hosts check, owners approve.**
The first real Publish (`dalinar-0.1.0.r651.g6a6e6a8-1-x86_64.pkg.tar.zst`,
2026-11-28) ran this trail; this file is the canonical pipeline document.
The halves live in their own READMEs: `packaging/arch/README.md` (the
package, install, bootstrap), `packaging/nas/README.md` (the Publish
command), `packaging/release-repo/README.md` (the public Release Repo).

**Publish is a human act and stays one.** The merge-gate habit ends at
push-to-staging: building and pushing a package to the NAS staging folder
publishes nothing, and routine merges end there. Nothing in the pipeline —
no build, no git push, no CI — implies Publish. One deliberate command,
run by the author on the NAS, makes a release visible (ADR-0012; the word
*Publish* means exactly that act).

## 1. Build (desktop)

```sh
cd packaging/arch && makepkg -f --nodeps
```

Built from the committed `HEAD` (`git archive`), x86-64-v2 pinned. The
package name must match the file-name rule
`dalinar-<version>-<pkgrel>-(x86_64|any).pkg.tar.zst`; Publish refuses
anything else.

## 2+3. Push to staging and Publish (one command from the desktop)

```sh
packaging/nas/publish-from-desktop.sh dalinar-*-x86_64.pkg.tar.zst
# type the release key password at the interactive prompt
```

This is the normal way to run steps 2 and 3: `publish-from-desktop.sh`
validates the package name locally, `rsync`s it to NAS staging, then runs
`publish.sh` on the NAS over `ssh -t`, piping its output straight through
— the same refusals and the same interactive minisign password prompt
reach your terminal exactly as if you had sshed in by hand. Details and
seams: `packaging/nas/README.md`.

### What it does under the hood (fallback if the wrapper ever breaks)

Push to staging (NAS, the existing SSH route):

```sh
rsync -av dalinar-*-x86_64.pkg.tar.zst root@192.168.0.69:/mnt/user/Projects/dalinar-releases/
```

The staging folder `/mnt/user/Projects/dalinar-releases` holds staged
packages (root-owned, mode 644). A staged package is **invisible**: no
Host sees it, no notice, no download. Publishing is the decision made
later, in the next step.

Publish (NAS, one deliberate command):

```sh
ssh root@192.168.0.69
bash /mnt/user/Projects/dalinar/packaging/nas/publish.sh \
    /mnt/user/Projects/dalinar-releases/<package>.pkg.tar.zst
# type the release key password at the interactive prompt
```

`publish.sh` refuses a bad name, a name already published in the Release
Repo, and a staged file that is already signed; signs the package on the
NAS (the `.minisig` lands next to the staged file, mode 644); uploads
package → `.minisig` → `latest`, in that order, enforced by code —
`latest` flips last, so no Host ever sees an announcement whose package is
not on GitHub yet; prints the published version. A missing or wrong key
password aborts before anything is uploaded. Refusals and seams:
`packaging/nas/README.md`.

## 4. Hosts: check, notice, approval

Every Host carries the same root-owned `/etc/dalinar/self-update.toml`
(the package ships the canonical config pre-filled; `install.sh` copies it
when absent, never touches an existing one). The Host checks the Release
Location at startup and every 6 hours, and on **Check now** in Settings;
an update notice appears in the top bar; nothing downloads until the
Host's owner approves with their own admin password (ADR-0010's pkexec →
root helper flow). A brand-new Host self-installs from GitHub with no
stick: clone the Release Repo and run `install.sh` (bootstrap mode, ticket
04). Every published package stays in the Release Repo forever; rollback
is manual by design.

**The 5-minute CDN note:** `raw.githubusercontent.com` caches each file
for up to ~5 minutes. Right after a Publish, a **Check now** may show
nothing for a few minutes — a freshly flipped `latest` can appear up to 5
minutes late. This is expected; document it, don't fight it. The next
6-hour cycle picks it up on its own.

After Publish, prove it from any machine:

```sh
packaging/arch/fetch-from-release-repo.sh \
    https://raw.githubusercontent.com/NamelessTed/dalinar-releases/main/releases/ \
    --pubkey ~/dalinar-minisign.pub --source <the staged package>
# expect: signature OK, trusted comment binds the exact name,
# byte-identity OK, exit 0
```

## Key custody

- The secret key lives **only** on the NAS, in the root-only folder
  `/mnt/user/Projects/dalinar-keys`: directory `700`, `minisign` binary
  `700`, `minisign.key` `600`, `minisign.pub` `644`, `gh_token` `600`,
  all root-owned. The secret key never leaves the NAS — no machine that
  gets reformatted holds it (ADR-0012).
- The key password is **never in any file, log, transcript, or commit**.
  The user types it interactively at the prompt on the NAS terminal when
  Publish signs. It is recorded only in the user's password manager.
- The GitHub token (fine-grained PAT, Contents read+write, scoped to
  `dalinar-releases` alone) is stored `600` root on the NAS, read as
  `$(cat /mnt/user/Projects/dalinar-keys/gh_token)` inside the Publish
  command, never printed.
- The public key `RWSgxIlGEaIvJVn5Yf4I46lPC4DNhvv5qgcVmJkCVl5EdyJ/VhW7/9qO`
  (key ID `252FA2114689C4A0`) ships in every package
  (`self-update.toml.example`), in the bootstrap `install.sh`, and in
  every Host's `/etc/dalinar/self-update.toml`. It is the permanent trust
  root: the Release Repo is untrusted delivery, and a stranger, a tampered
  repo, or a malicious mirror can fetch and verify but install nothing.
- **Rotation is by new package.** Rotating the release key means shipping
  a package that carries the new key (the shipped `self-update.toml` and
  `install.sh` key come from the package); Hosts pick the new key up when
  they self-update. No ceremony tooling exists by design.

## Seams (tests)

- `crates/dalinar/tests/publish_from_desktop_script.rs` — the desktop
  wrapper (`packaging/nas/publish-from-desktop.sh`) against stubbed
  `rsync`/`ssh` on `PATH` (`DALINAR_NAS_HOST`, `DALINAR_NAS_STAGING_DIR`,
  `DALINAR_NAS_PUBLISH_SCRIPT`, `DALINAR_RSYNC`, `DALINAR_SSH`): name
  validation, call order, exit-code/output pass-through. The real
  end-to-end run (actual rsync, actual interactive ssh, the actual
  password prompt) is not automatable and is a human-verified step.
- `crates/dalinar/tests/dalinar_publish_gui_script.rs` — the double-click
  launcher (`packaging/nas/dalinar-publish-gui.sh`, ticket
  release-publish-automation/02) against stubbed `zenity`/`ssh` on `PATH`:
  picker behavior with 0/1/many staged-but-unpublished packages, excluding
  already-signed packages, that the password reaches the remote call only
  over piped stdin (never argv/env/a file), and that `publish.sh`'s own
  refusal surfaces in the error popup verbatim. The real GUI popup, real
  password entry, and real end-to-end publish are human-verified
  (`ready-for-human` in the ticket).
- `packaging/arch/fetch-from-release-repo.sh` — the verification tool for
  any Release Location (`--pubkey`, `--source`, `--file`, `--sha256`,
  `--outdir`; `DALINAR_MINISIGN` seam). Exit codes: 0 verified, 2 usage/
  network, 3 clean 404, 4 signature failure, 5 byte-identity mismatch.
- `crates/dalinar/tests/publish_command.rs` — `publish.sh` against stubbed
  GitHub APIs (`DALINAR_API_BASE`, `DALINAR_REPO`, `DALINAR_GH_TOKEN`,
  `DALINAR_MINISIGN`, `DALINAR_KEY_FILE`): upload order, refusals, real
  `minisign -S` → `minisign -V` round-trip. Unset seams = the real NAS path.
- `crates/dalinar/tests/install_script.rs` — `install.sh` stick mode and
  bootstrap mode against stub Release Locations
  (`DALINAR_RELEASE_LOCATION`, `DALINAR_RELEASE_KEY`).
