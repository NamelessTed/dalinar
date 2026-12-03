//! The Engine Manifest schema (ADR-0002: an Engine is data, not code).
//!
//! A manifest is a TOML file `engines/<engine-id>.toml`. These types are the
//! *shape*: unknown keys are rejected, so a typo never silently drops a
//! setting. `validate.rs` checks the rules the shape can't express (ranges,
//! references between sections, template placeholders, pinned versions).
//!
//! Authoring guide and a full example: `docs/dev/engine-manifests.md`.
//! Real manifests live in `crates/dalinar/engines/`; the test-only fake
//! Engine is `crates/dalinar-testkit/engines/fake-engine.toml`.
//!
//! Template strings (launch arguments and every `args` list) may contain
//! `{placeholder}`s, filled in when an Instance is launched. Which
//! placeholders are allowed where is listed in `validate.rs`
//! (`LAUNCH_PLACEHOLDERS` etc.).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The only manifest schema version this Dalinar understands.
pub const SCHEMA_VERSION: u32 = 1;

/// One side of a setting conflict: a setting (with the values that trigger
/// the conflict) or a speculative method (which triggers it whenever the
/// Profile picks it). (EC-08) With `kind = "split_mode"` the id instead
/// names one of the Engine's `multi_device.split_modes`: it triggers the
/// conflict whenever the launch runs that Split Mode, and like a method
/// it has no values. (EC-08 batch 2a) With `kind = "model"` it is a
/// predicate on the Model the Profile runs: `attr` names the attribute
/// (`architecture` or `quantization`) and `values` the values of it the
/// Engine refuses; the side has no id.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConflictSide {
    /// The setting's, method's or Split Mode's id; empty for a
    /// `kind = "model"` side (its Model attribute goes in `attr`).
    #[serde(default)]
    pub id: String,
    /// The setting's values that trigger the conflict. For a toggle:
    /// `["true"]`, `["false"]` or both; for an enum: the option values.
    /// Empty for a method or a Split Mode (they only have an on/off state);
    /// for a Model side: the values of `attr` that trigger it, never empty.
    pub values: Vec<String>,
    /// EC-08: `kind` says what the side names — `"split_mode"` (validated
    /// against `multi_device.split_modes`) or `"model"` (a Model predicate);
    /// omitted for a setting or a speculative method, exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// EC-08 batch 2a: with `kind = "model"`, which part of the Model's own
    /// record the side tests: `architecture` (the GGUF
    /// `general.architecture`, as 41's two-part Family identity reads it)
    /// or `quantization` (the label in its file name or GGUF header).
    /// Compared ignoring case; a Model that states neither never matches,
    /// so an unknown Model leaves the conflict un-decided rather than
    /// firing on a guess (the Engine's own startup error stays the backstop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr: Option<String>,
}

/// A pair of sides the Engine refuses to run at the same time: settings
/// (with their values), a speculative method, (EC-08) one of its Split
/// Modes, or (EC-08 batch 2a) a predicate on the Model's own record. The
/// reason is what the Engine itself reports — it is shown to the user when
/// a setting is greyed out.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Conflict {
    pub a: ConflictSide,
    pub b: ConflictSide,
    /// The reason the Engine rejects the combination (user-facing).
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineManifest {
    /// Must be [`SCHEMA_VERSION`].
    pub schema_version: u32,
    pub engine: Identity,
    /// At least one. Order is the order shown in the UI.
    pub builds: Vec<Build>,
    pub launch: Launch,
    /// The settings schema. Exactly one setting has `role = "context_length"`.
    #[serde(default)]
    pub settings: Vec<Setting>,
    /// Setting combinations the Engine refuses to run at the same time (38).
    /// The reason is what the Engine reports, shown when a setting is greyed
    /// out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<Conflict>,
    /// Speculative Methods that work on the pinned versions. Empty = none.
    #[serde(default)]
    pub speculative_methods: Vec<SpeculativeMethod>,
    /// What a Launch Profile with speculative decoding *off* renders, for
    /// an Engine that drafts on its own unless told not to (e.g. an
    /// environment variable `DRAFTING=off`). Empty: nothing.
    #[serde(default)]
    pub speculative_off: SpeculativeOff,
    pub multi_device: MultiDevice,
    #[serde(default)]
    pub designed_offload: DesignedOffload,
    #[serde(default)]
    pub vision: Vision,
    pub models: ModelFormats,
    /// EC-01: the Model Sources this Engine's Models and Paired Models
    /// come from. Empty = Hugging Face only, the default everywhere.
    /// The resolution rules per source (name→id, file listing, checksums,
    /// mirrors) are Dalinar's adapters in `crate::model_source`; here the
    /// manifest only selects the sources, in the order the Downloader
    /// offers them (see `docs/dev/engine-manifests.md`, "Model Sources").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ModelSourceSpec>,
    #[serde(default)]
    pub paired_models: Vec<PairedModel>,
    /// How `convert` Paired Models are converted (28).
    #[serde(default)]
    pub conversion: Option<ConversionCommand>,
    /// (engine-catalog-freshness 03) Model Search Entries: Engines whose
    /// catalog story is "search and pick a quant" link to a pre-filled
    /// Discover search instead of pinning every variant. Distinct from
    /// `paired_models`; additive.
    #[serde(default)]
    pub model_searches: Vec<ModelSearch>,
    pub footprint: Footprint,
    /// Name of a built-in code hook, for an Engine that genuinely can't be
    /// described declaratively. No v1 Engine has one; see `validate::CODE_HOOKS`.
    pub hook: Option<String>,
    /// (engine-catalog-freshness) How to check this Engine's upstream
    /// version against its pinned version on the Engines page. Optional;
    /// absent means no upstream-version check runs for this Engine.
    #[serde(default)]
    pub upstream_check: Option<UpstreamCheck>,
}

/// The optional `[upstream_check]` block. The kind selects which upstream
/// source the check reads; the reference names the repo or image to check.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamCheck {
    /// `github_tag`, `codeberg_tag` or `registry_tag`. Validated in
    /// `validate.rs` so a typo surfaces as a `Problem`, not a panic.
    pub kind: String,
    /// `github_tag` / `codeberg_tag`: `owner/repo` (e.g. `ggml-org/llama.cpp`).
    /// `registry_tag`: the registry path (e.g. `ghcr.io/ggml-org/llama.cpp`),
    /// without the tag — the Build's pinned tag is read from the manifest.
    #[serde(default)]
    pub reference: Option<String>,
}

