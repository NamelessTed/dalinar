//! Engine Manifest rules beyond the TOML shape.
//!
//! `validate` collects *every* problem (not just the first), each with a
//! dotted path into the manifest (`builds.rocm.image.reference`), so a
//! manifest author can fix them all in one pass and the Catalog page can
//! show why an Engine is unavailable.

use std::collections::BTreeSet;

use serde::Serialize;

use super::manifest::*;

/// Built-in code hooks a manifest may name in `hook`. ADR-0002 keeps the
/// door open for an Engine that genuinely can't be described as data; no v1
/// Engine needs one, so the list is empty and any `hook` is rejected.
pub const CODE_HOOKS: &[&str] = &[];

/// Placeholders allowed in `launch.args`, `launch.entrypoint` and
/// `launch.env` values.
pub const LAUNCH_PLACEHOLDERS: &[&str] = &[
    "model",       // container path of the Model file (first shard)
    "model_dir",   // container path of the Model's folder (safetensors repos)
    "models_dir",  // container path where the Model Library is mounted (read-only)
    "name",        // the Launch Profile name (the Gateway model id)
    "port",        // `launch.port`
    "config_file", // `launch.config_file.path` (only with a config file, 28)
];
/// In `conversion.args` (28).
pub const CONVERSION_PLACEHOLDERS: &[&str] = &["checkpoint", "output"];
/// In Split Mode `config` entries (28): how many Devices.
pub const SPLIT_CONFIG_PLACEHOLDERS: &[&str] = &["device_count"];
/// In a Build's `env` values: the launch ones plus the Devices' indices
/// inside the container, Primary Device first (10).
pub const BUILD_ENV_PLACEHOLDERS: &[&str] = &[
    "model",
    "model_dir",
    "models_dir",
    "name",
    "port",
    "device_indices",
];
/// In setting `args`/`args_off` and enum option `args`.
pub const SETTING_PLACEHOLDERS: &[&str] = &["value"];
/// In Speculative Method `drafter_args` (`args` take none).
pub const DRAFTER_PLACEHOLDERS: &[&str] = &["drafter", "drafter_dir"];
/// In Split Mode `args`.
pub const SPLIT_PLACEHOLDERS: &[&str] = &["proportions", "device_names", "count"];
/// In a Build's `device_name`.
pub const DEVICE_NAME_PLACEHOLDERS: &[&str] = &["index"];
/// In `vision.args`.
pub const VISION_PLACEHOLDERS: &[&str] = &["vision_projector"];

/// One reason a manifest is invalid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// Dotted path to the offending value, e.g. `settings.ctx.default`.
    /// Empty when the problem is the file as a whole (e.g. a TOML syntax
    /// error, whose message carries the line and column).
    pub path: String,
    pub message: String,
}

impl Problem {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// Check every rule; an empty result means the manifest is valid.
/// `file_stem` is the manifest's file name without `.toml`.
pub fn validate(m: &EngineManifest, file_stem: &str) -> Vec<Problem> {
    let mut v = Validator::default();
    v.top(m, file_stem);
    v.builds(m);
    v.launch(&m.launch);
    v.settings(&m.settings);
    v.conflicts(m);
    v.speculative(m);
    v.multi_device(m);
    v.offload_and_vision(m);
    v.models(&m.models);
    v.sources(m);
    v.paired_models(m);
    v.model_searches(m);
    v.footprint(m);
    v.config_needs_file(m);
    v.conversion(m);
    v.upstream_check(m);
    v.problems
}

#[derive(Default)]
struct Validator {
    problems: Vec<Problem>,
}

impl Validator {
    fn err(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.problems.push(Problem::new(path, message));
    }

    fn non_empty(&mut self, path: &str, value: &str) {
        if value.trim().is_empty() {
            self.err(path, "must not be empty");
        }
    }

    fn id(&mut self, path: &str, id: &str) {
        if !is_id(id) {
            self.err(
                path,
                format!(
                    "`{id}` is not a valid id (lowercase letters, digits, `-`, `_`, `.`; starting with a letter or digit)"
                ),
            );
        }
    }

    /// Ids in a list must be valid and unique.
    fn ids<'a>(&mut self, section: &str, ids: impl IntoIterator<Item = &'a str>) {
        let mut seen = BTreeSet::<&str>::new();
        for id in ids {
            self.id(&format!("{section}.{id}.id"), id);
            if !seen.insert(id) {
                self.err(format!("{section}.{id}.id"), format!("duplicate id `{id}`"));
            }
        }
    }

