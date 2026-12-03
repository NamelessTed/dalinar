# Dalinar

A local-only application for acquiring AI models and inference engines on the machine it's installed on, and running them on whichever GPUs that machine has.

## Language

**Host**:
The machine Dalinar is installed on and controls. Dalinar only ever acts on its own Host.
_Avoid_: Server, node, machine

**Device**:
A GPU detected on the Host that an Instance can be placed on. A Host has any number of Devices.
_Avoid_: Card, GPU slot

**Engine**:
A piece of inference software Dalinar can install and launch, from general-purpose (llama.cpp, vLLM) to highly specialized projects.
_Avoid_: Backend, runtime, server

**Engine Build**:
One compiled variant of an Engine for a particular GPU stack, e.g. llama.cpp for Vulkan versus llama.cpp for ROCm. A fork with different behavior or Models is a separate Engine, not a Build.
_Avoid_: Flavor, variant, backend

**Engine Manifest**:
The declarative description of an Engine that Dalinar needs in order to install, configure, update and launch it, without code specific to that Engine.
_Avoid_: Plugin, adapter, recipe

**Engine Catalog**:
The curated set of Engine Manifests that ships with Dalinar. An Engine is "supported" exactly when it's in the Engine Catalog.
_Avoid_: Registry, store, marketplace

**Model Family**:
The group of all Models that are variants of the same underlying model, e.g. every format and quantization of Qwen3.6-27B.
_Avoid_: Base model, model name

**Model**:
One specific downloadable artifact in a single format and quantization, e.g. `Qwen3.6-27B-Q4_K_M.gguf`. Compatibility with an Engine is judged per Model, not per Model Family.
_Avoid_: Checkpoint, weights, quant

**Source Checkpoint**:
The original Hugging Face repo (safetensors weights plus their config and tokenizer) that a Converter turns into a Model in an Engine's own format. After converting, the user keeps it (the default) or deletes it. Say "Model" for anything in the Model Library; "Source Checkpoint" only for what a conversion starts from.
_Avoid_: Checkpoint (alone), original weights

**Paired Model**:
A Model that an Engine Manifest names as made for that Engine, optionally limited to particular Engine Builds.
_Avoid_: Bundled model, native model, official model

**Support Level**:
How well a particular Engine is known to run a particular Model on AMD, either supported or beta. It's shown wherever that Engine and Model are paired for selection.
_Avoid_: Stability, compatibility tier, status

**Model Library**:
The single place on the Host where every downloaded Model lives, shared by all Engines with no per-Engine copies.
_Avoid_: Model cache, model folder, models dir

**Model Source**:
A place Dalinar can find and download Models from, such as Hugging Face.
_Avoid_: Registry, hub, repo