/// One `[[model_searches]]` entry: a link to a pre-filled Discover search
/// instead of a pinned download (engine-catalog-freshness 03).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSearch {
    /// The Model Family this search is for.
    #[serde(default)]
    pub family: String,
    /// The Hugging Face search query (repo-name pattern).
    #[serde(default)]
    pub query: String,
    /// Optional format filter, e.g. `gguf`. Absent = whatever Discover
    /// defaults to (GGUF).
    #[serde(default)]
    pub format: Option<ModelFormat>,
    /// What the link on the Engines page says.
    #[serde(default)]
    pub label: String,
}

/// Identity: who the Engine is.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    /// Stable id; also the manifest's file name (`<id>.toml`).
    pub id: String,
    pub name: String,
    pub description: String,
    /// Upstream project link.
    pub homepage: String,
    pub support_level: SupportLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportLevel {
    Supported,
    Beta,
}

/// One Engine Build. Exactly one of `image` or `install` is set.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub id: String,
    pub name: String,
    /// Pinned upstream version (e.g. a release tag). Never `latest`.
    pub version: String,
    pub gpu_stack: GpuStack,
    /// GPU architectures this Build runs on (`gfx1200`, ...), or `["any"]`
    /// for a Build that runs on any GPU its stack supports (e.g. Vulkan).
    /// LLVM generic targets (`gfx11-generic`) cover their whole family.
    pub gpu_architectures: Vec<String>,
    /// An image label in which the Build's image declares the GPU
    /// architectures it was built for (e.g. `radiance.gpu-targets`,
    /// `;`- or `,`-separated). Once installed, the installed image's label
    /// decides, so an upstream image built for more GPUs needs no Dalinar
    /// change; until then `gpu_architectures` (its mirror) does (28).
    #[serde(default)]
    pub gpu_architectures_label: Option<String>,
    /// Defaults to the Engine's Support Level.
    pub support_level: Option<SupportLevel>,
    /// An upstream-published image, pinned.
    pub image: Option<ImageRef>,
    /// Upstream's own unmodified install steps on a generic base image.
    pub install: Option<InstallSteps>,
    /// Environment variables for this Build only, added to (and winning
    /// over) `launch.env`. Values may use the launch placeholders and
    /// `{device_indices}`: the Instance's Devices as this Build's GPU stack
    /// numbers them inside the container, Primary Device first, comma
    /// separated (e.g. a visible-devices variable, so the Engine's Device 0
    /// is the Primary Device).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// How the Engine names one of the Devices it sees inside the container,
    /// with `{index}` its index there (e.g. llama.cpp Vulkan's `Vulkan{index}`).
    /// Needed by a Split Mode whose `args` use `{device_names}`.
    pub device_name: Option<String>,
    /// How many Devices this Build must run on, exactly one of these counts
    /// (Paiton: `[2]`, two R9700s). Counts the Devices whose architecture
    /// the Build runs on. Empty = any number (the default).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_counts: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuStack {
    Vulkan,
    Rocm,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ImageRef {
    /// `registry/repo:tag`, with a pinned tag (not `latest`).
    pub reference: String,
    /// Optional content digest `sha256:<64 hex>` the pull is checked against.
    pub digest: Option<String>,
    /// Optional compressed download size in bytes (sum of the layers for
    /// linux/amd64), shown before installing and as the progress total.
    pub download_bytes: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallSteps {
    /// The generic base image the steps run on (ADR-0004).
    pub base_image: ImageRef,
    pub steps: Vec<InstallStep>,
}

/// One install step. Steps are upstream's own, unmodified (ADR-0004).
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InstallStep {
    /// Download an upstream release asset, verify it, and unpack it.
    Download {
        url: String,
        /// Hex SHA-256 of the asset.
        sha256: String,
        /// Absolute path inside the container to unpack into.
        extract_to: String,
    },
    /// Run an upstream install command inside the base image.
    Run { command: Vec<String> },
}

/// How to launch the Engine and how to tell it is ready.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    /// The API the Engine exposes.
    pub api: EngineApi,
    /// The port the Engine listens on inside its container.
    pub port: u16,
    /// Overrides the image's entrypoint (needed for install-steps Builds).
    pub entrypoint: Option<Vec<String>>,
    /// The launch command template: arguments after the image/entrypoint.
    /// Setting, Speculative Method, Split Mode and vision arguments are
    /// appended after these.
    pub args: Vec<String>,
    /// Extra environment variables (values may use placeholders).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// A config file the Engine reads instead of (or besides) arguments,
    /// for an Engine configured by file only (28). Settings, Speculative
    /// Methods and Split Modes add their `config` entries to it.
    #[serde(default)]
    pub config_file: Option<ConfigFile>,
    /// Container settings upstream's run instructions need (28).
    #[serde(default)]
    pub container: ContainerSettings,
    pub health: HealthCheck,
    /// Where the Engine reports live performance numbers over HTTP, if it
    /// does (18). The service fetches it generically and reads the named
    /// metrics; *which* names an Engine uses is manifest knowledge, never
    /// engine-specific code.
    #[serde(default)]
    pub metrics: Option<Metrics>,
    /// Log lines that mean the Engine ran out of VRAM on a Device. When the
    /// container ends and one of its last log lines matches, the crash is
    /// reported as `out_of_vram` rather than a plain exit. The wording is
    /// the Engine's, so it lives here, never in Rust (STD-1, ADR-0002).
    #[serde(default)]
    pub vram_oom_markers: Vec<LogMarker>,
    /// Log lines in which the Engine says why it stopped (38), e.g.
    /// Strata's `strata: ...` lines. A crash message quotes the last of its
    /// last log lines that matches, so the user reads the Engine's reason,
    /// not only the exit code.
    #[serde(default)]
    pub error_markers: Vec<LogMarker>,
    /// An Engine that always wants an API key (Strata): the environment
    /// variable Dalinar puts a fresh random key in for each Instance. Every
    /// request Dalinar makes to the Instance (Gateway, test prompt, health,
    /// metrics) then carries `Authorization: Bearer <key>` (SPEC-C-6).
    #[serde(default)]
    pub api_key_env: Option<String>,
}