    fn placeholders<'a>(
        &mut self,
        path: &str,
        templates: impl IntoIterator<Item = &'a String>,
        allowed: &[&str],
    ) {
        for t in templates {
            match placeholders_in(t) {
                Ok(names) => {
                    for n in names {
                        if !allowed.contains(&n.as_str()) {
                            let allowed = if allowed.is_empty() {
                                "none are allowed here".to_owned()
                            } else {
                                format!(
                                    "allowed: {}",
                                    allowed
                                        .iter()
                                        .map(|a| format!("{{{a}}}"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            };
                            self.err(path, format!("unknown placeholder `{{{n}}}` ({allowed})"));
                        }
                    }
                }
                Err(e) => self.err(path, format!("`{t}`: {e}")),
            }
        }
    }

    fn require_placeholder(&mut self, path: &str, templates: &[String], name: &str) {
        let found = templates
            .iter()
            .any(|t| placeholders_in(t).is_ok_and(|ns| ns.iter().any(|n| n == name)));
        if !found {
            self.err(path, format!("must use the `{{{name}}}` placeholder"));
        }
    }

    fn top(&mut self, m: &EngineManifest, file_stem: &str) {
        if m.schema_version != SCHEMA_VERSION {
            self.err(
                "schema_version",
                format!(
                    "schema version {} is not supported (this Dalinar reads version {SCHEMA_VERSION})",
                    m.schema_version
                ),
            );
        }
        let e = &m.engine;
        self.id("engine.id", &e.id);
        if e.id != file_stem {
            self.err(
                "engine.id",
                format!(
                    "the manifest for `{}` must be named `{}.toml`, not `{file_stem}.toml`",
                    e.id, e.id
                ),
            );
        }
        self.non_empty("engine.name", &e.name);
        self.non_empty("engine.description", &e.description);
        if !is_http_url(&e.homepage) {
            self.err("engine.homepage", "must be an http(s) URL");
        }
        if let Some(h) = &m.hook
            && !CODE_HOOKS.contains(&h.as_str())
        {
            self.err(
                "hook",
                format!("unknown code hook `{h}` (this Dalinar has no code hooks)"),
            );
        }
    }

    fn builds(&mut self, m: &EngineManifest) {
        if m.builds.is_empty() {
            self.err("builds", "an Engine needs at least one Build");
        }
        self.ids("builds", m.builds.iter().map(|b| b.id.as_str()));
        for b in &m.builds {
            let p = format!("builds.{}", b.id);
            self.non_empty(&format!("{p}.name"), &b.name);
            let ver = b.version.trim();
            if ver.is_empty() || ver.eq_ignore_ascii_case("latest") {
                self.err(
                    format!("{p}.version"),
                    "must be a pinned upstream version, not empty or `latest`",
                );
            }
            self.architectures(&format!("{p}.gpu_architectures"), &b.gpu_architectures);
            if b.device_counts.contains(&0) {
                self.err(
                    format!("{p}.device_counts"),
                    "each count must be at least 1 Device",
                );
            }
            for (k, val) in &b.env {
                if k.is_empty() || k.contains(['=', ' ']) {
                    self.err(format!("{p}.env.{k}"), "is not a valid variable name");
                }
                self.placeholders(&format!("{p}.env.{k}"), [val], BUILD_ENV_PLACEHOLDERS);
            }
            if let Some(name) = &b.device_name {
                self.placeholders(
                    &format!("{p}.device_name"),
                    [name],
                    DEVICE_NAME_PLACEHOLDERS,
                );
                self.require_placeholder(
                    &format!("{p}.device_name"),
                    std::slice::from_ref(name),
                    "index",
                );
            }
            match (&b.image, &b.install) {
                (Some(img), None) => self.image(&format!("{p}.image"), img),
                (None, Some(inst)) => {
                    self.image(&format!("{p}.install.base_image"), &inst.base_image);
                    self.install_steps(&format!("{p}.install.steps"), &inst.steps);
                    if m.launch.entrypoint.is_none() {
                        self.err(
                            "launch.entrypoint",
                            format!(
                                "Build `{}` installs onto a generic base image, so the launch needs an entrypoint",
                                b.id
                            ),
                        );
                    }
                }
                _ => self.err(
                    p,
                    "a Build needs exactly one of `image` (an upstream image) or `install` (upstream install steps)",
                ),
            }
        }
    }

    /// `config` entries anywhere need a `launch.config_file` to go into.
    fn config_needs_file(&mut self, m: &EngineManifest) {
        if m.launch.config_file.is_some() {
            return;
        }
        let mut paths: Vec<String> = Vec::new();
        for s in &m.settings {
            if !s.config.is_empty() || !s.config_off.is_empty() {
                paths.push(format!("settings.{}.config", s.id));
            }
            for o in &s.options {
                if o.config.is_some() {
                    paths.push(format!("settings.{}.options.{}.config", s.id, o.value));
                }
            }
        }
        for sm in &m.speculative_methods {
            if !sm.config.is_empty() {
                paths.push(format!("speculative_methods.{}.config", sm.id));
            }
        }
        if !m.speculative_off.config.is_empty() {
            paths.push("speculative_off.config".into());
        }
        for sp in &m.multi_device.split_modes {
            if !sp.config.is_empty() {
                paths.push(format!("multi_device.split_modes.{}.config", sp.id));
            }
        }
        for p in paths {
            self.err(p, "config entries need a `launch.config_file`");
        }
    }

    fn architectures(&mut self, path: &str, archs: &[String]) {
        if archs.is_empty() {
            self.err(path, "list the GPU architectures (e.g. `gfx1200`) or `any`");
        }
        let any = archs.iter().any(|a| a == "any");
        if any && archs.len() > 1 {
            self.err(path, "`any` must be the only entry");
        }
        for a in archs.iter().filter(|a| *a != "any") {
            let ok = a.strip_prefix("gfx").is_some_and(|r| {
                // `gfx1201`, or an LLVM generic target such as `gfx11-generic`
                // / `gfx10-3-generic` (what an image's own label may list).
                match r.strip_suffix("-generic") {
                    Some(g) => {
                        !g.is_empty()
                            && g.split('-')
                                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                    }
                    None => !r.is_empty() && r.chars().all(|c| c.is_ascii_hexdigit()),
                }
            });
            if !ok || a.chars().any(|c| c.is_ascii_uppercase()) {
                self.err(
                    path,
                    format!("`{a}` is not a GPU architecture like `gfx1200`"),
                );
            }
        }
    }

    fn image(&mut self, path: &str, img: &ImageRef) {
        let r = img.reference.trim();
        let (name, has_digest) = match r.split_once('@') {
            Some((n, _)) => (n, true),
            None => (r, false),
        };
        // The tag is after the last `:` that comes after the last `/`
        // (a registry may carry a port: `host:5000/repo:tag`).
        let last_seg = name.rsplit('/').next().unwrap_or(name);
        let tag = last_seg.split_once(':').map(|(_, t)| t);
        if r.is_empty() || r.contains(char::is_whitespace) {
            self.err(format!("{path}.reference"), "must be an image reference");
        } else if tag.is_none() && !has_digest {
            self.err(
                format!("{path}.reference"),
                format!("`{r}` has no tag; pin an upstream version tag"),
            );
        } else if tag == Some("latest") {
            self.err(
                format!("{path}.reference"),
                format!("`{r}` uses the moving `latest` tag; pin an upstream version tag"),
            );
        }
        if let Some(d) = &img.digest
            && !d.strip_prefix("sha256:").is_some_and(is_sha256_hex)
        {
            self.err(
                format!("{path}.digest"),
                "must be `sha256:` and 64 hex digits",
            );
        }
    }

    fn install_steps(&mut self, path: &str, steps: &[InstallStep]) {
        if steps.is_empty() {
            self.err(path, "needs at least one step");
        }
        for (i, s) in steps.iter().enumerate() {
            let p = format!("{path}[{i}]");
            match s {
                InstallStep::Download {
                    url,
                    sha256,
                    extract_to,
                } => {
                    if !url.starts_with("https://") {
                        self.err(format!("{p}.url"), "must be an https URL");
                    }
                    if !is_sha256_hex(sha256) {
                        self.err(format!("{p}.sha256"), "must be 64 hex digits");
                    }
                    if !extract_to.starts_with('/') {
                        self.err(format!("{p}.extract_to"), "must be an absolute path");
                    }
                }
                InstallStep::Run { command } => {
                    if command.is_empty() || command[0].trim().is_empty() {
                        self.err(format!("{p}.command"), "must not be empty");
                    }
                }
            }
        }
    }

    fn launch(&mut self, l: &Launch) {
        if l.port == 0 {
            self.err("launch.port", "must be the port the Engine listens on");
        }
        self.placeholders("launch.args", &l.args, LAUNCH_PLACEHOLDERS);
        match &l.config_file {
            Some(c) => {
                if !c.path.starts_with('/') {
                    self.err("launch.config_file.path", "must be an absolute path");
                }
                let base = templates_in_map(&c.base);
                self.placeholders("launch.config_file.base", &base, LAUNCH_PLACEHOLDERS);
                if base.iter().any(|t| t.contains("{config_file}")) {
                    self.err(
                        "launch.config_file.base",
                        "`{config_file}` is the file itself",
                    );
                }
            }
            None => {
                if l.args.iter().any(|a| a.contains("{config_file}")) {
                    self.err(
                        "launch.args",
                        "`{config_file}` needs a `launch.config_file`",
                    );
                }
            }
        }
        if let Some(ep) = &l.entrypoint {
            if ep.is_empty() {
                self.err("launch.entrypoint", "must not be empty");
            }
            self.placeholders("launch.entrypoint", ep, LAUNCH_PLACEHOLDERS);
        }
        for (k, val) in &l.env {
            if k.is_empty() || k.contains(['=', ' ']) {
                self.err(format!("launch.env.{k}"), "is not a valid variable name");
            }
            self.placeholders(&format!("launch.env.{k}"), [val], LAUNCH_PLACEHOLDERS);
        }
        let h = &l.health;
        if !h.path.starts_with('/') {
            self.err("launch.health.path", "must start with `/`");
        }
        if !(100..=599).contains(&h.expect_status) {
            self.err("launch.health.expect_status", "must be an HTTP status");
        }
        if h.interval_ms == 0 {
            self.err("launch.health.interval_ms", "must be positive");
        }
        if let Some(m) = &l.metrics {
            if !m.path.starts_with('/') {
                self.err("launch.metrics.path", "must start with `/`");
            }
            for (field, name) in [
                ("launch.metrics.tokens_per_second", &m.tokens_per_second),
                (
                    "launch.metrics.encode_tokens_per_second",
                    &m.encode_tokens_per_second,
                ),
                (
                    "launch.metrics.generated_tokens_counter",
                    &m.generated_tokens_counter,
                ),
                ("launch.metrics.active_requests", &m.active_requests),
            ] {
                if let Some(n) = name
                    && (n.is_empty()
                        || !n
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.')))
                {
                    self.err(
                        field,
                        "must be a metric name: letters, digits, `:`, `_` and `.` only",
                    );
                }
            }
        }
        if h.startup_timeout_s == 0 {
            self.err("launch.health.startup_timeout_s", "must be positive");
        }
        if let Some(var) = &l.api_key_env
            && (var.is_empty() || !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            self.err("launch.api_key_env", "is not a valid variable name");
        }
        if let Some(dir) = &l.container.state_dir
            && (!dir.starts_with('/') || dir == "/" || dir.starts_with("/models"))
        {
            self.err(
                "launch.container.state_dir",
                "must be an absolute folder of its own (not `/` or the Model Library)",
            );
        }
        for path in &l.container.reserve_library_subpaths {
            let rel = path.strip_prefix("/models/");
            if rel.is_none_or(str::is_empty) || path.contains("..") {
                self.err(
                    "launch.container.reserve_library_subpaths",
                    "each entry must be `/models/<relative subpath>`, not `/models` itself",
                );
            }
        }
        for (field, markers) in [
            ("vram_oom_markers", &l.vram_oom_markers),
            ("error_markers", &l.error_markers),
        ] {
            for (i, m) in markers.iter().enumerate() {
                if m.fragments().is_empty() || m.fragments().iter().any(|f| f.trim().is_empty()) {
                    self.err(
                        format!("launch.{field}[{i}]"),
                        "must be log text (or a list of log texts), none of it empty",
                    );
                }
            }
        }
    }

    fn settings(&mut self, settings: &[Setting]) {
        self.ids("settings", settings.iter().map(|s| s.id.as_str()));
        for s in settings {
            self.setting(s);
            if s.default_from_model.is_some() && s.kind != SettingType::Enum {
                self.err(
                    format!("settings.{}.default_from_model", s.id),
                    "only an enum setting can take its value from the Model",
                );
            }
            if s.default_from_model == Some(crate::catalog::manifest::FromModel::Family)
                && !s
                    .options
                    .iter()
                    .any(|o| !o.model_families.is_empty() || !o.model_architectures.is_empty())
            {
                self.err(
                    format!("settings.{}.default_from_model", s.id),
                    "`family` needs options with `model_families` or `model_architectures`",
                );
            }
        }
        for s in settings {
            if let Some(a) = &s.applies_to {
                self.applies_to(&format!("settings.{}.applies_to", s.id), a, &s.id, settings);
                if s.role == Some(SettingRole::ContextLength) {
                    self.err(
                        format!("settings.{}.applies_to", s.id),
                        "the context length always applies",
                    );
                }
            }
            for o in &s.options {
                if let Some(a) = &o.applies_to {
                    let p = format!("settings.{}.options.{}.applies_to", s.id, o.value);
                    self.applies_to(&p, a, &s.id, settings);
                }
            }
            if s.engine_decides && s.role == Some(SettingRole::ContextLength) {
                self.err(
                    format!("settings.{}.engine_decides", s.id),
                    "the context length is always sent (the Profile names it)",
                );
            }
            self.value_ranges(&format!("settings.{}", s.id), s, settings);
        }
        let ctx: Vec<&Setting> = settings
            .iter()
            .filter(|s| s.role == Some(SettingRole::ContextLength))
            .collect();
        match ctx.as_slice() {
            [] => self.err(
                "settings",
                "one setting must have `role = \"context_length\"` (context length is always a basic setting)",
            ),
            [s] => {
                if s.kind != SettingType::Integer {
                    self.err(format!("settings.{}.type", s.id), "context length must be an integer");
                }
                if s.tier != Tier::Basic {
                    self.err(format!("settings.{}.tier", s.id), "context length is always basic");
                }
            }
            _ => self.err("settings", "only one setting can have `role = \"context_length\"`"),
        }
    }

    /// The setting conflicts (38): each side names a setting, a speculative
    /// method, (EC-08) one of the Engine's Split Modes (`kind = "split_mode"`)
    /// or (EC-08 batch 2a) an attribute of the Model's own record
    /// (`kind = "model"`, with `attr` and `values`); a setting side names
    /// the values that trigger it.
    fn conflicts(&mut self, m: &EngineManifest) {
        for (i, c) in m.conflicts.iter().enumerate() {
            let p = format!("conflicts[{i}]");
            self.non_empty(&format!("{p}.reason"), &c.reason);
            self.conflict_side(&format!("{p}.a"), &c.a, m);
            self.conflict_side(&format!("{p}.b"), &c.b, m);
        }
    }

    fn conflict_side(&mut self, path: &str, side: &ConflictSide, m: &EngineManifest) {
        if side.kind.as_deref() == Some("model") {
            self.conflict_model_side(path, side, m);
            return;
        }
        self.non_empty(&format!("{path}.id"), &side.id);
        match &side.kind {
            Some(k) if k == "split_mode" => {
                // EC-08: a Split Mode side names one of the Engine's
                // `multi_device.split_modes` and has no values.
                if !side.values.is_empty() {
                    self.err(
                        format!("{path}.values"),
                        "a Split Mode has no values (the launch runs it, or not)"
                    );
                }
                if !m.multi_device.split_modes.iter().any(|s| s.id == side.id) {
                    let modes: Vec<String> = m
                        .multi_device
                        .split_modes
                        .iter()
                        .map(|s| s.id.clone())
                        .collect();
                    let listed =
                        if modes.is_empty() {
                            "none".to_owned()
                        } else {
                            format!("one of: {}", modes.join(", "))
                        };
                    self.err(
                        format!("{path}.id"),
                        format!(
                            "no Split Mode `{}` in `multi_device.split_modes` (this Engine has {})",
                            side.id,
                            listed
                        ),
                    );
                }
            }
            Some(k) => self.err(
                format!("{path}.kind"),
                format!(
                    "unknown side kind `{k}` (only `split_mode` or `model`; omit it for a setting or a speculative method)"
                ),
            ),
            None => {}
        }
        if let Some(a) = &side.attr {
            self.err(
                format!("{path}.attr"),
                format!("`{a}` needs `kind = \"model\"` (a setting or method side names its id)"),
            );
        }
        if side.kind.is_some() {
            return;
        }
        let setting = m.settings.iter().find(|s| s.id == side.id);
        let method = m.speculative_methods.iter().find(|s| s.id == side.id);
        match (setting, method) {
            (Some(s), _) => self.conflict_setting_side(path, side, s),
            (None, Some(_)) => {
                if !side.values.is_empty() {
                    self.err(
                        format!("{path}.values"),
                        "a method has no values (it is on or off)",
                    );
                }
            }
            (None, None) => {
                self.err(
                    format!("{path}.id"),
                    format!("no setting or speculative method `{}`", side.id),
                );
            }
        }
    }

    /// A Model-predicate side (EC-08 batch 2a): it names no id, `attr` is
    /// the Model's own attribute (`architecture` / `quantization`), and
    /// `values` are the values of it the Engine refuses next to the other
    /// side. Strict: anything that could never be met is a manifest error
    /// naming the path — an unknown attribute, no values, a value that
    /// isn't a plain lowercase name, or (when the Engine lists the
    /// architectures it accepts) an architecture none of its Models has.
    fn conflict_model_side(&mut self, path: &str, side: &ConflictSide, m: &EngineManifest) {
        if !side.id.is_empty() {
            self.err(
                format!("{path}.id"),
                format!(
                    "a Model-predicate side names no id (`{}`): its attribute goes in `attr`",
                    side.id
                ),
            );
        }
        let attr = match &side.attr {
            None => {
                self.err(
                    format!("{path}.attr"),
                    "a Model-predicate side needs `attr` (`architecture` or `quantization`)",
                );
                return;
            }
            Some(a) if a == "architecture" || a == "quantization" => a.as_str(),
            Some(a) => {
                self.err(
                    format!("{path}.attr"),
                    format!(
                        "unknown Model attribute `{a}` (only `architecture` or `quantization`)"
                    ),
                );
                return;
            }
        };
        let values_path = format!("{path}.values");
        if side.values.is_empty() {
            self.err(
                &values_path,
                format!("needs the `{attr}` values that trigger the conflict"),
            );
            return;
        }
        let mut seen = BTreeSet::new();
        for v in &side.values {
            if !seen.insert(v.as_str()) {
                self.err(&values_path, format!("`{v}` is repeated"));
                continue;
            }
            if !is_id(v) {
                self.err(
                    &values_path,
                    format!(
                        "`{v}` is not a `{attr}` value name (lowercase letters, digits, `-`, `_`, `.`)"
                    ),
                );
                continue;
            }
            // An architecture this Engine never accepts can never be met:
            // such a Model is already refused before any setting is judged.
            if attr == "architecture"
                && !m.models.architectures.is_empty()
                && !m
                    .models
                    .architectures
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(v))
            {
                self.err(
                    &values_path,
                    format!(
                        "`{v}` is not one of the architectures this Engine accepts (`{}`), so no Model it runs can ever match this side",
                        m.models.architectures.join(", ")
                    ),
                );
            }
        }
    }

    fn conflict_setting_side(&mut self, path: &str, side: &ConflictSide, s: &Setting) {
        let values_path = format!("{path}.values");
        if side.values.is_empty() {
            self.err(&values_path, "needs at least one value");
            return;
        }
        let mut seen = BTreeSet::new();
        for v in &side.values {
            if !seen.insert(v.as_str()) {
                self.err(&values_path, format!("`{v}` is repeated"));
                continue;
            }
            match s.kind {
                SettingType::Toggle => {
                    if v != "true" && v != "false" {
                        self.err(
                            &values_path,
                            format!("`{v}` is not a toggle value (true or false)"),
                        );
                    }
                }
                SettingType::Enum => {
                    if !s.options.iter().any(|o| &o.value == v) {
                        self.err(
                            &values_path,
                            format!("`{v}` is not an option of `{}`", s.id),
                        );
                    }
                }
                SettingType::Integer | SettingType::Float => {
                    if v.parse::<f64>().is_err() {
                        self.err(
                            &values_path,
                            format!("`{v}` is not a number for `{}`", s.id),
                        );
                    }
                }
            }
        }
    }

    /// An `applies_to` (38) at `path`, on something of setting `own` (or
    /// not of a setting: `own` empty): another enum setting, not scoped
    /// itself, and some of its option values, each once.
    fn applies_to(&mut self, path: &str, a: &AppliesTo, own: &str, settings: &[Setting]) {
        let setting_path = format!("{path}.setting");
        let values_path = format!("{path}.values");
        if a.setting == own {
            self.err(setting_path, "can't depend on the setting itself");
            return;
        }
        let Some(on) = settings.iter().find(|s| s.id == a.setting) else {
            self.err(setting_path, format!("there is no setting `{}`", a.setting));
            return;
        };
        if on.kind != SettingType::Enum {
            self.err(
                &setting_path,
                format!("`{}` must be an enum setting", a.setting),
            );
        }
        if on.applies_to.is_some() {
            self.err(
                &setting_path,
                format!(
                    "`{}` is scoped itself; scope on an unscoped setting",
                    a.setting
                ),
            );
        }
        if a.values.is_empty() {
            self.err(&values_path, "needs at least one value");
        }
        let mut seen = BTreeSet::new();
        for v in &a.values {
            if !seen.insert(v.as_str()) {
                self.err(&values_path, format!("`{v}` is repeated"));
            } else if on.kind == SettingType::Enum && !on.options.iter().any(|o| &o.value == v) {
                self.err(
                    &values_path,
                    format!("`{v}` is not an option of `{}`", a.setting),
                );
            }
        }
    }

    /// (45) A numeric setting's per-Family `ranges` overrides: the
    /// scoping of every entry goes by exactly the [`applies_to`] rules
    /// (38's mechanism, reused), and the bounds must be a well-formed
    /// narrowing of the setting's own range — both required, of the
    /// setting's kind, not inverted, inside `min`..`max` (never wider).
    /// Anything malformed is an error naming the manifest path.
    fn value_ranges(&mut self, p: &str, s: &Setting, settings: &[Setting]) {
        if s.ranges.is_empty() {
            return;
        }
        if !matches!(s.kind, SettingType::Integer | SettingType::Float) {
            self.err(
                format!("{p}.ranges"),
                "only integer and float settings have ranges",
            );
        }
        if s.role == Some(SettingRole::ContextLength) {
            self.err(
                format!("{p}.ranges"),
                "the context length is always sent whole: no per-Family ranges on it",
            );
        }
        let integer = s.kind == SettingType::Integer;
        let lo = s.min.as_ref().and_then(|x| x.as_f64());
        let hi = s.max.as_ref().and_then(|x| x.as_f64());
        for (i, r) in s.ranges.iter().enumerate() {
            let rp = format!("{p}.ranges[{i}]");
            self.applies_to(&format!("{rp}.applies_to"), &r.applies_to, &s.id, settings);
            let (rlo, rhi) = (r.min.as_f64(), r.max.as_f64());
            if integer && !(r.min.is_i64() || r.min.is_u64()) {
                self.err(
                    format!("{rp}.min"),
                    "must be an integer (the setting is an integer)",
                );
            }
            if integer && !(r.max.is_i64() || r.max.is_u64()) {
                self.err(
                    format!("{rp}.max"),
                    "must be an integer (the setting is an integer)",
                );
            }
            if let (Some(a), Some(b)) = (rlo, rhi)
                && a > b
            {
                self.err(format!("{rp}.min"), "must not be greater than max");
            }
            if let (Some(a), Some(b), Some(c), Some(d)) = (lo, hi, rlo, rhi)
                && (c < a || d > b)
            {
                self.err(
                    rp,
                    format!(
                        "{}..{} is outside the setting's own range {a}..{b} (a range override may only narrow it)",
                        r.min,
                        r.max,
                    ),
                );
            }
        }
    }

    fn setting(&mut self, s: &Setting) {
        let p = format!("settings.{}", s.id);
        self.non_empty(&format!("{p}.name"), &s.name);
        self.non_empty(&format!("{p}.description"), &s.description);
        // (EC-09) `{file}` renders only for an enum option that declares
        // `file` — in the setting's args (for the options that use them)
        // and in the options' own.
        let setting_args_allowed: &[&str] = if s.kind == SettingType::Enum {
            &["value", "file"]
        } else {
            SETTING_PLACEHOLDERS
        };
        self.placeholders(&format!("{p}.args"), &s.args, setting_args_allowed);
        self.placeholders(&format!("{p}.args_off"), &s.args_off, SETTING_PLACEHOLDERS);
        let setting_config = [LAUNCH_PLACEHOLDERS, SETTING_PLACEHOLDERS].concat();
        self.placeholders(
            &format!("{p}.config"),
            &templates_in(&s.config),
            &setting_config,
        );
        self.placeholders(
            &format!("{p}.config_off"),
            &templates_in(&s.config_off),
            &setting_config,
        );
        if s.kind != SettingType::Toggle && !s.config_off.is_empty() {
            self.err(format!("{p}.config_off"), "only toggles have config_off");
        }
        let numeric = matches!(s.kind, SettingType::Integer | SettingType::Float);
        if !numeric && (s.min.is_some() || s.max.is_some() || s.step.is_some()) {
            self.err(&p, "only integer and float settings have min, max and step");
        }
        if s.kind != SettingType::Enum && !s.options.is_empty() {
            self.err(format!("{p}.options"), "only enum settings have options");
        }
        if s.kind != SettingType::Toggle && !s.args_off.is_empty() {
            self.err(format!("{p}.args_off"), "only toggles have args_off");
        }
        match s.kind {
            SettingType::Toggle => {
                if !s.default.is_boolean() {
                    self.err(
                        format!("{p}.default"),
                        "a toggle's default must be true or false",
                    );
                }
                if s.args.is_empty()
                    && s.args_off.is_empty()
                    && s.config.is_empty()
                    && s.config_off.is_empty()
                {
                    self.err(format!("{p}.args"), "a toggle needs args (on) or args_off");
                }
            }
            SettingType::Enum => self.enum_setting(&p, s),
            SettingType::Integer | SettingType::Float => self.numeric_setting(&p, s),
        }
    }

    fn enum_setting(&mut self, p: &str, s: &Setting) {
        if s.options.is_empty() {
            self.err(format!("{p}.options"), "an enum setting needs options");
        }
        let mut seen = BTreeSet::new();
        for o in &s.options {
            if o.value.is_empty() || !seen.insert(o.value.as_str()) {
                self.err(
                    format!("{p}.options"),
                    format!("option value `{}` is empty or repeated", o.value),
                );
            }
            self.non_empty(&format!("{p}.options.{}.label", o.value), &o.label);
            let op = format!("{p}.options.{}", o.value);
            if let Some(a) = &o.args {
                // (EC-09) `{file}` is allowed here: the option may load a
                // file of the Model's directory (checked below).
                self.placeholders(&format!("{op}.args"), a, &["value", "file"]);
            }
            if let Some(c) = &o.config {
                self.placeholders(
                    &format!("{op}.config"),
                    &templates_in(c),
                    &[LAUNCH_PLACEHOLDERS, SETTING_PLACEHOLDERS].concat(),
                );
            }
            // (EC-09) The file an option loads: a path inside the Model's
            // directory, and it must be exactly what the args that render
            // for the option use — its own `args`, else the setting's.
            let file_path = format!("{op}.file");
            // A Model file path is inside the Model's directory: relative,
            // no `..`.
            let file_ok = |f: &str| {
                !f.is_empty() && !f.starts_with('/') && !f.split('/').any(|seg| seg == "..")
            };
            if let Some(f) = &o.file
                && !file_ok(f)
            {
                self.err(
                    &file_path,
                    "must be a path inside the Model's directory (relative, no `..`)",
                );
            }
            let rendered = o.args.as_deref().unwrap_or(&s.args);
            let uses_file = rendered.iter().any(|t| t.contains("{file}"));
            match (o.file.is_some(), uses_file) {
                (true, false) => self.err(
                    &file_path,
                    "declares a file the option's rendered args never use (`{file}`)",
                ),
                (false, true) => self.err(
                    &file_path,
                    "the option's rendered args use `{file}` but it declares no `file`",
                ),
                _ => {}
            }
        }
        match s.default.as_str() {
            Some(d) if seen.contains(d) => {}
            _ => self.err(format!("{p}.default"), "must be one of the option values"),
        }
        if s.args.is_empty()
            && s.config.is_empty()
            && s.options
                .iter()
                .all(|o| o.args.is_none() && o.config.is_none())
        {
            self.err(
                format!("{p}.args"),
                "an enum needs args, or args on its options",
            );
        }
    }

    fn numeric_setting(&mut self, p: &str, s: &Setting) {
        let integer = s.kind == SettingType::Integer;
        let num = |n: &serde_json::Number| -> Option<f64> {
            if integer && !(n.is_i64() || n.is_u64()) {
                None
            } else {
                n.as_f64()
            }
        };
        let kind = if integer { "an integer" } else { "a number" };
        let (min, max) = match (&s.min, &s.max) {
            (Some(a), Some(b)) => (num(a), num(b)),
            _ => {
                self.err(
                    p,
                    format!(
                        "{} settings need min and max",
                        if integer { "integer" } else { "float" }
                    ),
                );
                (None, None)
            }
        };
        if s.min.is_some() && min.is_none() {
            self.err(format!("{p}.min"), format!("must be {kind}"));
        }
        if s.max.is_some() && max.is_none() {
            self.err(format!("{p}.max"), format!("must be {kind}"));
        }
        if let (Some(lo), Some(hi)) = (min, max)
            && lo > hi
        {
            self.err(format!("{p}.min"), "must not be greater than max");
        }
        if let Some(st) = &s.step
            && num(st).is_none_or(|x| x <= 0.0)
        {
            self.err(
                format!("{p}.step"),
                format!("must be {kind} greater than 0"),
            );
        }
        match s.default.as_number().and_then(num) {
            None => self.err(format!("{p}.default"), format!("must be {kind}")),
            Some(d) => {
                if let (Some(lo), Some(hi)) = (min, max)
                    && !(lo..=hi).contains(&d)
                {
                    self.err(
                        format!("{p}.default"),
                        format!("{d} is outside the range {lo}..={hi}"),
                    );
                }
            }
        }
        let mut uses = s.args.clone();
        uses.extend(templates_in(&s.config));
        self.require_placeholder(&format!("{p}.args"), &uses, "value");
    }

    fn speculative(&mut self, manifest: &EngineManifest) {
        let methods = &manifest.speculative_methods;
        self.ids("speculative_methods", methods.iter().map(|m| m.id.as_str()));
        for m in methods {
            let p = format!("speculative_methods.{}", m.id);
            self.non_empty(&format!("{p}.name"), &m.name);
            self.family_limit(&p, &m.model_families, &m.model_architectures);
            if let Some(a) = &m.applies_to {
                self.applies_to(&format!("{p}.applies_to"), a, "", &manifest.settings);
            }
            let source = m.drafter_source();
            // A Drafter kind may get its drafter from the Model or the
            // Engine instead of a separate Drafter; n-gram has none. MTP
            // usually folds its head into the main checkpoint (`built_in`)
            // or has the Engine fetch/derive it (`engine`), but Mallard's
            // MTP head ships as its own separate GGUF file next to the
            // main checkpoint (ticket mallard-05) — a real case the kind's
            // own default doesn't cover, so `separate` is allowed here too
            // when a manifest explicitly overrides `drafter` to say so.
            let allowed: &[DrafterSource] = match m.kind {
                SpeculativeKind::Ngram => &[DrafterSource::None],
                SpeculativeKind::Mtp => &[
                    DrafterSource::BuiltIn,
                    DrafterSource::Engine,
                    DrafterSource::Separate,
                ],
                _ => &[
                    DrafterSource::Separate,
                    DrafterSource::BuiltIn,
                    DrafterSource::Engine,
                ],
            };
            if !allowed.contains(&source) {
                self.err(
                    format!("{p}.drafter"),
                    format!(
                        "a `{}` method's drafter can't be `{}`",
                        m.kind.as_str(),
                        drafter_source_name(source)
                    ),
                );
            } else if m.needs_drafter != (source == DrafterSource::Separate) {
                let says = if source == DrafterSource::Separate {
                    "needs"
                } else {
                    "needs no"
                };
                let what = match m.drafter {
                    Some(_) => format!("with `drafter = \"{}\"`", drafter_source_name(source)),
                    None => format!("a `{}` method", m.kind.as_str()),
                };
                self.err(
                    format!("{p}.needs_drafter"),
                    format!("{what} {says} Drafter"),
                );
            }
            self.placeholders(
                &format!("{p}.config"),
                &templates_in(&m.config),
                LAUNCH_PLACEHOLDERS,
            );
            if m.args.is_empty() && m.env.is_empty() && m.config.is_empty() {
                self.err(format!("{p}.args"), "must say how the method is turned on");
            }
            self.placeholders(&format!("{p}.args"), &m.args, &[]);
            self.placeholders(
                &format!("{p}.drafter_args"),
                &m.drafter_args,
                DRAFTER_PLACEHOLDERS,
            );
            let env: Vec<String> = m.env.values().cloned().collect();
            let env_allowed: &[&str] = if m.needs_drafter {
                DRAFTER_PLACEHOLDERS
            } else {
                &[]
            };
            self.placeholders(&format!("{p}.env"), &env, env_allowed);
            if m.needs_drafter {
                // `{drafter}` (its first file) or `{drafter_dir}` (its
                // folder, for an Engine that loads a Drafter by folder).
                let says_drafter = |t: &String| {
                    placeholders_in(t)
                        .is_ok_and(|ns| ns.iter().any(|n| n == "drafter" || n == "drafter_dir"))
                };
                let in_env = env.iter().any(says_drafter);
                if !in_env && !m.drafter_args.iter().any(says_drafter) {
                    self.err(
                        format!("{p}.drafter_args"),
                        "must use the `{drafter}` or `{drafter_dir}` placeholder",
                    );
                }
            } else if !m.drafter_args.is_empty() {
                self.err(
                    format!("{p}.drafter_args"),
                    "only methods that need a Drafter have drafter_args",
                );
            }
            self.build_refs(&format!("{p}.builds"), &m.builds, manifest);
        }
        let off = &manifest.speculative_off;
        self.placeholders("speculative_off.args", &off.args, &[]);
        let env: Vec<String> = off.env.values().cloned().collect();
        self.placeholders("speculative_off.env", &env, &[]);
        self.placeholders(
            "speculative_off.config",
            &templates_in(&off.config),
            LAUNCH_PLACEHOLDERS,
        );
    }

    fn multi_device(&mut self, m: &EngineManifest) {
        let md = &m.multi_device;
        if md.supported && md.split_modes.is_empty() {
            self.err(
                "multi_device.split_modes",
                "an Engine that supports multiple Devices needs at least one Split Mode",
            );
        }
        if !md.supported && !md.split_modes.is_empty() {
            self.err(
                "multi_device.split_modes",
                "Split Modes need `supported = true`",
            );
        }
        self.ids(
            "multi_device.split_modes",
            md.split_modes.iter().map(|s| s.id.as_str()),
        );
        for s in &md.split_modes {
            let p = format!("multi_device.split_modes.{}", s.id);
            self.non_empty(&format!("{p}.name"), &s.name);
            self.placeholders(&format!("{p}.args"), &s.args, SPLIT_PLACEHOLDERS);
            self.placeholders(
                &format!("{p}.config"),
                &templates_in(&s.config),
                &[LAUNCH_PLACEHOLDERS, SPLIT_CONFIG_PLACEHOLDERS].concat(),
            );
            if s.min_devices < 2 {
                self.err(
                    format!("{p}.min_devices"),
                    "a Split Mode spans at least 2 Devices",
                );
            }
            if let Some(max) = s.max_devices
                && max < s.min_devices
            {
                self.err(
                    format!("{p}.max_devices"),
                    "must not be less than min_devices",
                );
            }
            for &c in &s.device_counts {
                if c < s.min_devices || s.max_devices.is_some_and(|max| c > max) {
                    self.err(
                        format!("{p}.device_counts"),
                        format!("{c} is outside min_devices..max_devices"),
                    );
                }
            }
            self.build_refs(&format!("{p}.builds"), &s.builds, m);
            let names_devices = s.args.iter().any(|a| a.contains("{device_names}"));
            for b in m
                .builds
                .iter()
                .filter(|b| s.builds.is_empty() || s.builds.contains(&b.id))
            {
                if names_devices && b.device_name.is_none() {
                    self.err(
                        format!("builds.{}.device_name", b.id),
                        format!(
                            "Split Mode `{}` names the Devices (`{{device_names}}`), so this Build must say how the Engine names one (e.g. `Vulkan{{index}}`)",
                            s.id
                        ),
                    );
                }
            }
        }
    }

    /// A Family limit (41): names and, where given, the architectures those
    /// Families have. Architectures alone limit nothing, since the
    /// architecture only confirms a Family a name already matched.
    fn family_limit(&mut self, path: &str, families: &[String], architectures: &[String]) {
        for f in families {
            self.non_empty(&format!("{path}.model_families"), f);
        }
        for a in architectures {
            self.non_empty(&format!("{path}.model_architectures"), a);
        }
        if families.is_empty() && !architectures.is_empty() {
            self.err(
                format!("{path}.model_architectures"),
                "only means something next to `model_families`",
            );
        }
    }

    fn offload_and_vision(&mut self, m: &EngineManifest) {
        let o = &m.designed_offload;
        if !o.enabled && !(o.model_families.is_empty() && o.model_architectures.is_empty()) {
            self.err(
                "designed_offload.model_families",
                "only allowed with `enabled = true`",
            );
        }
        self.family_limit(
            "designed_offload",
            &o.model_families,
            &o.model_architectures,
        );
        let v = &m.vision;
        self.placeholders("vision.args", &v.args, VISION_PLACEHOLDERS);
        if v.supported {
            self.require_placeholder("vision.args", &v.args, "vision_projector");
        } else if !v.args.is_empty() {
            self.err("vision.args", "only allowed with `supported = true`");
        }
    }

    fn models(&mut self, f: &ModelFormats) {
        if f.formats.is_empty() {
            self.err("models.formats", "list the Model formats the Engine reads");
        }
        let unique: BTreeSet<_> = f.formats.iter().map(|x| format!("{x:?}")).collect();
        if unique.len() != f.formats.len() {
            self.err("models.formats", "formats are repeated");
        }
        for a in &f.architectures {
            self.non_empty("models.architectures", a);
        }
    }

    fn build_refs(&mut self, path: &str, refs: &[String], m: &EngineManifest) {
        for r in refs {
            if !m.builds.iter().any(|b| &b.id == r) {
                self.err(path, format!("no Build `{r}`"));
            }
        }
    }

    /// `whole_repo`: a checkpoint to convert (the whole Hugging Face repo).
    fn location(&mut self, path: &str, loc: &ModelLocation) {
        self.location_of(path, loc, false);
    }

    fn location_of(&mut self, path: &str, loc: &ModelLocation, whole_repo: bool) {
        if whole_repo && !matches!(loc, ModelLocation::Huggingface { .. }) {
            self.err(
                path,
                "a checkpoint to convert must be a Hugging Face repo: Dalinar has to list the checkpoint's files first, which a direct URL gives no way to do",
            );
        }
        match loc {
            ModelLocation::Huggingface {
                repo,
                path: file,
                revision,
                ..
            } => {
                let ok = repo
                    .split_once('/')
                    .is_some_and(|(o, n)| !o.is_empty() && !n.is_empty() && !n.contains('/'));
                if !ok {
                    self.err(format!("{path}.repo"), "must be `owner/name`");
                }
                if !whole_repo {
                    self.non_empty(&format!("{path}.path"), file);
                } else if !file.is_empty() {
                    self.err(
                        format!("{path}.path"),
                        "a checkpoint is the whole repo: leave `path` empty",
                    );
                }
                self.non_empty(&format!("{path}.revision"), revision);
            }
            ModelLocation::Url { url, sha256, .. } => {
                if !url.starts_with("https://") {
                    self.err(format!("{path}.url"), "must be an https URL");
                }
                if let Some(h) = sha256
                    && !is_sha256_hex(h)
                {
                    self.err(format!("{path}.sha256"), "must be 64 hex digits");
                }
            }
        }
        if let Some(name) = loc.save_as()
            && (name.is_empty()
                || name.starts_with('.')
                || name.contains(['/', '\\'])
                || name.chars().any(char::is_control))
        {
            self.err(
                format!("{path}.save_as"),
                "must be a plain file name (no folders, not hidden)",
            );
        }
    }

    /// A `conversion.draft_model`: a checkpoint merged in as the drafter.
    /// Upstream ships those as Hugging Face repos (`radiance.toml`'s DFlash
    /// row).
    fn draft_checkpoint(&mut self, path: &str, loc: &ModelLocation) {
        self.location_of(path, loc, true);
        if !matches!(loc, ModelLocation::Huggingface { .. }) {
            self.err(path, "a drafter checkpoint is a Hugging Face repo");
        }
    }

    /// EC-01: `[sources]` entries: sources are distinct, at most one
    /// default, mirrors are `https://` origins, `name_pattern` names
    /// exactly the `{model}` placeholder, and `self_download_off` templates
    /// may only use launch / Build-env placeholders.
    fn sources(&mut self, m: &EngineManifest) {
        let mut seen = BTreeSet::<String>::new();
        let mut defaults = 0;
        for (i, s) in m.sources.iter().enumerate() {
            let path = format!("sources.{i}");
            if !seen.insert(s.source.as_str().to_string()) {
                self.err(
                    path.clone(),
                    format!("duplicate source `{}`", s.source.as_str()),
                );
            }
            if s.default {
                defaults += 1;
            }
            if let Some(url) = &s.base_url {
                let t = url.trim();
                let ok = t.starts_with("https://")
                    && !t[8..].is_empty()
                    && t[8..].chars().all(|c| !"/?# \t".contains(c));
                if !ok {
                    self.err(
                        format!("{path}.base_url"),
                        format!(
                            "`{url}` must be an `https://` origin with no path, query or fragment"
                        ),
                    );
                }
            }
            if let Some(pattern) = &s.name_pattern {
                if pattern.trim().is_empty() {
                    self.err(format!("{path}.name_pattern"), "must not be empty");
                } else {
                    let one = vec![pattern.clone()];
                    self.placeholders(&format!("{path}.name_pattern"), &one, &["model"]);
                    self.require_placeholder(
                        &format!("{path}.name_pattern"),
                        one.as_slice(),
                        "model",
                    );
                }
            }
            if let Some(off) = &s.self_download_off {
                self.placeholders(
                    &format!("{path}.self_download_off.args"),
                    &off.args,
                    LAUNCH_PLACEHOLDERS,
                );
                for (k, v) in &off.env {
                    if k.is_empty() || k.contains(['=', ' ']) {
                        self.err(
                            format!("{path}.self_download_off.env.{k}"),
                            "is not a valid variable name",
                        );
                    }
                    self.placeholders(
                        &format!("{path}.self_download_off.env.{k}"),
                        [v],
                        BUILD_ENV_PLACEHOLDERS,
                    );
                }
            }
        }
        if defaults > 1 {
            self.err(
                "sources",
                format!("at most one source may be the default ({defaults} claim it)"),
            );
        }
    }

    fn paired_models(&mut self, m: &EngineManifest) {
        self.ids(
            "paired_models",
            m.paired_models.iter().map(|p| p.id.as_str()),
        );
        for pm in &m.paired_models {
            let p = format!("paired_models.{}", pm.id);
            self.non_empty(&format!("{p}.name"), &pm.name);
            self.non_empty(&format!("{p}.family"), &pm.family);
            if let Some(s) = &pm.setup {
                self.setup_step(&p, pm, s);
            }
            if !m.models.formats.contains(&pm.format) {
                self.err(
                    format!("{p}.format"),
                    "is not one of the Engine's Model formats",
                );
            }
            let converts = matches!(pm.conversion, Some(Conversion::Convert { .. }));
            // A safetensors Paired Model with no `path` is the whole repo
            // (ticket 03), like a checkpoint to convert; one naming a file is
            // refused when it's downloaded.
            let empty_path = matches!(
                &pm.source,
                ModelLocation::Huggingface { path, .. } if path.is_empty()
            );
            let whole_repo = converts || (pm.format == ModelFormat::Safetensors && empty_path);
            self.location_of(&format!("{p}.source"), &pm.source, whole_repo);
            if pm
                .architecture
                .as_deref()
                .is_some_and(|a| a.trim().is_empty())
            {
                self.err(format!("{p}.architecture"), "can't be empty");
            }
            self.build_refs(&format!("{p}.builds"), &pm.builds, m);

            self.ids(
                &format!("{p}.drafters"),
                pm.drafters.iter().map(|d| d.id.as_str()),
            );
            for d in &pm.drafters {
                let dp = format!("{p}.drafters.{}", d.id);
                self.non_empty(&format!("{dp}.name"), &d.name);
                self.location(&format!("{dp}.source"), &d.source);
                match &d.speculative_method {
                    None => self.err(
                        format!("{dp}.speculative_method"),
                        "name the Speculative Method this Drafter is for",
                    ),
                    Some(id) => match m.speculative_methods.iter().find(|s| &s.id == id) {
                        None => self.err(
                            format!("{dp}.speculative_method"),
                            format!("no Speculative Method `{id}`"),
                        ),
                        Some(s) if !s.needs_drafter => self.err(
                            format!("{dp}.speculative_method"),
                            format!("`{id}` needs no Drafter"),
                        ),
                        Some(_) => {}
                    },
                }
            }

            self.ids(
                &format!("{p}.vision_projectors"),
                pm.vision_projectors.iter().map(|d| d.id.as_str()),
            );
            if !pm.vision_projectors.is_empty() && !m.vision.supported {
                self.err(
                    format!("{p}.vision_projectors"),
                    "the Engine doesn't support vision",
                );
            }
            for d in &pm.vision_projectors {
                let dp = format!("{p}.vision_projectors.{}", d.id);
                self.non_empty(&format!("{dp}.name"), &d.name);
                self.location(&format!("{dp}.source"), &d.source);
                if d.speculative_method.is_some() {
                    self.err(
                        format!("{dp}.speculative_method"),
                        "only Drafters have a Speculative Method",
                    );
                }
            }

            match &pm.conversion {
                Some(Conversion::Convert {
                    recipe,
                    output,
                    draft_model,
                    ..
                }) => {
                    if let Some(r) = recipe {
                        self.plain_file_name(&format!("{p}.conversion.recipe"), r);
                    }
                    self.plain_file_name(&format!("{p}.conversion.output"), output);
                    if let Some(d) = draft_model {
                        self.draft_checkpoint(&format!("{p}.conversion.draft_model"), d);
                    }
                    if m.conversion.is_none() {
                        self.err(
                            format!("{p}.conversion"),
                            "converting needs the Engine's `[conversion]` command",
                        );
                    }
                }
                None if pm.format == ModelFormat::Rad => self.err(
                    format!("{p}.conversion"),
                    "say whether the `rad` Model is `preconverted` or needs to `convert`",
                ),
                _ => {}
            }
        }
    }

    fn plain_file_name(&mut self, path: &str, name: &str) {
        if name.is_empty()
            || name.starts_with('.')
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
        {
            self.err(path, "must be a plain file name (no folders, not hidden)");
        }
    }

    fn conversion(&mut self, m: &EngineManifest) {
        let Some(c) = &m.conversion else {
            return;
        };
        if c.entrypoint.is_empty() {
            self.err("conversion.entrypoint", "must name the converter");
        }
        self.placeholders("conversion.entrypoint", &c.entrypoint, &[]);
        self.placeholders("conversion.args", &c.args, CONVERSION_PLACEHOLDERS);
        self.require_placeholder("conversion.args", &c.args, "checkpoint");
        self.require_placeholder("conversion.args", &c.args, "output");
        self.placeholders("conversion.recipe_args", &c.recipe_args, &["recipe"]);
        if !c.recipe_args.is_empty() {
            self.require_placeholder("conversion.recipe_args", &c.recipe_args, "recipe");
        }
        self.placeholders(
            "conversion.draft_model_args",
            &c.draft_model_args,
            &["draft_model"],
        );
        if !c.draft_model_args.is_empty() {
            self.require_placeholder(
                "conversion.draft_model_args",
                &c.draft_model_args,
                "draft_model",
            );
        }
        for pm in &m.paired_models {
            if let Some(Conversion::Convert {
                recipe,
                draft_model,
                args,
                ..
            }) = &pm.conversion
            {
                let p = format!("paired_models.{}.conversion", pm.id);
                self.placeholders(&format!("{p}.args"), args, &[]);
                if recipe.is_some() && c.recipe_args.is_empty() {
                    self.err(format!("{p}.recipe"), "`[conversion]` has no recipe_args");
                }
                if draft_model.is_some() && c.draft_model_args.is_empty() {
                    self.err(
                        format!("{p}.draft_model"),
                        "`[conversion]` has no draft_model_args",
                    );
                }
            }
        }
    }

    /// A Setup Step (ticket 04): an Engine's image runs it once after a
    /// Paired Model downloads, so it needs a command, an id, and a base
    /// model it reads at a pinned revision.
    fn setup_step(&mut self, p: &str, pm: &PairedModel, s: &SetupStep) {
        let p = format!("{p}.setup");
        self.non_empty(&format!("{p}.id"), &s.id);
        if s.entrypoint.is_empty() || s.entrypoint[0].trim().is_empty() {
            self.err(format!("{p}.entrypoint"), "a Setup Step needs a command");
        }
        if pm.format != ModelFormat::Safetensors {
            self.err(
                p.to_owned(),
                "a Setup Step reads a whole safetensors repository",
            );
        }
        self.non_empty(&format!("{p}.base.repo"), &s.base.repo);
        if s.base.revision.trim().is_empty() || s.base.revision == "main" {
            self.err(
                format!("{p}.base.revision"),
                "pin a commit, not `main` or nothing",
            );
        }
        if s.base.files.is_empty() {
            self.err(
                format!("{p}.base.files"),
                "list the base files the step reads",
            );
        }
    }

    fn footprint(&mut self, m: &EngineManifest) {
        let c = &m.footprint.context_cache;
        let setting = |id: &str| m.settings.iter().find(|s| s.id == id);
        match (c.scaling, c.bytes_per_token) {
            (CacheScaling::FixedPerToken, None | Some(0)) => self.err(
                "footprint.context_cache.bytes_per_token",
                "`fixed_per_token` needs bytes_per_token > 0",
            ),
            (CacheScaling::ModelKv, Some(_)) => self.err(
                "footprint.context_cache.bytes_per_token",
                "only used with `scaling = \"fixed_per_token\"`",
            ),
            _ => {}
        }
        let types_path = "footprint.context_cache.cache_type_settings";
        if c.scaling == CacheScaling::ModelKv && !(1..=2).contains(&c.cache_type_settings.len()) {
            self.err(
                types_path,
                "`model_kv` needs one cache type setting (the whole cache) or two (K, then V)",
            );
        }
        if c.cache_type_settings.len() > 2 {
            self.err(types_path, "at most two settings: K, then V");
        }
        for id in &c.cache_type_settings {
            let Some(s) = setting(id).filter(|s| s.kind == SettingType::Enum) else {
                self.err(types_path, format!("no enum setting `{id}`"));
                continue;
            };
            let default = s
                .options
                .iter()
                .find(|o| s.default.as_str() == Some(o.value.as_str()));
            if default.is_some_and(|o| o.bytes_per_element.is_none()) {
                self.err(
                    format!("settings.{id}.options"),
                    "the default option of a cache type setting needs `bytes_per_element`",
                );
            }
        }
        for s in &m.settings {
            for o in &s.options {
                if let Some(b) = o.bytes_per_element
                    && !(b.is_finite() && b > 0.0)
                {
                    self.err(
                        format!("settings.{}.options.{}.bytes_per_element", s.id, o.value),
                        "must be a positive number of bytes",
                    );
                }
            }
        }
        if let Some(id) = &m.footprint.gpu_layers_setting
            && setting(id).is_none_or(|s| s.kind != SettingType::Integer)
        {
            self.err(
                "footprint.gpu_layers_setting",
                format!("no integer setting `{id}`"),
            );
        }
        if let Some(id) = &m.footprint.vram_fraction_setting
            && setting(id).is_none_or(|s| s.kind != SettingType::Float)
        {
            self.err(
                "footprint.vram_fraction_setting",
                format!("no float setting `{id}`"),
            );
        }
        if let Some(cb) = &m.footprint.compute_buffer {
            for (i, t) in cb.terms.iter().enumerate() {
                let p = format!("footprint.compute_buffer.terms[{i}]");
                if !(t.bytes.is_finite() && t.bytes > 0.0) {
                    self.err(format!("{p}.bytes"), "must be a positive number of bytes");
                }
                for q in &t.per {
                    let numeric = setting(q).is_some_and(|s| {
                        matches!(s.kind, SettingType::Integer | SettingType::Float)
                    });
                    if !numeric && !MODEL_QUANTITIES.contains(&q.as_str()) {
                        self.err(
                            format!("{p}.per"),
                            format!(
                                "`{q}` is neither a numeric setting nor a Model quantity ({})",
                                MODEL_QUANTITIES.join(", ")
                            ),
                        );
                    }
                }
                if let Some(w) = &t.when {
                    match setting(&w.setting) {
                        Some(s) if s.kind == SettingType::Enum => {
                            for v in &w.values {
                                if !s.options.iter().any(|o| &o.value == v) {
                                    self.err(
                                        format!("{p}.when.values"),
                                        format!("`{}` has no option `{v}`", s.id),
                                    );
                                }
                            }
                        }
                        Some(s) if s.kind == SettingType::Toggle => {
                            for v in &w.values {
                                if v != "true" && v != "false" {
                                    self.err(
                                        format!("{p}.when.values"),
                                        format!(
                                            "`{}` is a toggle: use \"true\" or \"false\"",
                                            s.id
                                        ),
                                    );
                                }
                            }
                        }
                        _ => self.err(
                            format!("{p}.when.setting"),
                            format!("no enum or toggle setting `{}`", w.setting),
                        ),
                    }
                }
            }
        }
        if let Some(id) = &c.parallel_setting
            && setting(id).is_none_or(|s| s.kind != SettingType::Integer)
        {
            self.err(
                "footprint.context_cache.parallel_setting",
                format!("no integer setting `{id}`"),
            );
        }
        if let Some(t) = &m.footprint.expert_tiering
            && t.enabled
        {
            if t.expert_tensors.is_empty() {
                self.err(
                    "footprint.expert_tiering.expert_tensors",
                    "enabled requires at least one expert tensor",
                );
            }
            if t.mode != "fill_free_vram" {
                self.err(
                    "footprint.expert_tiering.mode",
                    format!(
                        "unknown expert tiering mode `{}` (only `fill_free_vram` is implemented)",
                        t.mode
                    ),
                );
            }
        }
        for (i, r) in m.footprint.ram_settings.iter().enumerate() {
            let p = format!("footprint.ram_settings[{i}]");
            if setting(&r.setting).is_none_or(|s| {
                !matches!(
                    s.kind,
                    SettingType::Integer | SettingType::Float | SettingType::Enum
                )
            }) {
                self.err(
                    format!("{p}.setting"),
                    format!("no numeric or enum setting `{}`", r.setting),
                );
            }
            if r.bytes_per_unit == 0 {
                self.err(format!("{p}.bytes_per_unit"), "must be positive");
            }
        }
    }
}

fn drafter_source_name(s: DrafterSource) -> &'static str {
    match s {
        DrafterSource::Separate => "separate",
        DrafterSource::BuiltIn => "built_in",
        DrafterSource::Engine => "engine",
        DrafterSource::None => "none",
    }
}

pub(crate) fn is_id(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_.".contains(c))
}

fn is_http_url(s: &str) -> bool {
    (s.starts_with("https://") || s.starts_with("http://")) && !s.contains(char::is_whitespace)
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// The `{name}` placeholders in a template. `{` and `}` only ever delimit
/// placeholders; names are lowercase letters and `_`.
/// Every key and string value of config entries, as templates to check.
fn templates_in(entries: &ConfigEntries) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in entries {
        out.push(k.clone());
        strings_in(v, &mut out);
    }
    out
}

fn templates_in_map(map: &serde_json::Map<String, serde_json::Value>) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in map {
        out.push(k.clone());
        strings_in(v, &mut out);
    }
    out
}

