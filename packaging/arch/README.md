# Dalinar's Arch package

Private package, built from this repository with `makepkg`, installed with
`pacman -U`. Nothing is published to the AUR. Decisions: ADR-0006 (Arch
package, not an AppImage) and ADR-0008 (a systemd user unit plus lingering).

The full release pipeline (build → push to staging → Publish → Hosts) is
`packaging/README.md`, one folder up — this file covers the package side.

## Contents

| Path | What |
| --- | --- |
| `/usr/bin/dalinar` | the service (web UI and Engine Catalog are embedded) |
| `/usr/lib/systemd/user/dalinar.service` | the boot service, a systemd *user* unit |
| `/usr/share/dalinar/smoke.sh` | smoke test: `binary`, `boot`, `removed` |
| `/usr/share/dalinar/install.sh` | one-command install or upgrade from a package file (also next to the built package) |
| `/usr/lib/dalinar/dalinar-host-setup` | the first-run wizard's one privileged step, run with `pkexec` (ADR-0009) |
| `/usr/share/polkit-1/actions/org.dalinar.host-setup.policy` | the polkit action (and prompt message) for it |
| `/usr/share/doc/dalinar/README.md` | this file |
| `/usr/lib/dalinar/dalinar-update-helper` | self-update's root helper, run only through `pkexec` |
| `/usr/share/polkit-1/actions/org.dalinar.self-update.policy` | its polkit action (admin password) |
| `/usr/share/dalinar/publish.sh` | sign and publish a package to a release location |
| `/usr/share/doc/dalinar/self-update.toml.example`, `49-dalinar-self-update.rules.example` | self-update config and an optional polkit rule |
| `/usr/bin/dalinar-shell` | the desktop shell: the native window and tray icon (20); `--tray` starts it without the window |
| `/usr/share/applications/dalinar.desktop`, `/usr/share/icons/hicolor/*/apps/dalinar.png` | its menu entry and icon |
| `/etc/xdg/autostart/dalinar-shell.desktop` | starts the shell in the tray at login (the service doesn't need it) |
| `/usr/lib/systemd/system/user@.service.d/50-dalinar-memlock.conf` | `LimitMEMLOCK=infinity` for user managers, so Engines that pin host memory get it (SPEC-C-10); from the next login or reboot |

Depends on `podman` (rootless), `polkit` (`pkexec`, for the first-run
wizard's fixes), and `webkit2gtk-4.1`, `gtk3` and `libayatana-appindicator`
(the shell's window and tray). State lives in `~/.local/share/dalinar`;
Engine images live in the user's Podman storage. Neither is removed with the
package.

## Build

```sh
cd packaging/arch
makepkg -f                 # or: makepkg -f --nodeps  (Rust from rustup, not pacman)
./smoke.sh binary          # runs pkg/dalinar/usr/bin/dalinar on a spare port
```

The package is built from the committed `HEAD` (`git archive`), not the
working tree; `DALINAR_REF=<commit or branch> makepkg -f` packages another
one. `check()` runs the whole test suite; `--nocheck` skips it.
`CARGO_BUILD_JOBS` defaults to 4.

## Install and enable (once)

One command, as the user who will own the Models and Instances (not root):

```sh
./install.sh               # the newest dalinar-*.pkg.tar.zst next to the script
./install.sh /path/to/dir  # or the newest one in that folder, or a named .pkg.tar.zst
```

It refuses to run as root, runs `sudo pacman -U` on the newest package
(version order; `dalinar-debug-*` and signatures are skipped), copies the
canonical self-update config to `/etc/dalinar/self-update.toml` when that
file is absent (and never touches an existing one), then, only if
not done yet, `loginctl enable-linger` and `systemctl --user enable --now
dalinar.service`, and prints the UI address. It is safe to re-run: on an
upgrade of an enabled service it only runs `pacman -U` (the package restarts
the service itself). The installed copy, `/usr/share/dalinar/install.sh`,
has no package next to it, so it looks in the current folder or the one you
name.

**To another PC (USB stick):** copy `install.sh` and the newest
`dalinar-*-x86_64.pkg.tar.zst` from this folder onto the stick, then on the
other PC run `sudo pacman -Syu` first (the package is built against current
Arch libraries) and `./install.sh` from the stick's folder (or `bash
install.sh` if the stick's filesystem drops the executable bit).

By hand, the same steps are:

```sh
sudo pacman -U "$(ls -t dalinar-*-x86_64.pkg.tar.zst | head -1)"   # newest build only; old builds stay in this dir
# as the user who will own the Models and Instances, not root:
loginctl enable-linger
systemctl --user enable --now dalinar.service
```

Lingering starts that user's systemd manager at boot, so `dalinar.service`
starts with the machine, before anyone logs in, monitor or not. It runs as
that user with rootless Podman. Logs: `journalctl --user -u dalinar`.

## First-run wizard fixes

On first launch the web UI runs the first-run wizard. Its Host Checks can
add you to `video`/`render`, turn on lingering and install Podman; all of
them run in **one** `pkexec /usr/lib/dalinar/dalinar-host-setup ...`, so you
see one system authentication prompt (polkit's own dialog; Dalinar never
asks for or sees a password). The prompt needs a polkit authentication agent
in your desktop session. On a headless Host, run the command each fix shows
instead (e.g. `sudo usermod -aG render $USER`). A new group reaches Dalinar's
containers after a reboot (ADR-0008).

The same helper opens Dalinar's port in the Host's firewall for Network
Access (ticket 39): `open-port ufw|firewalld|nftables PORT` lets TCP to
that port in from private LAN ranges only (10/8, 172.16/12, 192.168/16,
fe80::/10, fc00::/7); `close-port` takes it out again. For plain nftables it
edits `/etc/nftables.conf` (a `# dalinar begin` … `# dalinar end` block in
`chain input`), checks the result with `nft -c -f` first, keeps the previous
file as `/etc/nftables.conf.dalinar-backup` and reloads the ruleset.

## Check after a reboot

Reboot and do **not** log in at the Host. After a few minutes, either ssh in
from another machine or log in, then:

```sh
/usr/share/dalinar/smoke.sh boot
```

It checks the unit is enabled and active, that it started before the first
login of the user, and that every autostart Launch Profile has an Instance
that was `ready` before that login and answers a chat completion through the
Gateway. With no autostart Profile it fails: mark one in the UI first.

## Upgrade and remove

`pacman -U` of a newer package restarts the service where it was running
(every Instance stops cleanly, the new binary starts the autostart Profiles
again). `pacman -R dalinar` stops and disables the service in every running
user manager first; stopping stops every Instance and removes its container.
`/usr/share/dalinar/smoke.sh` goes with the package, so check the removal
with the copy in the repo: `packaging/arch/smoke.sh removed`.

## Self-update (ticket 23, ADR-0010)

Dalinar can update itself from a release location: a directory on
the Host or an `https://` URL holding `dalinar-*.pkg.tar.zst`, each with a
minisign `.minisig`, and a `latest` file. It only ever offers and installs
a package that is newer and signed with **your** key, for that exact file.

Every Host's fleet Release Location is the public GitHub Release Repo
(ADR-0012), owner `NamelessTed`, URL:
`https://raw.githubusercontent.com/NamelessTed/dalinar-releases/main/releases/`
(the URL ends in `/`; a missing name is a clean 404). Publish is one
deliberate act by the author on the NAS; the release minisign key (key ID
`252FA2114689C4A0`) is the permanent trust root, baked into the shipped
`self-update.toml.example` — key rotation means shipping a new package.
`packaging/arch/fetch-from-release-repo.sh` (ticket 01) is the verification
tool for any Release Location base URL: it fetches `latest`, the package,
and its `.minisig`, verifies the signature with the public key, and checks
sha256 byte-identity against a source package; a clean 404 on `latest`
means nothing is published (exit 3).

Once, to set up signing (as the user who builds releases):

```sh
sudo pacman -S minisign
minisign -G                                   # ~/.minisign/minisign.key + minisign.pub
```

Once per Host: nothing to do. `install.sh` copies the shipped canonical
`/usr/share/doc/dalinar/self-update.toml.example` (the Release Location URL
and release public key above, already filled in) to
`/etc/dalinar/self-update.toml` — root-owned, mode 644, in a root-owned
`/etc/dalinar`, as ADR-0010 requires — when that file is absent, and a
re-install never touches an existing `/etc/dalinar/self-update.toml`. So a
fresh install has self-update working with no hand-editing. To change the
config later (root decides which key is trusted): `sudoedit
/etc/dalinar/self-update.toml`, then `systemctl --user restart
dalinar.service`.

Each release — the live pipeline (full version in `packaging/README.md`):

```sh
cd packaging/arch && makepkg -f --nodeps
rsync -av dalinar-*-x86_64.pkg.tar.zst root@192.168.0.69:/mnt/user/Projects/dalinar-releases/
ssh root@192.168.0.69
bash /mnt/user/Projects/dalinar/packaging/nas/publish.sh \
    /mnt/user/Projects/dalinar-releases/<package>.pkg.tar.zst   # key password typed at the prompt
```

Pushing to staging publishes nothing; Publish is the gate, and it stays a
human act. `publish.sh` in this folder is the local-directory mode (a
folder Release Location, ticket 23); the GitHub pipeline signs and uploads
on the NAS with `packaging/nas/publish.sh`.

Dalinar checks at startup and every 6 hours (Settings → Dalinar updates →
Check now). An update notice appears in the top bar; nothing is downloaded
until you press **Update**. Then it downloads, verifies the signature, and
runs `pkexec /usr/lib/dalinar/dalinar-update-helper <package>` in its own
transient systemd user unit (so the upgrade's service restart can't kill
pacman). The desktop's polkit agent asks for the administrator password.
The helper checks the signature again as root, on a root-only copy, and
runs `pacman -U --noconfirm` on it. The service restarts into the new
version, which starts the Launch Profiles that were running before (and the
autostart ones). Approving from another machine (no polkit agent there)
needs the optional rule in `49-dalinar-self-update.rules.example`.