/// A log line pattern: one fragment the line contains, or a list of
/// fragments it contains all of (`["unable to allocate", "buffer"]`).
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum LogMarker {
    Contains(String),
    ContainsAll(Vec<String>),
}

impl LogMarker {
    pub fn fragments(&self) -> &[String] {
        match self {
            LogMarker::Contains(s) => std::slice::from_ref(s),
            LogMarker::ContainsAll(v) => v,
        }
    }

    pub fn matches(&self, line: &str) -> bool {
        self.fragments().iter().all(|f| line.contains(f.as_str()))
    }
}

/// A config file Dalinar writes for each Instance and mounts read-only into
/// its container at `path` (28). `{config_file}` in `launch.args` is that
/// path.
///
/// Its document is `base` (a TOML table; string values may use the launch
/// placeholders), then every setting's, Speculative Method's and Split
/// Mode's [`ConfigEntries`] on top, in the same order as arguments.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// Absolute path inside the container.
    pub path: String,
    pub format: ConfigFormat,
    #[serde(default)]
    pub base: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigFormat {
    Yaml,
}

/// `[launch.container]`: what upstream's own run command adds (28). Each is
/// off unless the manifest says so, with the upstream source in a comment.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerSettings {
    /// `--init`: an init process passes SIGTERM on to the Engine.
    #[serde(default)]
    pub init: bool,
    /// `--security-opt seccomp=unconfined`.
    #[serde(default)]
    pub unconfined_seccomp: bool,
    /// `--ulimit memlock=-1`.
    #[serde(default)]
    pub unlimited_memlock: bool,
    /// Seconds between SIGTERM and SIGKILL when stopping (default 10).
    pub stop_grace_s: Option<u64>,
    /// `--shm-size` in bytes: a `/dev/shm` big enough for an Engine whose
    /// worker processes share tensors through it (PyTorch tensor and
    /// pipeline parallel, SPEC-C-4).
    #[serde(default)]
    pub shm_size_bytes: Option<u64>,
    /// A folder inside the container where the Engine keeps its own state
    /// (derived packs, downloaded drafters): Dalinar mounts
    /// `<data_dir>/engine-state/<engine id>` there read-write, so it
    /// survives restarts. Not the Model Library (SPEC-C-6).
    #[serde(default)]
    pub state_dir: Option<String>,
    /// Subpaths under `/models` (the Model Library, mounted read-only in
    /// every container, SPEC-C-6) that this Build's own image declares as
    /// its OWN `VOLUME`, e.g. `/models/cache`. Podman tries to create an
    /// anonymous volume's mountpoint there at container start; since
    /// `/models` is already a read-only bind by the time that happens, the
    /// `mkdir` fails outright (EROFS) and the container never starts.
    /// Dalinar pre-creates each of these as an empty folder inside the
    /// Library root before mounting it, so the directory already exists
    /// (inherited from the read-only bind, same as any other Library
    /// content) and no `mkdir` is ever attempted. Nothing is written
    /// there by Dalinar or the Engine; it stays empty on the real Library.
    #[serde(default)]
    pub reserve_library_subpaths: Vec<String>,
}

/// Entries for an Engine's [`ConfigFile`]: a dotted key path (each segment
/// may use placeholders, e.g. `models.{name}.max-model-len`) → a value. A
/// string value that is exactly one placeholder (`"{value}"`, `"{port}"`)
/// takes that placeholder's own type (a number stays a number); other
/// strings are filled as text.
pub type ConfigEntries = BTreeMap<String, serde_json::Value>;

/// Live numbers the Engine exposes over HTTP (18). The service fetches
/// `path` on the Instance's port each monitoring tick; the metric names
/// say which gauge answers which question, so the dashboard stays
/// engine-agnostic.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metrics {
    /// Path of the metrics endpoint, e.g. `/metrics`.
    pub path: String,
    #[serde(default)]
    pub format: MetricsFormat,
    /// Name of the gauge answering "generated tokens per second" (decode).
    pub tokens_per_second: Option<String>,
    /// Name of the gauge answering "prompt-processing tokens per second" (encode).
    #[serde(default)]
    pub encode_tokens_per_second: Option<String>,
    /// Name of a counter of generated tokens, for an Engine that counts
    /// rather than reports a rate (vLLM's `vllm:generation_tokens_total`):
    /// the dashboard shows its rate per second between two scrapes. Used
    /// when `tokens_per_second` isn't declared (SPEC-B-7).
    #[serde(default)]
    pub generated_tokens_counter: Option<String>,
    /// Name of the gauge answering "requests being served right now".
    pub active_requests: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricsFormat {
    /// Prometheus text exposition: `name{labels…} value` per line.
    #[default]
    Prometheus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineApi {
    /// OpenAI-compatible `/v1/...` (chat completions, completions, models,
    /// embeddings). The only API the v1 Gateway routes to.
    Openai,
}

/// An HTTP GET against the Engine; the Instance is ready once it answers
/// `expect_status`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthCheck {
    pub path: String,
    #[serde(default = "default_expect_status")]
    pub expect_status: u16,
    #[serde(default = "default_interval_ms")]
    pub interval_ms: u64,
    /// How long loading may take before the start counts as failed.
    #[serde(default = "default_startup_timeout_s")]
    pub startup_timeout_s: u64,
}

fn default_expect_status() -> u16 {
    200
}
fn default_interval_ms() -> u64 {
    1000
}
fn default_startup_timeout_s() -> u64 {
    600
}