fn strings_in(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|v| strings_in(v, out)),
        serde_json::Value::Object(m) => out.extend(templates_in_map(m)),
        _ => {}
    }
}

fn placeholders_in(t: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut rest = t;
    while let Some(start) = rest.find(['{', '}']) {
        // `{{` and `}}` are literal braces, for an Engine argument that
        // carries JSON (e.g. vLLM's `--speculative-config`).
        if let Some(tail) = rest[start..]
            .strip_prefix("{{")
            .or_else(|| rest[start..].strip_prefix("}}"))
        {
            rest = tail;
            continue;
        }
        if rest[start..].starts_with('}') {
            return Err("unmatched `}`".into());
        }
        let after = &rest[start + 1..];
        let end = after.find('}').ok_or("unmatched `{`")?;
        let name = &after[..end];
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
            return Err(format!("`{{{name}}}` is not a placeholder name"));
        }
        out.push(name.to_owned());
        rest = &after[end + 1..];
    }
    Ok(out)
}

impl Validator {
    /// The optional `[[model_searches]]` list (engine-catalog-freshness 03):
    /// each entry needs a family, a query and a label, and its format
    /// (when set) must be one of the Engine's own Model formats.
    fn model_searches(&mut self, m: &crate::catalog::manifest::EngineManifest) {
        for (i, ms) in m.model_searches.iter().enumerate() {
            let p = format!("model_searches.{i}");
            self.non_empty(&format!("{p}.family"), &ms.family);
            self.non_empty(&format!("{p}.query"), &ms.query);
            self.non_empty(&format!("{p}.label"), &ms.label);
            if let Some(f) = ms.format
                && !m.models.formats.contains(&f)
            {
                self.err(
                    format!("{p}.format"),
                    "is not one of the Engine's Model formats",
                );
            }
        }
    }

    /// The optional `[upstream_check]` block (engine-catalog-freshness):
    /// the kind must be one of the three known kinds and the reference must
    /// be present (a Build's version supplies what is pinned). An invalid
    /// block becomes a `Problem`, never a panic.
    fn upstream_check(&mut self, m: &crate::catalog::manifest::EngineManifest) {
        let Some(u) = &m.upstream_check else { return };
        const KINDS: [&str; 3] = ["github_tag", "codeberg_tag", "registry_tag"];
        if !KINDS.contains(&u.kind.as_str()) {
            self.err(
                "upstream_check.kind",
                format!(
                    "`{}` is not a known kind (expected `github_tag`, `codeberg_tag` or `registry_tag`)",
                    u.kind
                ),
            );
        }
        let reference = u.reference.as_deref().map(str::trim).unwrap_or("");
        if reference.is_empty() {
            self.err(
                "upstream_check.reference",
                "the repo or image reference to check (e.g. `ggml-org/llama.cpp`) is required",
            );
        }
    }
}
