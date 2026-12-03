# Dalinar v1: install and live-test guide

Build: `dalinar-0.1.0.r356.g568828a-1` (integration branch `dalinar-v1`, commit `568828a`). The ready-built package is in
`~/Documents/Project Dalinar/packaging/arch/dalinar-0.1.0.r356.g568828a-1-x86_64.pkg.tar.zst` (about 10 MB).

Every command below is run as **you**, in a normal terminal. Only lines starting with `sudo` need your password.

---

## Part 1: Install this build on this PC

You already have an older build installed, so this is an upgrade.

```sh
cd ~/Documents/Project\ Dalinar/packaging/arch
sudo pacman -U dalinar-0.1.0.r356.g568828a-1-x86_64.pkg.tar.zst
```

- pacman pulls in what's new (`webkit2gtk-4.1`, `gtk3` and `libayatana-appindicator` for the desktop window) and restarts `dalinar.service` itself.
- **Reboot once afterwards.** That applies the new locked-memory setting that Strata and Radiance need, and the `render` group the wizard added yesterday. Logging out isn't enough: lingering keeps your background user session (and the Dalinar service) running across logouts, so it only picks these up at boot.
- Check it: `pacman -Q dalinar` shows `0.1.0.r356.g568828a-1`, and http://127.0.0.1:8400/ opens.

**To rebuild from source later** (after new commits), use this. It runs the full test suite, which takes a few minutes:

```sh
cd ~/Documents/Project\ Dalinar && git checkout dalinar-v1
cd packaging/arch && rm -f dalinar-*.pkg.tar.zst && makepkg -f --nodeps
sudo pacman -U "$(ls -t dalinar-*-x86_64.pkg.tar.zst | head -1)"
```

**First install on a fresh machine** (not needed here) also needs these, once:

```sh
loginctl enable-linger
systemctl --user enable --now dalinar.service
```

Then open http://127.0.0.1:8400/. The first-run wizard does the rest.

---

## Part 2: The checklist

Each item says what to do, what "pass" looks like, and which ticket it closes. When something passes (or fails), tell the agent the ticket number and what you saw. The agent ticks the box and closes the ticket, or fixes what broke.

> **Before any item that runs a real model (B1–B4): free the 9060 XT.** Stop your local model (or anything else using the GPU) first. Check with
> `cat /sys/class/drm/card*/device/mem_info_vram_used`: the large card should be well under 1 GB used.

Where a step uses `cargo test`, run it from the repo after `source ~/.cargo/env`:
`cd ~/Documents/Project\ Dalinar && source ~/.cargo/env`.
These tests start their **own** temporary Dalinar on a random port. They don't touch your installed one on :8400.

### A. Quick checks (no downloads, about 10 minutes)

**A1. Render group (ticket 22).** After the reboot from Part 1:
Settings → First-run wizard → **Run the wizard again** → Host checks.
- Pass: **Render group** shows a pass (no warning).
- Also: `id -Gn` lists `render`.