/// One entry of the settings schema.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tier: Tier,
    #[serde(rename = "type")]
    pub kind: SettingType,
    /// The Engine's recommended default: a bool (toggle), an option value
    /// (enum) or a number (integer/float) inside the range.
    pub default: serde_json::Value,
    /// Range for integer/float settings (both required).
    pub min: Option<serde_json::Number>,
    pub max: Option<serde_json::Number>,
    pub step: Option<serde_json::Number>,
    /// (45) Per-Family range overrides, integer/float settings only:
    /// each entry carries `applies_to` (38's scoping mechanism, reused)
    /// and narrows the accepted range to `min`..`max` while it holds
    /// (e.g. Strata's `parallel` capped at 16 for the Qwen3.8-Flash-Next
    /// families while Inkling still takes 64). `validate.rs` rejects
    /// anything malformed naming its path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<RangeOverride>,
    /// Unit shown next to the value (e.g. `MiB`, `tokens`).
    pub unit: Option<String>,
    /// Choices for enum settings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<SettingOption>,
    /// Arguments rendered for this setting; `{value}` is the chosen value.
    /// For toggles, rendered when the toggle is on.
    #[serde(default, skip_serializing)]
    pub args: Vec<String>,
    /// Toggles only: arguments rendered when the toggle is off.
    #[serde(default, skip_serializing)]
    pub args_off: Vec<String>,
    /// Entries for `launch.config_file`, like `args` (`{value}` = the
    /// chosen value; toggles: when on).
    #[serde(default, skip_serializing)]
    pub config: ConfigEntries,
    /// Toggles only: config entries when the toggle is off.
    #[serde(default, skip_serializing)]
    pub config_off: ConfigEntries,
    /// A setting Dalinar itself relies on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<SettingRole>,
    /// Enum settings only: unless the user picked a value, take it from the
    /// Model the Profile runs (SPEC-C-5): its quantization (the option whose
    /// value is the Model's quantization or ends its name), or its Family
    /// (the option whose `model_families` names it, else whose
    /// `model_architectures` has its architecture). No match: `default`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_from_model: Option<FromModel>,
    /// Only for some values of another enum setting (38), e.g. the Model
    /// families of Strata's `family`: otherwise the setting doesn't apply,
    /// the editor greys it out and the launch never sends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_to: Option<AppliesTo>,
    /// The `default` only mirrors the Engine's own choice (38): unless the
    /// user picked a value, nothing is sent and the Engine decides (Strata
    /// plans its KV format, slots and RAM arena itself). The `default` is
    /// still what the Footprint Estimate assumes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub engine_decides: bool,
}

/// Which values of another (enum) setting something applies to (38).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppliesTo {
    /// The enum setting it depends on (itself not scoped).
    pub setting: String,
    /// Its option values for which this applies.
    pub values: Vec<String>,
}

impl AppliesTo {
    /// Whether it applies when the settings hold `values`. A setting
    /// without a value (it didn't apply itself) means no.
    pub fn holds(&self, values: &std::collections::BTreeMap<String, serde_json::Value>) -> bool {
        values
            .get(&self.setting)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|v| self.values.iter().any(|x| x == v))
    }

    /// (48) The words the two "why doesn't this apply" sites share, owned
    /// here so they can't drift: `wanted` names the option values this scope
    /// wants (by their option labels, falling back to the raw value), tagged
    /// with the scoped setting's own manifest label; `current` is that
    /// setting's value now — empty when it has none (it doesn't apply either).
    /// Call it only when [`AppliesTo::holds`] is false, with `on` the setting
    /// `setting` names. Each site keeps its own lead-in: `catalog/launch.rs`
    /// greys the editor's control out with "Only for …; this Profile runs
    /// …", `compatibility/speculative.rs` notes "on <Engine> is only for …;
    /// <Model> runs as …".
    pub fn why_not(
        &self,
        on: &Setting,
        now: &std::collections::BTreeMap<String, serde_json::Value>,
    ) -> ScopeWords {
        let label = |v: &str| {
            on.options
                .iter()
                .find(|o| o.value == v)
                .map_or(v.to_owned(), |o| o.label.clone())
        };
        let wanted: Vec<String> = self.values.iter().map(|v| label(v)).collect();
        let current = now
            .get(&self.setting)
            .and_then(serde_json::Value::as_str)
            .map(label)
            .unwrap_or_default();
        ScopeWords {
            wanted: format!("{} ({})", wanted.join(", "), on.name),
            current,
        }
    }
}

/// One scope's [`AppliesTo::why_not`] wording, shared by the editor's grey-out
/// and the Library's speculative note (48).
pub struct ScopeWords {
    /// `<wanted option labels> (<scoped setting's label>)`, e.g.
    /// `Flash-Next (Model Family)`.
    pub wanted: String,
    /// The scoped setting's own value now, labelled; empty when it has none.
    pub current: String,
}