**Vision Projector**:
A small companion file to a vision-capable Model that turns images into input the Model can read, so the Model can answer questions about pictures. A Launch Profile uses one only when both the Model and the Engine support it.
_Avoid_: mmproj (except as llama.cpp's name for it), vision model, image model

**Drafter**:
A Model whose only role is proposing tokens for a target Model Family during speculative decoding, such as a small draft model, an EAGLE-3 head, or a DFlash or DSpark drafter.
_Avoid_: Draft model (unless meaning that specific kind), speculator, assistant model

**Speculative Method**:
A speculative-decoding technique an Engine supports, such as MTP, a Draft Model, EAGLE-3, DFlash, DSpark or n-gram. Some need a Drafter; MTP and n-gram do not.
_Avoid_: Drafting mode, spec type

**Instance**:
One running Engine serving one Model on a specific set of Devices with specific settings. Several Instances can run at once, and several can share a Device.
_Avoid_: Server, session, deployment

**Primary Device**:
The first Device in a Launch Profile's ordered list of Devices, which holds whatever the Engine keeps on a single GPU.
_Avoid_: Main GPU, master device

**Split Mode**:
The way an Engine divides one Model across several Devices, such as layer split or tensor parallel. Which Split Modes are available depends on the Engine and the set of Devices.
_Avoid_: Parallelism, sharding, multi-GPU mode

**Launch Profile**:
A saved combination of Engine, Engine Build, Model, Devices and settings. An Instance is a running Launch Profile, and a Launch Profile can be marked to start when the Host starts up.
_Avoid_: Preset, favorite, config

**Designed Offload**:
An Engine's intentional use of system RAM alongside VRAM, declared in its Engine Manifest and optionally limited to particular Model Families. When an Engine has Designed Offload, memory spilling into RAM is normal rather than a warning.
_Avoid_: Spill, overflow, CPU fallback

**Footprint Estimate**:
Dalinar's prediction of how much VRAM per Device and how much system RAM a Launch Profile will use once running, checked against the memory that is actually free on the Host.
_Avoid_: Memory check, fit test, requirements

**Gateway**:
The single address that Dalinar exposes to front-ends. It lists the running Instances as selectable models and routes each request to the right one.
_Avoid_: Proxy, router, endpoint

**Host Check**:
One thing the first-run wizard verifies about the Host's preparation (Podman, the GPU device nodes, `video`/`render` group membership, Devices, starting at boot), reported as pass, warn or fail, with the fix that would clear it.
_Avoid_: Preflight, health check (that is an Instance's)

**First-Run Wizard**:
The guided setup shown on first launch, and again from Settings: choose the Model Library folder (required), run the Host Checks and apply their fixes with one system authentication prompt, then optionally enable Network Access and add a Hugging Face token.
_Avoid_: Onboarding, installer

**Network Access**:
The one switch that lets other computers reach the Host's Dalinar web UI and Gateway, over HTTPS with a certificate Dalinar generates. Off by default; it can't be switched on until the Dalinar Password is set. Requests from the Host itself never need a password or key.
_Avoid_: Remote mode, LAN mode, public mode

**Dalinar Password**:
The password a browser on another computer logs in to the web UI with. Stored only as a slow hash on the Host.
_Avoid_: Admin password, login, PIN

**API Key**:
A named secret one front-end on the network sends to the Gateway. Each opens every running Instance and can be revoked on its own; Dalinar shows it once, when it's created.
_Avoid_: Token (except the Hugging Face token), credential, secret

**Release Location**:
The base URL every Host's Self-Update reads: `latest`, the packages, and their signatures, all in one folder. It is untrusted delivery — a Host only ever installs what the release key signs.
_Avoid_: Update server, feed, download site

**Release Repo**:
The public GitHub repo that holds the Release Location folder and the bootstrap installer. Whoever finds it can fetch and verify, not publish.
_Avoid_: Releases page, download repo

**Publish**:
The one deliberate act that makes a release visible: sign a package with the release key, upload package and signature to the Release Repo, then flip `latest` last. Builds that have not been Published are invisible to every Host.
_Avoid_: Push (alone — git pushes are not Publish), deploy, ship

**Setup Step**:
A one-off run of an Engine's own image, after a Paired Model downloads and before its first Instance, that prepares files the Engine needs (e.g. Paiton's weight view). It runs once per Model and is not a conversion: the output is not a new Model in the Library.
_Avoid_: Conversion (that is the Converter's job, which produces a Model), post-install, hook

**Pinned Launch Profile**:
A Launch Profile marked to sort ahead of every unpinned one in the Launch Profiles list. Pinned and unpinned Profiles each sort alphabetically within their own group.
_Avoid_: Favorite (reserved against "Launch Profile" itself, not this flag), starred

**Locked Launch Profile**:
A Launch Profile whose settings and Delete are refused until it's unlocked; the only way to change its configuration while locked is to Duplicate it first. Starting, stopping and toggling autostart are unaffected.
_Avoid_: Read-only (ambiguous with other kinds of read-only), protected

**Dismissed Instance**:
The act of permanently removing a stopped, crashed or failed Instance from the Supervisor's list (and its log) once the user no longer needs to see it. A dismissed Instance cannot be brought back; starting its Launch Profile again makes a new Instance.
_Avoid_: Cleared, archived (nothing is kept)

**Model Search Entry**:
A Model Family catalog entry that points Discover at a live search instead of a pinned file, for an Engine that runs a broad range of a Family's quants rather than a short pinned list. Nothing downloads until the user picks a specific result; from then on it's an ordinary Library Model.
_Avoid_: Dynamic Paired Model (it isn't a Paired Model at all — no pin, no fixed file)

**Expert Tiering**:
A Designed Offload variant where the Engine's own launcher decides, at start, how many of a MoE Model's experts stay on a Device versus spill to a pinned host pool, based on free VRAM right then rather than a fixed setting. The Footprint Estimate predicts the split by the same fill-free-VRAM rule, honestly, never claiming more precision than that.
_Avoid_: Partial offload (too vague), dynamic offload