**A2. Desktop window and tray (ticket 20).** Open **Dalinar** from your applications menu (or run `dalinar-shell`).
- A window opens showing the Dalinar web UI.
- Clicking **X** hides it to the tray (it doesn't quit).
- The tray icon is the gold medallion.
- The tray menu shows **Open**, your running Instances with their state, **Kill All** and **Quit**.
- **Kill All** stops every running Instance.
- **Quit** closes the window and tray, and http://127.0.0.1:8400/ still works afterwards (the service keeps running).
- After your next login, the tray icon appears by itself.

**A3. Wizard optional steps (ticket 22, already ticked; this is just for you).** In the wizard:
- **Hugging Face token:** paste a token, then download a gated model (any Llama or Gemma repo whose licence you've accepted) from Models → Discover. It should download instead of saying "Gated".
- **Network access:** turn it on and set a password. From your phone or another computer on your network, open `https://<this PC's IP>:8400/`. Expect a certificate warning (Dalinar made its own certificate), then a login page. Create an API key under **Gateway & Access** and try it from a chat app on another machine. Turn network access off again: the other device should no longer connect.

### B. Real models on the 9060 XT (downloads; free the GPU first)

**B1. Strata (ticket 25), your daily-driver setup.** In the app:
1. **Engines** → **Strata** → **Install** (about 1 GB).
2. On the Strata page, download a Paired Model that fits 16 GB (e.g. your Qwen3.8-Flash-Next / Swift-1.5 build).
3. **Launch Profiles** → new → Strata + that Model + the RX 9060 XT → **Start**.
- Pass: the Instance reaches **ready**, the test prompt answers, and a chat app pointed at `http://127.0.0.1:8400/v1` gets replies using the Profile's name as the model.
- While it runs, the memory estimate should show **no** RAM warning (Strata's offload to system RAM is intentional).

**B2. Monitoring dashboard (ticket 18).** While the B1 Instance is running, open the **Dashboard** and send a few prompts.
- Pass: the Instance row shows **tokens/sec** and **active requests** moving, and **actual memory** next to the **estimate**. Note whether the two memory numbers are close.

**B3. Unsloth + Inkling 2 Mini (tickets 27 and 29).** This downloads about 18 GB. Close your Strata Instance first.

```sh
DALINAR_SMOKE_DEVICE=0000:03:00.0 cargo test -p dalinar --test unsloth_smoke -- --ignored --nocapture
```

- Pass: it ends with `test result: ok`. It installs Unsloth's ROCm archive, downloads Inkling 2 Mini and streams a chat reply through the Gateway.

**B4. vLLM (ticket 24).** This downloads about 9 GB plus a 1 GB model.

```sh
DALINAR_SMOKE_DEVICE=0000:03:00.0 cargo test -p dalinar --test vllm_smoke -- --ignored --nocapture
```

- Pass: `test result: ok`.

If a B test fails, copy its last 40 lines to the agent.

### C. Boot service: reboot and uninstall (ticket 21, about 15 minutes)

**C1. Starts at boot with nobody logged in.**
1. In Dalinar, mark one small Launch Profile **Autostart** (from B1, or any small llama.cpp Model).
2. Turn off auto-login, once: KDE System Settings → **Colors & Themes → Login Screen (SDDM) → Behavior** → untick **Automatically log in**.
3. `sudo systemctl reboot`.
4. **Wait at the login screen for 3 minutes** without logging in.
5. Log in, then run: `/usr/share/dalinar/smoke.sh boot`
- Pass: it reports the service started **before** your login, and the autostart Instance was ready before your login and answers through the Gateway.
- Turn auto-login back on afterwards if you want it.

**C2. Uninstall stops everything cleanly.** Do this last, because it removes Dalinar. Your Models and settings stay on disk.

```sh
sudo pacman -R dalinar
~/Documents/Project\ Dalinar/packaging/arch/smoke.sh removed
```

- Pass: it reports nothing listening on :8400 and no Dalinar containers left (`podman ps` is empty).
- Then reinstall with Part 1's `pacman -U` line, and re-enable the service: `systemctl --user enable --now dalinar.service`.

### D. Self-update (ticket 23, about 20 minutes)

This creates a signing key and a local "release folder", publishes a slightly newer build there, and lets Dalinar update itself.

```sh
sudo pacman -S --needed minisign
minisign -G                                   # once; makes ~/.minisign/minisign.key + .pub (choose a password)
sudo install -d -m755 /etc/dalinar
sudo install -m644 /usr/share/doc/dalinar/self-update.toml.example /etc/dalinar/self-update.toml
sudoedit /etc/dalinar/self-update.toml        # location = "/srv/dalinar-releases"
                                              # public_key = the 2nd line of ~/.minisign/minisign.pub
sudo install -d -o "$USER" -m755 /srv/dalinar-releases
systemctl --user restart dalinar.service

cd ~/Documents/Project\ Dalinar/packaging/arch
sed -i 's/^pkgrel=1$/pkgrel=2/' PKGBUILD && makepkg -f --nodeps && git checkout PKGBUILD
./publish.sh /srv/dalinar-releases "$(ls -t dalinar-*-2-x86_64.pkg.tar.zst | head -1)"
```

Then start any Instance, and in Dalinar go to **Settings → Dalinar updates → Check now**.
- Pass: the top bar shows an update notice; pressing **Update to …-2** asks for your password once, shows progress, and the service restarts.
- Afterwards `pacman -Q dalinar` ends in `-2`, and the Instance that was running is running again.

### E. Needs the 2x R9700 rig (do once it's built; see Part 3)

| Ticket | Check |
|---|---|
| 28 Radiance | Engines → Radiance → Install. Download one preconverted `.rad` Paired Model and start it on both R9700s. Then try one **Convert** model. When it finishes, it asks whether to keep the source checkpoint. |
| 10 Multi-GPU (ROCm) | A llama.cpp **ROCm** Profile with both R9700s selected, Split Mode **row** or **layer**. It reaches ready, both cards show memory in use on the Dashboard, and the first card picked is the Primary Device. |
| 24 vLLM tensor parallel | A vLLM Profile on both R9700s with **tensor parallel** reaches ready and answers. |
| Radiance on the 9060 XT | On *this* PC, Radiance should show **Incompatible** ("no kernels for gfx1200"). That's expected (your decision). |

---

## Part 3: Installing on another computer

**Yes, a USB stick works for Dalinar itself.** The package is one roughly 10 MB file. But the other computer needs:

- **An Arch-based Linux** (Arch, CachyOS, EndeavourOS). The package is an Arch package (ADR-0006). On Ubuntu, Fedora or anything else it won't install; tell the agent and it can look at other packaging.
- **x86_64 and AMD Radeon GPUs:** RDNA4 (R9700 / RX 9070 / 9060) for full support, Vulkan for other AMD cards.
- **Internet**, at least during setup. pacman downloads the dependencies (Podman and so on), and Dalinar downloads Engines and Models.

Steps:

1. **On this PC:** copy **two files** from `~/Documents/Project Dalinar/packaging/arch/` to the USB stick:
   - `install.sh` (the one-command installer)
   - the newest `dalinar-*-x86_64.pkg.tar.zst` (e.g. `dalinar-0.1.0.r356.g568828a-1-x86_64.pkg.tar.zst`; with several there, copy only the newest; you don't need `dalinar-debug-*`)
2. **On the other computer:** first bring it fully up to date. The package was built against this PC's current system libraries, so an older system may refuse it.
   ```sh
   sudo pacman -Syu
   ```
   Reboot if the kernel was updated.
3. **Install** with one command, as your normal user (not root, no `sudo` in front; it asks for your password once, for pacman), from the USB stick's folder:
   ```sh
   cd /run/media/$USER/<stick>
   bash install.sh
   ```
   It installs the newest package next to it, turns on lingering (so Dalinar starts at boot), enables and starts `dalinar.service`, and prints the address to open. Running it again is safe.
4. **Open http://127.0.0.1:8400/** on that computer. The first-run wizard:
   - asks where to keep the Model Library (pick a big drive);
   - checks Podman, the GPU devices and the `video`/`render` groups, and fixes them with one password prompt;
   - lists the GPUs (both R9700s should appear);
   - optionally turns on network access, so you can use it from your PC or phone.
5. **Reboot once**, so the group and locked-memory changes reach the service.
6. **Models:** download them in the app, or, to save bandwidth, **copy model files onto the USB stick too** and use **Models → Import** on the other computer. Import copies them into its Library and leaves the stick untouched unless you tick "delete originals".
7. **Engines** download from the Engines page (llama.cpp Vulkan is about 0.3 GB; ROCm, vLLM and Radiance are several GB each).

**Updates later:** build a new package on this PC and carry it over the same way, then run `bash install.sh` again: on an upgrade it only runs `pacman -U` (the package restarts the service itself). Once Dalinar is installed, the script is also at `/usr/share/dalinar/install.sh` (run it from the stick's folder, or name the folder: `/usr/share/dalinar/install.sh /run/media/$USER/<stick>`). Or set up the self-update from D with a shared folder, and the other computer will offer updates by itself.