/// (45) One per-Family narrowing of a numeric setting's accepted range.
/// The `applies_to` scoping is exactly 38's mechanism (another unscoped
/// enum setting, some of its option values — for Strata, the Model families
/// whose engine caps the setting); while it holds, the launch, the save
/// and the editor judge values against `min`..`max` instead of the
/// setting's global range. Both bounds are required and must narrow,
/// not widen, the global range (`validate.rs` refuses a malformed entry
/// naming its path).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RangeOverride {
    pub applies_to: AppliesTo,
    pub min: serde_json::Number,
    pub max: serde_json::Number,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FromModel {
    Quantization,
    Family,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Basic,
    Advanced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingType {
    Toggle,
    Enum,
    Integer,
    Float,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingRole {
    /// The context length. Required, integer, always basic.
    ContextLength,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SettingOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
    /// (EC-09) A file in the Model's directory (a path relative to it)
    /// that this option loads: `{file}` in the args that render for the
    /// option carries the Model's copy of it. The Model's files are
    /// checked against it — the editor greys the option out and the
    /// Profile's save refuses it when the Model lacks the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Overrides the setting's `args` for this option.
    #[serde(skip_serializing)]
    pub args: Option<Vec<String>>,
    /// Overrides the setting's `config` for this option.
    #[serde(default, skip_serializing)]
    pub config: Option<ConfigEntries>,
    /// What one element of the context cache costs with this option, in
    /// bytes (e.g. `2.0` for f16, `1.0625` for q8_0: 34-byte blocks of 32).
    /// Only meaningful on a setting listed in
    /// `footprint.context_cache.cache_type_settings`; an option without it
    /// (e.g. "let the Engine choose") costs what the default option costs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_per_element: Option<f64>,
    /// With `default_from_model = "family"`: the Model Families (ids or
    /// names, any case) this option is for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_families: Vec<String>,
    /// With `default_from_model = "family"`: the Model architectures (GGUF
    /// `general.architecture`) this option is for, when no Family matched.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_architectures: Vec<String>,
    /// Only for some values of another enum setting (38), e.g. a KV format
    /// one family's engine takes: otherwise this option isn't sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_to: Option<AppliesTo>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SpeculativeMethod {
    pub id: String,
    pub kind: SpeculativeKind,
    pub name: String,
    pub description: Option<String>,
    /// Whether the user must choose a Drafter (a separate Drafter Model in
    /// the Model Library). Must agree with `drafter`.
    pub needs_drafter: bool,
    /// Where the method's drafter comes from. Defaults from `kind`
    /// ([`SpeculativeKind::default_drafter`]): a separate Drafter for the
    /// Drafter kinds, the Model's own heads for MTP, none for n-gram.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drafter: Option<DrafterSource>,
    /// Defaults to the Engine's Support Level.
    pub support_level: Option<SupportLevel>,
    /// The Method the Launch Profile editor starts on for a new Profile
    /// (Paiton: speculative decoding on by default). At most one per Engine.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recommended: bool,
    /// Limit to these Builds. Empty = every Build.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub builds: Vec<String>,
    /// Limit to Models of these Model Families (by id or name). Empty = any
    /// Family (e.g. a DSpark that only supports one Family's drafts so far).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_families: Vec<String>,
    /// The GGUF architectures those Families have (`general.architecture`).
    /// A Model that only shares a Family's bare name across orgs needs its
    /// architecture to be one of these, or it is not that Family (41).
    /// Empty = the manifest states none, so the name decides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_architectures: Vec<String>,
    /// Arguments that turn the method on.
    #[serde(default, skip_serializing)]
    pub args: Vec<String>,
    /// Arguments for the Drafter; `{drafter}` is its file (only when
    /// `needs_drafter`).
    #[serde(default, skip_serializing)]
    pub drafter_args: Vec<String>,
    /// Environment variables that turn the method on (for an Engine set up
    /// by its environment); values may use `{drafter}` when `needs_drafter`.
    #[serde(default, skip_serializing)]
    pub env: BTreeMap<String, String>,
    /// Config-file entries that turn the method on (28).
    #[serde(default, skip_serializing)]
    pub config: ConfigEntries,
    /// Only for Models that carry no drafter of their own (e.g. an
    /// Engine that refuses prompt lookup next to a built-in draft head).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub only_without_built_in_drafter: bool,
    /// Only for some values of an enum setting (38), e.g. the Strata
    /// families whose engine runs this drafter. Judged on the value the
    /// Model gives the setting (`default_from_model`), else its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_to: Option<AppliesTo>,
}

impl SpeculativeMethod {
    /// `drafter`, or the default for the method's kind.
    pub fn drafter_source(&self) -> DrafterSource {
        self.drafter.unwrap_or(self.kind.default_drafter())
    }
}

/// Where a Speculative Method's drafter comes from (16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DrafterSource {
    /// A separate Drafter Model the user picks (and can download), passed
    /// as `{drafter}`.
    Separate,
    /// Inside the Model's own files: MTP heads, or a drafter merged into
    /// the Model (a Radiance `.rad`). Only Models that carry it can use the
    /// method (the Model's `built_in_speculative`).
    BuiltIn,
    /// The Engine fetches or derives its drafter itself; nothing to choose.
    Engine,
    /// The method needs no drafter at all (n-gram).
    None,
}

/// See [`EngineManifest::speculative_off`].
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SpeculativeOff {
    #[serde(default, skip_serializing)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing)]
    pub config: ConfigEntries,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeculativeKind {
    Mtp,
    DraftModel,
    Eagle3,
    Dflash,
    Dspark,
    Ngram,
}

impl SpeculativeKind {
    /// MTP and n-gram need no Drafter; every other method does (GLOSSARY).
    pub fn needs_drafter(self) -> bool {
        !matches!(self, Self::Mtp | Self::Ngram)
    }

    /// Where this kind's drafter usually comes from.
    pub fn default_drafter(self) -> DrafterSource {
        match self {
            Self::Mtp => DrafterSource::BuiltIn,
            Self::Ngram => DrafterSource::None,
            _ => DrafterSource::Separate,
        }
    }

    /// `draft_model`, `eagle3`, ... as in manifests.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mtp => "mtp",
            Self::DraftModel => "draft_model",
            Self::Eagle3 => "eagle3",
            Self::Dflash => "dflash",
            Self::Dspark => "dspark",
            Self::Ngram => "ngram",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MultiDevice {
    /// Whether one Instance may use several Devices.
    pub supported: bool,
    /// Non-empty exactly when `supported`.
    #[serde(default)]
    pub split_modes: Vec<SplitMode>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SplitMode {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// Arguments; `{proportions}` is the comma-separated per-Device split
    /// in percent, in the Profile's Device order (the Primary Device
    /// first). A Split Mode whose arguments don't use it splits evenly.
    /// `{device_names}` is the Devices as the Engine names them (the
    /// Build's `device_name`), in the same order. `{count}` is how many
    /// Devices the Instance spans (e.g. `--tensor-parallel-size {count}`).
    #[serde(default, skip_serializing)]
    pub args: Vec<String>,
    /// Config-file entries; `{device_count}` is how many Devices (a number).
    #[serde(default, skip_serializing)]
    pub config: ConfigEntries,
    #[serde(default = "default_min_devices")]
    pub min_devices: u32,
    pub max_devices: Option<u32>,
    /// Exact Device counts allowed (e.g. tensor parallel: `[2, 4, 8]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_counts: Vec<u32>,
    /// All Devices must be the same model.
    #[serde(default)]
    pub identical_devices: bool,
    /// Refused on one Device, with its reason, instead of run without a split
    /// (Paiton's tensor parallel needs exactly two Devices; ticket 05). Other
    /// Split Modes keep the one-Device behaviour: no split, nothing sent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refuse_on_one_device: bool,
    /// Limit to these Builds. Empty = every Build.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub builds: Vec<String>,
    pub support_level: Option<SupportLevel>,
    /// Where the context cache goes: split with the layers (default), or
    /// all on the Primary Device (e.g. llama.cpp's row split). Read by the
    /// Footprint Estimate.
    #[serde(default)]
    pub context_cache: CachePlacement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CachePlacement {
    /// Each Device holds the cache of the layers it holds.
    #[default]
    Split,
    /// The Primary Device holds the whole context cache.
    Primary,
}

fn default_min_devices() -> u32 {
    2
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DesignedOffload {
    pub enabled: bool,
    /// Limit Designed Offload to these Model Families. Empty = all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_families: Vec<String>,
    /// The GGUF architectures those Families have (see
    /// [`SpeculativeMethod::model_architectures`], 41).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_architectures: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Vision {
    pub supported: bool,
    /// How a Vision Projector is passed; `{vision_projector}` is its file.
    #[serde(default, skip_serializing)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelFormats {
    pub formats: Vec<ModelFormat>,
    /// Model architectures accepted (GGUF `general.architecture` or the HF
    /// `architectures` entry). Empty = any the format allows.
    #[serde(default)]
    pub architectures: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelFormat {
    Gguf,
    Safetensors,
    /// Radiance's converted format.
    Rad,
}

/// One `[sources]` entry: a Model Source this Engine uses (EC-01).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSourceSpec {
    /// Always `huggingface` (`crate::model_source::SourceName`); the only
    /// Model Source Dalinar ships (59).
    pub source: crate::model_source::SourceName,
    /// Offer this source first when the Downloader picks one for this
    /// Engine's Models. At most one entry may say so; when none does,
    /// the first entry wins.
    #[serde(default)]
    pub default: bool,
    /// The API host to use for this source instead of the built-in one
    /// (a private mirror), an `https://` origin. Every default and
    /// override you add needs its source cited in a comment
    /// (rule in `docs/dev/engine-manifests.md`).
    #[serde(default)]
    pub base_url: Option<String>,
    /// name→id: where the source files this Engine's Models under a
    /// different name, `{model}` = the Model Family's Model name
    /// (e.g. `unsloth/{model}-GGUF`: the same GGUF repo at
    /// ModelScope keeps Hugging Face's id, `research/unsloth.md`).
    /// Absent: the same id as at Hugging Face.
    #[serde(default)]
    pub name_pattern: Option<String>,
    /// The Engine's own switches that would make it fetch Models behind
    /// Dalinar's back (vLLM's `VLLM_USE_MODELSCOPE`, Strata's
    /// `ALLOW_DOWNLOAD`, llama.cpp's `MODEL_ENDPOINT` / `-dr`): Dalinar
    /// applies these at every launch — env vars set after the Build's
    /// own env (they win), arguments appended after everything else it
    /// renders and before the user's extra arguments — so every byte
    /// flows through the Model Library. Cite the upstream doc for each
    /// entry (the decision box of EC-01).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_download_off: Option<SelfDownloadOff>,
}

/// `self_download_off` in a [`ModelSourceSpec`]: what Dalinar sets
/// (env) and passes (args) to switch the Engine's own fetching off.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelfDownloadOff {
    /// Environment variables for every Instance of this Engine; values
    /// may use the launch and Build-env placeholders.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Arguments appended to the rendered launch command.
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PairedModel {
    pub id: String,
    pub name: String,
    pub family: String,
    /// The Model architecture the Model is stated to have, when its files
    /// don't state one Dalinar can read (a safetensors repo's config names
    /// its own class, not the Engine's architecture id). Paiton's Flash Next
    /// weights state `qwen4exp` (ticket 03).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    pub format: ModelFormat,
    pub source: ModelLocation,
    /// Limit to these Builds. Empty = every Build.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub builds: Vec<String>,
    pub support_level: SupportLevel,
    #[serde(default)]
    pub drafters: Vec<PairedFile>,
    #[serde(default)]
    pub vision_projectors: Vec<PairedFile>,
    /// Speculative Method kinds the Model's own files carry, so they need
    /// no separate Drafter: MTP heads, or a drafter built into the file (a
    /// Radiance `.rad` with its DFlash or DSpark drafter merged in). A GGUF
    /// Model's MTP layers are also found from its header.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub built_in_speculative: Vec<SpeculativeKind>,
    /// The Model's own files read pictures, with no separate Vision
    /// Projector (e.g. a Radiance `.rad` with its vision tower inside).
    #[serde(default)]
    pub vision: bool,
    /// The Model's attention shape, for a format whose header Dalinar
    /// can't read (`.rad`): what the context cache costs per token (28).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_shape: Option<KvShape>,
    /// Radiance: whether this is a preconverted download or needs converting.
    pub conversion: Option<Conversion>,
    /// A one-off Setup Step (glossary; ticket 04) the Engine's image runs
    /// once after this Model downloads, before its first Instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<SetupStep>,
}

/// A Setup Step: one run of the Engine's own image that prepares files the
/// Engine needs from a downloaded Paired Model (e.g. Paiton's weight view).
/// It is not a conversion: its output is not a Library Model.
///
/// Dalinar mounts the Model's folder read-only at `/models/ck`, the Model's
/// `view` folder read-write at `/models/view`, and the base model's config
/// folder read-only at `/models/base`; `args` name those container paths
/// and the drafter folder, in that order: `[checkpoint, view, base, drafter]`,
/// where `drafter` is the image's drafter folder as the container sees it.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SetupStep {
    /// Stable id. Its success is recorded on the Library Model, so the step
    /// runs once per Model.
    pub id: String,
    /// The command in the installed Build's image.
    pub entrypoint: Vec<String>,
    pub args: Vec<String>,
    /// The base model's config and tokenizer files the step reads, which the
    /// Paired Model's own repository does not carry. Fetched once from the
    /// base repo at the pinned revision and checked against its published
    /// checksums.
    pub base: SetupBase,
}

/// Where a Setup Step's base model files come from.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SetupBase {
    /// Hugging Face repo id, e.g. `Qwen/Qwen3.8-Flash-Next`.
    pub repo: String,
    /// The pinned commit the files are read at.
    pub revision: String,
    /// Top-level files of the repo, at the pinned revision.
    pub files: Vec<String>,
}

/// The layers that keep a context cache growing with the context (full
/// attention; sliding-window, linear-attention and convolution layers keep
/// a fixed-size state and are left out), from the Model's `config.json`.
/// Per token each holds `head_count_kv × key_length` K elements and
/// `head_count_kv × value_length` V elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KvShape {
    pub layers: u64,
    pub head_count_kv: u64,
    pub key_length: u64,
    pub value_length: u64,
}

/// Where a Model file is downloaded from (possibly outside Hugging Face).
/// (EC-01, 59) The `kind` names the Model Source whose adapter resolves it,
/// so adding a source is data, not code: `huggingface` and `url` (a direct
/// URL or release asset, fetched by URL, not through a source). The four
/// non-canonical sources researched for EC-01 (an Hugging Face mirror,
/// ModelScope, Civitai, OCI `ai/*` repos) were removed in ticket 59: no
/// manifest ever bundled a reference to them.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelLocation {
    Huggingface {
        repo: String,
        /// File path inside the repo. Empty: the whole repo's top-level
        /// files, i.e. a checkpoint to convert (28).
        #[serde(default)]
        path: String,
        #[serde(default = "default_revision")]
        revision: String,
        /// See [`ModelLocation::save_as`].
        #[serde(default)]
        save_as: Option<String>,
    },
    /// A direct URL or release asset (e.g.
    /// `https://github.com/<owner>/<repo>/releases/download/<tag>/<file>`).
    Url {
        url: String,
        /// Published checksum, when the source has one. A file without one
        /// can't be verified, so it isn't downloaded.
        sha256: Option<String>,
        /// See [`ModelLocation::save_as`].
        #[serde(default)]
        save_as: Option<String>,
    },
}

impl ModelLocation {
    /// The file name to store a single-file download under in the Library,
    /// when the source's name isn't usable as is (e.g. a `*.gguf_file` that
    /// must be renamed to `.gguf` before an Engine loads it).
    pub fn save_as(&self) -> Option<&str> {
        match self {
            Self::Huggingface { save_as, .. } | Self::Url { save_as, .. } => save_as.as_deref(),
        }
    }

    /// (EC-01) The Model Source whose adapter resolves this location; `url`
    /// is fetched by URL instead, through no source at all.
    pub fn source_name(&self) -> Option<crate::model_source::SourceName> {
        match self {
            Self::Huggingface { .. } => Some(crate::model_source::SourceName::Huggingface),
            Self::Url { .. } => None,
        }
    }

    /// What to look up at that source: the repo id, or the direct URL.
    pub fn source_id(&self) -> &str {
        match self {
            Self::Huggingface { repo, .. } => repo.as_str(),
            Self::Url { url, .. } => url.as_str(),
        }
    }
}

fn default_revision() -> String {
    "main".into()
}

/// A Drafter or Vision Projector paired with a Paired Model.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PairedFile {
    pub id: String,
    pub name: String,
    pub source: ModelLocation,
    /// Drafters: the Speculative Method (id) this Drafter is for.
    pub speculative_method: Option<String>,
    /// The Drafter's own file format: most Drafters are a GGUF file next
    /// to a GGUF Paired Model, so that is the default; an Engine whose
    /// Paired Model is safetensors and whose Drafter is its own small
    /// Hugging Face repo (vLLM-style, loaded by folder through
    /// `{drafter_dir}`) must say `format = "safetensors"` here so the
    /// Downloader fetches the whole repo (config.json included) instead
    /// of treating `source.path` as the one GGUF file to grab.
    #[serde(default = "default_drafter_format")]
    pub format: ModelFormat,
}

fn default_drafter_format() -> ModelFormat {
    ModelFormat::Gguf
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Conversion {
    /// Download the converted Model as is.
    Preconverted,
    /// Download the source checkpoint (the Paired Model's `source`: a whole
    /// Hugging Face repo, `path` empty) and convert it on this Host with the
    /// Engine's [`ConversionCommand`], into a new Model of the same Family.
    Convert {
        /// Upstream's recipe file name (inside the Engine's image), if the
        /// row uses one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recipe: Option<String>,
        /// The converted file's name, e.g. `lfm3-1.7b-iq8r.rad`.
        output: String,
        /// Further arguments upstream gives for this Model (e.g.
        /// `["--max-ctx", "4096"]`).
        #[serde(default, skip_serializing)]
        args: Vec<String>,
        /// A second checkpoint merged in as the Model's drafter (a whole
        /// Hugging Face repo).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draft_model: Option<ModelLocation>,
        /// About how big the output gets (upstream's size), for progress.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_bytes: Option<u64>,
    },
}

/// How the Engine's own converter runs (28): a one-off container from the
/// installed Build's image, with the source checkpoint mounted read-only at
/// `/source` (a drafter checkpoint at `/draft`) and an empty output folder
/// at `/output`. Placeholders: `{checkpoint}` (= `/source`), `{output}`
/// (= `/output/<conversion.output>`), `{recipe}`, `{draft_model}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversionCommand {
    /// Replaces the image's entrypoint (e.g. `["rad-convert"]`).
    pub entrypoint: Vec<String>,
    /// Arguments for every conversion; must use `{checkpoint}` and `{output}`.
    pub args: Vec<String>,
    /// Added when the Paired Model names a recipe; uses `{recipe}`.
    #[serde(default)]
    pub recipe_args: Vec<String>,
    /// Added when the Paired Model has a `draft_model`; uses `{draft_model}`.
    #[serde(default)]
    pub draft_model_args: Vec<String>,
}

/// Footprint parameters, researched from upstream docs when the manifest is
/// written. Dalinar never reads docs at runtime. The Footprint Estimator
/// (`crate::footprint`) reads only these, the Model's own header and the
/// Profile's setting values, so an Engine needs no estimation code.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Footprint {
    /// Fixed Engine overhead per Device it runs on (runtime, driver context,
    /// output buffers). The compute buffer is `compute_buffer`, not this.
    pub vram_overhead_bytes: u64,
    /// Engine overhead in system RAM.
    pub ram_overhead_bytes: u64,
    /// Model bytes the Engine keeps in pinned system RAM whatever the
    /// GPU-layers setting says (Paiton's n-gram table). Sized from the Model's
    /// own files and never more than the Model is.
    #[serde(default)]
    pub host_model_bytes: u64,
    /// What the researched numbers leave out, in words. Each one is named in
    /// the `estimate_incomplete` warning instead of counted as a made-up number.
    #[serde(default)]
    pub unsourced: Vec<String>,
    pub context_cache: ContextCache,
    /// Settings whose value reserves system RAM (e.g. a host prompt cache).
    /// Numeric settings, or enum settings whose option values are numbers
    /// (`"1024"`) or a sentinel the Engine accepts as-is (`auto`, EC-07),
    /// which prices at the setting's manifest default — the researched
    /// value.
    #[serde(default)]
    pub ram_settings: Vec<RamSetting>,
    /// An integer setting saying how many of the Model's layers go on the
    /// GPU; the rest (their weights and context cache) stay in system RAM.
    /// A value at or above the Model's layer count means all of them, so a
    /// sentinel maximum like `999` reads as "all". Unset: everything is on
    /// the GPU.
    pub gpu_layers_setting: Option<String>,
    /// The compute buffer per Device, scaling with the settings. Unset: no
    /// compute buffer beyond `vram_overhead_bytes`.
    pub compute_buffer: Option<ComputeBuffer>,
    /// A float setting (0–1] naming the fraction of each Device's *total*
    /// VRAM the Engine takes up front, whatever the Model needs (vLLM's
    /// `--gpu-memory-utilization`: weights, then the context cache fills
    /// the rest). Each Device's prediction is then at least that fraction
    /// of its total (SPEC-C-3).
    #[serde(default)]
    pub vram_fraction_setting: Option<String>,
    /// Tensors (by GGUF name) the Engine keeps in system RAM whatever the
    /// GPU-layers setting says, e.g. llama.cpp's input embeddings
    /// `token_embd.weight` (SPEC-A-8). Sized from the Model's tensor index.
    #[serde(default)]
    pub host_tensors: Vec<String>,
    /// The output layer's tensors, which go on the GPU only when the
    /// GPU-layers setting is *above* the Model's layer count (llama.cpp
    /// counts the output layer as one more layer, SPEC-A-8).
    #[serde(default)]
    pub output_tensors: Vec<String>,
    /// Dynamic expert placement: a set of expert tensors that is split
    /// between the GPU and system RAM at launch time, by free VRAM, instead
    /// of a fixed manifest decision. Absent = no expert tiering.
    #[serde(default)]
    pub expert_tiering: Option<ExpertTiering>,
}

