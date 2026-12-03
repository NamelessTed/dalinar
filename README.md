# Dalinar 🐴

A unified GUI for downloading AI models and installing inference engines (llama.cpp, vLLM, and more specialized projects), configuring how they run (context window, GPU placement, split across GPUs or pinned to one), and starting/stopping them as running Instances — all from one local web UI.

> **⚠️ Very early alpha.** This is a first-time, fully vibe-coded personal project. Core flows work, but plenty is still broken, half-finished, or AMD/Linux-specific because that's the hardware it was built against. Expect sharp edges. No support, no guarantees, no roadmap promises — use entirely at your own risk.

## What it does

- Browse and download AI models from sources like Hugging Face into one shared local Model Library.
- Install inference engines as containers, with per-GPU-architecture builds.
- Save Launch Profiles — an Engine + Model + Devices + settings combo — and start/stop them as running Instances.
- Split a model across multiple GPUs, or pin it to one specific GPU.
- Expose running Instances through a single local Gateway address for front-ends to talk to.

## Screenshots

(Fake demo data from the project's own dev/test harness, not a real setup.)

**Dashboard** — live device/VRAM usage and running Instances at a glance:

![Dashboard](docs/screenshots/dashboard.png)

**Launch Profiles** — configure an Engine + Model + Devices combo and start it:

![Launch Profiles](docs/screenshots/launch-profiles.png)

**Instances** — a running Instance with its live log and a test-prompt box:

![Instances](docs/screenshots/instances.png)

## License

MIT — see [LICENSE](LICENSE).