/// The optional `[footprint.expert_tiering]` block (footprint-expert-tiering
/// 01). Only `fill_free_vram` is implemented for now.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExpertTiering {
    /// Opts the manifest into dynamic expert placement.
    pub enabled: bool,
    /// GGUF tensor name patterns (same shape as `host_tensors`/`output_tensors`),
    /// summed from the Model's own header to get the total offloadable expert
    /// bytes — not a manifest-stated constant.
    #[serde(default)]
    pub expert_tensors: Vec<String>,
    /// The one supported rule: the launcher keeps as many expert bytes on the
    /// GPU as fit in the free VRAM remaining after every other demand.
    /// Validated in `validate.rs` as exactly `"fill_free_vram"`.
    pub mode: String,
    /// Floor on GPU-resident expert bytes: the launcher never drops below
    /// this many expert bytes on the GPU, whatever the free VRAM says.
    #[serde(default)]
    pub min_gpu_bytes: u64,
}

/// `base_bytes + Σ terms`, where each term is `bytes × Π per` (and only
/// counts while its `when` holds).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComputeBuffer {
    #[serde(default)]
    pub base_bytes: u64,
    #[serde(default)]
    pub terms: Vec<ComputeTerm>,
}

/// One term of the compute buffer: `bytes` times every quantity in `per`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComputeTerm {
    /// Bytes per unit of the product (e.g. `4` for f32 activations).
    pub bytes: f64,
    /// Numeric setting ids (the context-length setting included) and Model
    /// quantities from [`MODEL_QUANTITIES`] (`model.vocab_size`, ...).
    #[serde(default)]
    pub per: Vec<String>,
    /// Count the term only while this setting has one of these values.
    pub when: Option<TermCondition>,
}

/// An enum setting's value (or a toggle's `"true"` / `"false"`).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TermCondition {
    pub setting: String,
    pub values: Vec<String>,
}

/// Model quantities a compute-buffer term may multiply by, read from the
/// Model's own header (GGUF: `<arch>.block_count`, `<arch>.embedding_length`,
/// `<arch>.feed_forward_length`, `<arch>.attention.head_count`,
/// `<arch>.attention.head_count_kv`, and the length of
/// `tokenizer.ggml.tokens`).
pub const MODEL_QUANTITIES: &[&str] = &[
    "model.layers",
    "model.embedding_length",
    "model.feed_forward_length",
    "model.head_count",
    "model.head_count_kv",
    "model.vocab_size",
];

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContextCache {
    pub scaling: CacheScaling,
    /// `fixed_per_token` only: bytes per token of context with every cache
    /// type setting at its default.
    pub bytes_per_token: Option<u64>,
    /// Enum settings whose value is a cache element type (`f16`, `q8_0`...),
    /// each option carrying its `bytes_per_element`. One setting covers the
    /// whole cache; two are the K half then the V half.
    #[serde(default)]
    pub cache_type_settings: Vec<String>,
    /// An integer setting: set only when *each* parallel request gets the
    /// full context length (the cache scales with it). Leave unset when the
    /// context length is shared by all requests.
    pub parallel_setting: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheScaling {
    /// From the Model's attention shape (layers × KV heads × head size,
    /// for K and for V) times the cache element type, per token of context.
    ModelKv,
    /// A fixed number of bytes per token of context, scaled by the chosen
    /// cache type against the default one.
    FixedPerToken,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RamSetting {
    pub setting: String,
    /// Bytes per unit of the setting's value (e.g. 1048576 for MiB).
    pub bytes_per_unit: u64,
}
