//! Turning an Engine Manifest plus a Launch Profile's choices into the
//! command an Engine container runs (ADR-0002: no Engine-specific code).
//!
//! Two steps, both pure:
//!
//! 1. [`resolve_settings`] checks the chosen setting values against the
//!    manifest's settings schema and fills in the Engine's defaults, giving
//!    a value for *every* setting.
//! 2. [`render`] fills the manifest's templates: `launch.args`, then each
//!    setting's arguments in manifest order, then the Speculative Method's
//!    `args` and `drafter_args` (or `speculative_off` when none is chosen,
//!    16), then the Split Mode's (10), then the vision args when "read
//!    pictures" is on (17), then the extra arguments (07), last so the
//!    user's flags win. The environment is `launch.env`, then the Speculative Method's `env` (or
//!    `speculative_off.env`), then the Build's `env`.
//!
//! Placeholders allowed in each template are listed in `validate.rs`; a
//! valid manifest only uses those, so rendering can't fail.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::library::ModelRecord;

use super::manifest::{
    Build, ConfigEntries, ConfigFormat, ConflictSide, EngineManifest, Setting, SettingRole,
    SettingType, SpeculativeMethod, SplitMode,
};

/// Every setting id → its value (bool, option value string, or number).
pub type SettingValues = BTreeMap<String, Value>;

/// A setting value the schema doesn't allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingError {
    pub setting: String,
    pub message: String,
}

/// The manifest's context-length setting (exactly one per valid manifest,
/// enforced by `catalog::validate`). `None` for a manifest that never went
/// through validation — e.g. one built directly in a test, or a future
/// caller that bypasses `Catalog::load` — so a broken manifest is refused
/// by every caller instead of panicking.
pub fn context_length_setting(m: &EngineManifest) -> Option<&Setting> {
    m.settings
        .iter()
        .find(|s| s.role == Some(SettingRole::ContextLength))
}

/// Check `chosen` against the schema and add defaults for the rest.
/// `context_length` is the value of the context-length setting.
///
/// `picked` is what the *user* actually chose (the Profile's own settings),
/// kept separate from `chosen` (45): `chosen` may carry Model-stated
/// (`default_from_model`) and manifest defaults, and only a value the user
/// picked can be refused for not applying — a default that doesn't apply is
/// simply not sent. Pass an empty map where nothing is attributed to the
/// user (the save's check, the Footprint estimate).
pub fn resolve_settings(
    m: &EngineManifest,
    context_length: u64,
    chosen: &SettingValues,
    picked: &SettingValues,
) -> Result<SettingValues, SettingError> {
    let ctx = context_length_setting(m).ok_or_else(|| SettingError {
        setting: "context_length".into(),
        message: format!(
            "{} has no setting with `role = \"context_length\"` in its manifest",
            m.engine.name
        ),
    })?;
    if let Some(id) = chosen
        .keys()
        .find(|k| !m.settings.iter().any(|s| &s.id == *k))
    {
        return Err(SettingError {
            setting: id.clone(),
            message: format!("{} has no setting `{id}`", m.engine.name),
        });
    }
    let mut values = SettingValues::new();
    // Unscoped settings first: a scoped one (38) depends on their values
    // (a valid manifest never scopes on a scoped setting).
    let (unscoped, scoped): (Vec<&Setting>, Vec<&Setting>) =
        m.settings.iter().partition(|s| s.applies_to.is_none());
    for s in unscoped.into_iter().chain(scoped) {
        if let Some(a) = &s.applies_to
            && !a.holds(&values)
        {
            // Doesn't apply here (38). A value the *user* picked for a setting
            // Dalinar always sends is refused like any other invalid value
            // (45) — silently dropping what the user asked for hides the
            // mistake, where every other bad value errors. For an
            // `engine_decides` setting dropping IS what it means: the Engine
            // answers it itself, and a family whose engine doesn't take the
            // flag must never get it (38; ec-04 pins Strata's Inkling
            // `--resident-budget-gib` case). A Model-stated or manifest
            // default is never the user's mistake, so it stays silent.
            if picked.contains_key(&s.id) && !s.engine_decides {
                return Err(SettingError {
                    setting: s.id.clone(),
                    message: format!("{}: {}", s.name, scope_reason(m, a, &values)),
                });
            }
            continue;
        }
        let value = if s.id == ctx.id {
            if chosen.contains_key(&s.id) {
                return Err(SettingError {
                    setting: s.id.clone(),
                    message: "the context length is set by `context_length`, not in `settings`"
                        .into(),
                });
            }
            Value::from(context_length)
        } else {
            chosen
                .get(&s.id)
                .cloned()
                .unwrap_or_else(|| s.default.clone())
        };
        check(s, &value, &values)?;
        values.insert(s.id.clone(), value);
    }
    // An enum option scoped to other settings' values (38) that doesn't
    // apply here isn't sent either — unless the user picked exactly that
    // option of a setting Dalinar always sends, which is refused like any
    // other invalid value (45). The grey-out reason the editor shows is
    // the reason given, word for word.
    let snapshot = values.clone();
    for (id, v) in &snapshot {
        let Some(s) = m.settings.iter().find(|s| &s.id == id) else {
            continue;
        };
        let scoped_to = s
            .options
            .iter()
            .find(|o| Some(o.value.as_str()) == v.as_str())
            .and_then(|o| o.applies_to.as_ref());
        match scoped_to {
            None => {}
            Some(a) if a.holds(&snapshot) => {}
            Some(a) => {
                if !s.engine_decides && picked.get(&s.id).is_some_and(|p| p.as_str() == v.as_str())
                {
                    return Err(SettingError {
                        setting: s.id.clone(),
                        message: format!("{}: {}", s.name, scope_reason(m, a, &snapshot)),
                    });
                }
                values.remove(&s.id);
            }
        }
    }
    Ok(values)
}

/// Why a scope (38) doesn't hold for these values, in the Engine's words:
/// what the editor greys the control out with, and what the launch refuses
/// a user-picked value with (45) — the same words either way, so the API
/// guard and the grey-out agree. The scoped setting is named by its own
/// manifest label, never lower-cased (48, `GLOSSARY.md`: the domain noun is
/// **Model Family**).
fn scope_reason(m: &EngineManifest, a: &super::manifest::AppliesTo, now: &SettingValues) -> String {
    let Some(on) = m.settings.iter().find(|s| s.id == a.setting) else {
        return "does not apply to this Profile.".into();
    };
    let w = a.why_not(on, now);
    format!("Only for {}; this Profile runs {}.", w.wanted, w.current)
}

/// The values the launch sends: `resolved` without the settings the
/// Engine decides itself (`engine_decides`, 38) that the *user* didn't
/// pick. `chosen` is the Profile's own settings only — a Model-stated
/// default (`default_from_model`) is judged by [`resolve_settings`] but
/// never counts as the user's pick (45).
pub fn sent_settings(
    m: &EngineManifest,
    mut resolved: SettingValues,
    chosen: &SettingValues,
) -> SettingValues {
    for s in &m.settings {
        if s.engine_decides && !chosen.contains_key(&s.id) {
            resolved.remove(&s.id);
        }
    }
    resolved
}

/// (45) The range `s`'s value is judged against for a Profile: the
/// manifest `min`/`max` narrowed by every `ranges` entry whose
/// `applies_to` holds for the values resolved so far (a valid manifest
/// scopes on unscoped enum settings, which resolve first, so the Model
/// family is already known when the scoped setting is judged).
fn effective_range(
    s: &Setting,
    resolved: &SettingValues,
) -> (Option<serde_json::Number>, Option<serde_json::Number>) {
    let mut lo = s.min.clone();
    let mut hi = s.max.clone();
    for r in &s.ranges {
        if !r.applies_to.holds(resolved) {
            continue;
        }
        if lo.is_none()
            || lo
                .as_ref()
                .and_then(|x| x.as_f64())
                .is_some_and(|a| r.min.as_f64().is_some_and(|b| b > a))
        {
            lo = Some(r.min.clone());
        }
        if hi.is_none()
            || hi
                .as_ref()
                .and_then(|x| x.as_f64())
                .is_some_and(|a| r.max.as_f64().is_some_and(|b| b < a))
        {
            hi = Some(r.max.clone());
        }
    }
    (lo, hi)
}

fn check(s: &Setting, v: &Value, resolved: &SettingValues) -> Result<(), SettingError> {
    let err = |message: String| SettingError {
        setting: s.id.clone(),
        message: format!("{}: {message}", s.name),
    };
    match s.kind {
        SettingType::Toggle if v.is_boolean() => Ok(()),
        SettingType::Toggle => Err(err("must be true or false".into())),
        SettingType::Enum => {
            let choice = v.as_str().unwrap_or_default();
            if s.options.iter().any(|o| o.value == choice) {
                Ok(())
            } else {
                let allowed: Vec<&str> = s.options.iter().map(|o| o.value.as_str()).collect();
                Err(err(format!("must be one of {}", allowed.join(", "))))
            }
        }
        SettingType::Integer | SettingType::Float => {
            let n = match s.kind {
                SettingType::Integer => v.as_i64().map(|n| n as f64),
                _ => v.as_f64(),
            };
            let kind = if s.kind == SettingType::Integer {
                "a whole number"
            } else {
                "a number"
            };
            let n = n.ok_or_else(|| err(format!("must be {kind}")))?;
            // (45) the Family-effective range, not the global one.
            let (lo, hi) = effective_range(s, resolved);
            let lb = lo.as_ref().and_then(|x| x.as_f64());
            let hb = hi.as_ref().and_then(|x| x.as_f64());
            if lb.is_some_and(|m| n < m) || hb.is_some_and(|m| n > m) {
                let range = match (lo, hi) {
                    (Some(lo), Some(hi)) => format!("between {lo} and {hi}"),
                    (Some(lo), None) => format!("at least {lo}"),
                    (None, Some(hi)) => format!("at most {hi}"),
                    (None, None) => unreachable!(),
                };
                return Err(err(format!("{v} is out of range (must be {range})")));
            }
            Ok(())
        }
    }
}

/// What the launch template needs besides settings.
#[derive(Debug, Clone)]
pub struct LaunchInputs<'a> {
    /// Container path of the Model file (first shard).
    pub model: &'a str,
    /// Container path of the Model's folder (safetensors repos, 24).
    pub model_dir: &'a str,
    /// Container path where the Model Library is mounted read-only.
    pub models_dir: &'a str,
    /// The Launch Profile name (the Gateway model id).
    pub name: &'a str,
    /// Output of [`resolve_settings`].
    pub settings: &'a SettingValues,
    /// The Launch Profile's extra arguments, already split into arguments
    /// ([`split_extra_args`]); appended to the command after the settings.
    pub extra_args: &'a [String],
    /// The Build being launched (its `env`).
    pub build: &'a Build,
    /// `{device_indices}`: the Devices as the container numbers them, in
    /// the Profile's order (Primary Device first).
    pub device_indices: &'a [usize],
    /// With several Devices: the Split Mode and `{proportions}` (percent,
    /// Profile order).
    pub split: Option<(&'a SplitMode, &'a [u32])>,
    /// The Speculative Method, and `{drafter}` (the container path of the
    /// Drafter's first file) when it needs one. `None`: off (16).
    pub speculative: Option<(&'a SpeculativeMethod, Option<&'a str>)>,
    /// `{vision_projector}`: the container path of the Model's Vision
    /// Projector, when "read pictures" is on (17). `None`: off.
    pub projector: Option<&'a str>,
}

/// The rendered command for an Engine container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    pub entrypoint: Option<Vec<String>>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The port the Engine listens on inside the container.
    pub port: u16,
    /// The Engine's config file, for an Engine configured by file (28).
    pub config_file: Option<RenderedConfig>,
}

/// A config file to write and mount read-only into the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedConfig {
    /// Where the Engine reads it inside the container.
    pub path: String,
    pub text: String,
}

pub fn render(m: &EngineManifest, inputs: &LaunchInputs) -> LaunchCommand {
    let l = &m.launch;
    let port = l.port.to_string();
    let config_path = l
        .config_file
        .as_ref()
        .map(|c| c.path.clone())
        .unwrap_or_default();
    let launch_value = |name: &str| -> Option<String> {
        Some(match name {
            "model" => inputs.model.to_owned(),
            "model_dir" => inputs.model_dir.to_owned(),
            "models_dir" => inputs.models_dir.to_owned(),
            "name" => inputs.name.to_owned(),
            "port" => port.clone(),
            "config_file" => config_path.clone(),
            _ => return None,
        })
    };
    // Config files keep a placeholder's own type: `"{port}"` is a number.
    let launch_typed = |name: &str| -> Option<Value> {
        match name {
            "port" => Some(Value::from(l.port)),
            other => launch_value(other).map(Value::from),
        }
    };
    let mut config = l
        .config_file
        .as_ref()
        .map(|c| fill_value(&Value::Object(c.base.clone()), &launch_typed));
    let fill_all = |ts: &[String], f: &dyn Fn(&str) -> Option<String>| -> Vec<String> {
        ts.iter().map(|t| fill(t, f)).collect()
    };

    let mut args = fill_all(&l.args, &launch_value);
    for s in &m.settings {
        let Some(v) = inputs.settings.get(&s.id) else {
            continue;
        };
        let value = value_text(v);
        // (EC-09) `{file}`: the Model file the chosen option loads — the
        // Model's directory plus the option's `file` (a relative path).
        // Only an enum option that declares a file renders it; the
        // manifest's strict validation keeps `{file}` out of every other
        // template.
        let mut file_path: Option<String> = None;
        let templates: &[String] = match s.kind {
            SettingType::Toggle if v.as_bool() == Some(true) => &s.args,
            SettingType::Toggle => &s.args_off,
            SettingType::Enum => {
                let option = s
                    .options
                    .iter()
                    .find(|o| Some(o.value.as_str()) == v.as_str());
                file_path = option.and_then(|o| o.file.clone()).map(|f| {
                    std::path::Path::new(inputs.model_dir)
                        .join(f)
                        .to_string_lossy()
                        .into_owned()
                });
                option.and_then(|o| o.args.as_deref()).unwrap_or(&s.args)
            }
            SettingType::Integer | SettingType::Float => &s.args,
        };
        let file_value = file_path.clone();
        let setting_value = |name: &str| match name {
            "value" => Some(value.clone()),
            "file" => file_value.clone(),
            _ => None,
        };
        args.extend(fill_all(templates, &setting_value));
        if let Some(doc) = config.as_mut() {
            let entries = match s.kind {
                SettingType::Toggle if v.as_bool() == Some(true) => &s.config,
                SettingType::Toggle => &s.config_off,
                SettingType::Enum => s
                    .options
                    .iter()
                    .find(|o| Some(o.value.as_str()) == v.as_str())
                    .and_then(|o| o.config.as_ref())
                    .unwrap_or(&s.config),
                SettingType::Integer | SettingType::Float => &s.config,
            };
            let typed = |name: &str| match name {
                "value" => Some(v.clone()),
                other => launch_typed(other),
            };
            apply_entries(doc, entries, &typed);
        }
    }
    let drafter = inputs
        .speculative
        .and_then(|(_, d)| d)
        .unwrap_or_default()
        .to_owned();
    // `{drafter_dir}`: the Drafter Model's folder (its files sit flat in it),
    // for an Engine that loads a Drafter by folder (vLLM, SPEC-C-2).
    let drafter_dir = std::path::Path::new(&drafter)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let drafter_value = |name: &str| match name {
        "drafter" => Some(drafter.clone()),
        "drafter_dir" => Some(drafter_dir.clone()),
        _ => None,
    };
    let (spec_env, spec_config) = match inputs.speculative {
        Some((method, _)) => {
            args.extend(fill_all(&method.args, &drafter_value));
            args.extend(fill_all(&method.drafter_args, &drafter_value));
            (&method.env, &method.config)
        }
        None => {
            args.extend(m.speculative_off.args.iter().cloned());
            (&m.speculative_off.env, &m.speculative_off.config)
        }
    };
    if let Some(doc) = config.as_mut() {
        apply_entries(doc, spec_config, &launch_typed);
    }
    if let Some((mode, proportions)) = inputs.split {
        let proportions = join(proportions);
        let device_names = inputs
            .build
            .device_name
            .as_deref()
            .map(|template| {
                inputs
                    .device_indices
                    .iter()
                    .map(|i| {
                        let index = i.to_string();
                        fill(template, &|n: &str| (n == "index").then(|| index.clone()))
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        let split_value = |name: &str| match name {
            "proportions" => Some(proportions.clone()),
            "device_names" => Some(device_names.clone()),
            "count" => Some(inputs.device_indices.len().to_string()),
            _ => None,
        };
        args.extend(fill_all(&mode.args, &split_value));
        if let Some(doc) = config.as_mut() {
            let count = inputs.device_indices.len();
            let typed = |name: &str| match name {
                "device_count" => Some(Value::from(count)),
                other => launch_typed(other),
            };
            apply_entries(doc, &mode.config, &typed);
        }
    }
    if let Some(projector) = inputs.projector
        && m.vision.supported
    {
        let projector = projector.to_owned();
        args.extend(fill_all(&m.vision.args, &|n| {
            (n == "vision_projector").then(|| projector.clone())
        }));
    }
    // (EC-01) The Engine's own switches for fetching Models itself stay
    // forced off (Strata's `ALLOW_DOWNLOAD`, vLLM's `VLLM_USE_MODELSCOPE`,
    // llama.cpp's `MODEL_ENDPOINT`): every byte an Engine sees was
    // downloaded through the Model Library. Rendered after everything
    // Dalinar itself adds, and before the user's arguments.
    for src in m.sources.iter() {
        if let Some(off) = &src.self_download_off {
            args.extend(fill_all(&off.args, &launch_value));
        }
    }
    // Last, so a flag the user typed wins over one Dalinar rendered (07).
    args.extend(inputs.extra_args.iter().cloned());

    let indices = join(inputs.device_indices);
    let build_value = |name: &str| match name {
        "device_indices" => Some(indices.clone()),
        other => launch_value(other),
    };
    let mut env: BTreeMap<String, String> = l
        .env
        .iter()
        .map(|(k, v)| (k.clone(), fill(v, &launch_value)))
        .collect();
    for (k, v) in spec_env {
        env.insert(k.clone(), fill(v, &drafter_value));
    }
    for (k, v) in &inputs.build.env {
        env.insert(k.clone(), fill(v, &build_value));
    }
    // (EC-01) The self-download switches, after the Build's own env so
    // they win. (`VLLM_USE_MODELSCOPE=false`, `ALLOW_DOWNLOAD=false`, …)
    for src in m.sources.iter() {
        if let Some(off) = &src.self_download_off {
            for (k, v) in &off.env {
                env.insert(k.clone(), fill(v, &build_value));
            }
        }
    }
    LaunchCommand {
        entrypoint: l.entrypoint.as_ref().map(|ep| fill_all(ep, &launch_value)),
        args,
        env,
        port: l.port,
        config_file: l
            .config_file
            .as_ref()
            .zip(config)
            .map(|(c, doc)| RenderedConfig {
                path: c.path.clone(),
                text: match c.format {
                    ConfigFormat::Yaml => yaml(&doc),
                },
            }),
    }
}

/// Fill the placeholders in every string of `v`; a string that is exactly
/// one placeholder takes the placeholder's typed value.
fn fill_value(v: &Value, typed: &dyn Fn(&str) -> Option<Value>) -> Value {
    match v {
        Value::String(s) => {
            if let Some(name) = s.strip_prefix('{').and_then(|r| r.strip_suffix('}'))
                && !name.contains(['{', '}'])
                && let Some(t) = typed(name)
            {
                return t;
            }
            Value::String(fill(s, &|n: &str| typed(n).map(|t| value_text(&t))))
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| fill_value(x, typed)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    let key = fill(k, &|n: &str| typed(n).map(|t| value_text(&t)));
                    (key, fill_value(x, typed))
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Put each entry (`a.b.c` → value) into the document, creating tables on
/// the way. Each dotted segment is filled on its own, so a value with dots
/// in it (a Model name) stays one key.
fn apply_entries(doc: &mut Value, entries: &ConfigEntries, typed: &dyn Fn(&str) -> Option<Value>) {
    for (path, v) in entries {
        let keys: Vec<String> = path
            .split('.')
            .map(|seg| fill(seg, &|n: &str| typed(n).map(|t| value_text(&t))))
            .collect();
        let mut at = &mut *doc;
        for k in &keys[..keys.len() - 1] {
            if !at.is_object() {
                *at = Value::Object(Default::default());
            }
            at = at
                .as_object_mut()
                .expect("just made a table")
                .entry(k.clone())
                .or_insert_with(|| Value::Object(Default::default()));
        }
        if !at.is_object() {
            *at = Value::Object(Default::default());
        }
        at.as_object_mut()
            .expect("just made a table")
            .insert(keys[keys.len() - 1].clone(), fill_value(v, typed));
    }
}

/// Block-style YAML: tables as indented `key:` blocks, lists as `- `
/// items, strings always double-quoted (JSON escapes are valid YAML ones),
/// numbers and booleans plain. Keys are quoted unless plainly safe.
pub fn yaml(doc: &Value) -> String {
    let mut out = String::new();
    yaml_into(doc, 0, &mut out);
    out
}

fn yaml_into(v: &Value, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                out.push_str(&pad);
                out.push_str(&yaml_key(k));
                out.push(':');
                yaml_child(x, indent, out);
            }
        }
        Value::Array(a) => {
            for x in a {
                out.push_str(&pad);
                out.push('-');
                yaml_child(x, indent, out);
            }
        }
        scalar => {
            out.push_str(&pad);
            out.push_str(&yaml_scalar(scalar));
            out.push('\n');
        }
    }
}

/// After `key:` or `-`: a scalar on the same line, a block below it.
fn yaml_child(x: &Value, indent: usize, out: &mut String) {
    match x {
        Value::Object(o) if o.is_empty() => out.push_str(" {}\n"),
        Value::Array(a) if a.is_empty() => out.push_str(" []\n"),
        Value::Object(_) | Value::Array(_) => {
            out.push('\n');
            yaml_into(x, indent + 1, out);
        }
        scalar => {
            out.push(' ');
            out.push_str(&yaml_scalar(scalar));
            out.push('\n');
        }
    }
}

fn yaml_scalar(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::String(s) => Value::String(s.clone()).to_string(),
        other => other.to_string(),
    }
}

fn yaml_key(k: &str) -> String {
    let plain = !k.is_empty()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && !matches!(
            k.to_ascii_lowercase().as_str(),
            "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "y" | "n"
        );
    if plain {
        k.to_owned()
    } else {
        Value::String(k.to_owned()).to_string()
    }
}

/// `97,3`.
fn join<T: ToString>(items: &[T]) -> String {
    items.iter().map(T::to_string).collect::<Vec<_>>().join(",")
}

/// Split the Advanced extra-arguments field into arguments the way a shell
/// would: whitespace separates them, and `"double"` or `'single'` quotes hold
/// one argument with spaces in it together (`\` escapes the next character).
///
/// An unclosed quote is refused rather than truncated: half a quoted argument
/// would reach the Engine as something the user never typed.
pub fn split_extra_args(text: &str) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = Vec::new();
    let mut current = String::new();
    // An empty `""` is still an (empty) argument, so track whether one began.
    let mut open = false;
    let mut quote: Option<char> = None;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                if c == '\\' && chars.get(i + 1).is_some_and(|n| *n == q || *n == '\\') {
                    current.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                if c == q {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            None if c.is_whitespace() => {
                if open {
                    args.push(std::mem::take(&mut current));
                    open = false;
                }
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                open = true;
            }
            None => {
                current.push(c);
                open = true;
            }
        }
        i += 1;
    }
    if let Some(q) = quote {
        return Err(format!(
            "the extra arguments have an unclosed `{q}` quote: {text}"
        ));
    }
    if open {
        args.push(current);
    }
    Ok(args)
}

/// `8192`, `0.7`, `q8_0`, `true`.
fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Replace each `{name}` for which `value` knows a value.
pub(crate) fn fill(template: &str, value: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find(['{', '}']) {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        // `{{` and `}}` render as one literal brace (see
        // `placeholders_in`), so JSON arguments survive the round trip.
        if let Some(tail) = rest.strip_prefix("{{") {
            out.push('{');
            rest = tail;
            continue;
        }
        if let Some(tail) = rest.strip_prefix("}}") {
            out.push('}');
            rest = tail;
            continue;
        }
        match rest[1..].find('}') {
            Some(close) => {
                let name = &rest[1..1 + close];
                match value(name) {
                    Some(v) => out.push_str(&v),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                }
                rest = &rest[close + 2..];
            }
            None => {
                out.push_str(rest);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// The settings a Launch Profile takes from its Model rather than the
/// manifest's `default` (`default_from_model`, SPEC-C-5), for every such
/// setting where the Model gives an answer. The user's own choices go on
/// top of these.
pub fn model_defaults(
    m: &EngineManifest,
    model: &crate::library::ModelRecord,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    use crate::catalog::manifest::FromModel;
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let mut out = std::collections::BTreeMap::new();
    for s in &m.settings {
        let picked = match s.default_from_model {
            None => None,
            Some(FromModel::Quantization) => {
                let name = model.name.to_ascii_lowercase();
                s.options
                    .iter()
                    .filter(|o| {
                        let v = o.value.to_ascii_lowercase();
                        model
                            .quantization
                            .as_deref()
                            .is_some_and(|q| same(q, &o.value))
                            || name == v
                            || name.ends_with(&format!("-{v}"))
                            || name.ends_with(&format!("_{v}"))
                            || name.ends_with(&format!(".{v}"))
                    })
                    // `UD-Q4_K_XL` over `Q4_K_XL`.
                    .max_by_key(|o| o.value.len())
            }
            Some(FromModel::Family) => s
                .options
                .iter()
                .find(|o| {
                    model.family.matches(
                        &o.model_families,
                        &o.model_architectures,
                        model.architecture.as_deref(),
                    )
                })
                .or_else(|| {
                    let arch = model.architecture.as_deref()?;
                    s.options
                        .iter()
                        .find(|o| o.model_architectures.iter().any(|a| same(a, arch)))
                }),
        };
        if let Some(o) = picked {
            out.insert(s.id.clone(), serde_json::Value::String(o.value.clone()));
        }
    }
    out
}

/// How one setting stands for a draft Launch Profile (38), for the editor:
/// the value it would take, whether it applies to the family the Model
/// runs as, and which enum options do. Internal to the renderer: the
/// route answers with `catalog/view.rs`'s `SettingOptionView` (48,
/// ARCHITECTURE "Adding a route group" step 4).
#[derive(Debug, Clone, serde::Serialize)]
pub struct SettingState {
    pub id: String,
    /// What it takes unless the user picks: the Model's (`from_model`), or
    /// the manifest's default. For an `engine_decides` setting nothing is
    /// sent then; this is only what the estimate assumes.
    pub default: Value,
    pub from_model: bool,
    pub engine_decides: bool,
    /// (45) For integer/float settings: the range this draft's Family
    /// allows — the manifest range narrowed by the `ranges` entries that
    /// hold — so the editor clamps and explains against the family,
    /// never the global, range. Absent on toggles and enums.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<Value>,
    pub applies: bool,
    /// Why not, when it doesn't apply.
    pub reason: Option<String>,
    /// Why the value the launch uses conflicts with another setting or
    /// speculative method (38), if so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
    /// Enum settings: each option's standing, in manifest order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<OptionState>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct OptionState {
    pub value: String,
    pub applies: bool,
    pub reason: Option<String>,
    /// Why this option's value conflicts with another setting or speculative
    /// method (38), if so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
}

/// Every setting's [`SettingState`] for a Model whose own values are
/// `from_model` ([`model_defaults`]) and the user's `chosen` ones.
/// `split` (EC-08) is the Split Mode the launch would run, so a
/// `kind = "split_mode"` conflict side is judged on it.
pub fn setting_states(
    m: &EngineManifest,
    from_model: &SettingValues,
    chosen: &SettingValues,
    split: Option<&str>,
    model: Option<&ModelRecord>,
) -> Vec<SettingState> {
    // The values scopes are judged on: chosen, else the Model's, else the
    // manifest's default.
    let mut now = SettingValues::new();
    for s in &m.settings {
        let v = chosen
            .get(&s.id)
            .or_else(|| from_model.get(&s.id))
            .unwrap_or(&s.default);
        now.insert(s.id.clone(), v.clone());
    }
    let why = |a: &super::manifest::AppliesTo| -> Option<String> {
        if a.holds(&now) {
            return None;
        }
        if !m.settings.iter().any(|s| s.id == a.setting) {
            return None;
        }
        Some(scope_reason(m, a, &now))
    };
    // (EC-09) An option loads a file from the Model's directory: with a
    // Model in the draft, the option stands only when the Model has the
    // file — the save refuses it otherwise (`missing_setting_files`).
    let file_reason = |o: &super::manifest::SettingOption| -> Option<String> {
        let (Some(f), Some(model)) = (&o.file, model) else {
            return None;
        };
        if model.files.iter().any(|x| x.name == *f) {
            return None;
        }
        Some(format!("{} has no `{}`", model.name, f))
    };
    m.settings
        .iter()
        .map(|s| {
            let reason = s.applies_to.as_ref().and_then(&why);
            let current = now.get(&s.id).cloned().unwrap_or_else(|| s.default.clone());
            // (45) the Family-effective range for the editor's control.
            let (lo, hi) = effective_range(s, &now);
            SettingState {
                id: s.id.clone(),
                default: from_model.get(&s.id).unwrap_or(&s.default).clone(),
                from_model: from_model.contains_key(&s.id),
                engine_decides: s.engine_decides,
                min: lo.as_ref().map(|n| Value::Number(n.clone())),
                max: hi.as_ref().map(|n| Value::Number(n.clone())),
                applies: reason.is_none(),
                reason,
                conflict: conflict_for(m, &s.id, &current, &now, None, split, model),
                options: s
                    .options
                    .iter()
                    .map(|o| {
                        let reason = o
                            .applies_to
                            .as_ref()
                            .and_then(&why)
                            .or_else(|| file_reason(o));
                        OptionState {
                            value: o.value.clone(),
                            applies: reason.is_none(),
                            reason,
                            conflict: conflict_for(
                                m,
                                &s.id,
                                &Value::String(o.value.clone()),
                                &now,
                                None,
                                split,
                                model,
                            ),
                        }
                    })
                    .collect(),
            }
        })
        .collect()
}

/// How one Split Mode stands for a draft Launch Profile (EC-08): the row
/// carries the Engine's reason when choosing it activates both sides of a
/// declared conflict against the settings the launch would use.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SplitModeState {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
}

/// Every Split Mode's [`SplitModeState`] for a draft whose settings are
/// `chosen`, else the Model's `from_model`, else the manifest defaults.
pub fn split_mode_states(
    m: &EngineManifest,
    from_model: &SettingValues,
    chosen: &SettingValues,
    model: Option<&ModelRecord>,
) -> Vec<SplitModeState> {
    let mut now = SettingValues::new();
    for s in &m.settings {
        let v = chosen
            .get(&s.id)
            .or_else(|| from_model.get(&s.id))
            .unwrap_or(&s.default);
        now.insert(s.id.clone(), v.clone());
    }
    m.multi_device
        .split_modes
        .iter()
        .map(|sm| SplitModeState {
            id: sm.id.clone(),
            name: sm.name.clone(),
            conflict: conflict_reason_for_mode(m, sm.id.as_str(), &now, model),
        })
        .collect()
}

/// The reason choosing Split Mode `mode_id` conflicts with the settings in
/// `current`: one side of a declared conflict names it and the other side
/// is active.
fn conflict_reason_for_mode(
    m: &EngineManifest,
    mode_id: &str,
    current: &SettingValues,
    model: Option<&ModelRecord>,
) -> Option<String> {
    for c in &m.conflicts {
        let other = match (
            c.a.kind.as_deref() == Some("split_mode") && c.a.id.as_str() == mode_id,
            c.b.kind.as_deref() == Some("split_mode") && c.b.id.as_str() == mode_id,
        ) {
            (true, _) => &c.b,
            (_, true) => &c.a,
            _ => continue,
        };
        if side_active(other, current, None, None, model) {
            return Some(c.reason.clone());
        }
    }
    None
}

/// The Split Mode a launch runs when nothing picked one: the manifest's
/// first (EC-08; `placement::resolve` answers the same for Devices a
/// Profile spans). `None` when the Engine can't split at all.
pub fn default_split_mode(m: &EngineManifest) -> Option<&str> {
    m.multi_device.split_modes.first().map(|s| s.id.as_str())
}

/// The reason a setting at `value` conflicts with the other settings in
/// `current` (38), if any. `method` is the speculative method the Profile
/// runs (none when the editor doesn't know it yet). `split` is the Split
/// Mode the launch runs (EC-08: the Profile's placement answer, else the
/// manifest's first when unset).
pub fn conflict_for(
    m: &EngineManifest,
    setting_id: &str,
    value: &Value,
    current: &SettingValues,
    method: Option<&str>,
    split: Option<&str>,
    model: Option<&ModelRecord>,
) -> Option<String> {
    for c in &m.conflicts {
        let (me, other) = if c.a.id == setting_id {
            (&c.a, &c.b)
        } else if c.b.id == setting_id {
            (&c.b, &c.a)
        } else {
            continue;
        };
        let v = value_to_str(value);
        if me.kind.as_deref() == Some("split_mode") {
            if split.is_none_or(|s| s != me.id.as_str()) {
                continue;
            }
        } else if !me.values.iter().any(|x| x == &v) {
            continue;
        }
        // The other side is active when a setting is at one of its values,
        // when the method the Profile runs is the other side, or (EC-08)
        // when the Split Mode the launch runs is the other side.
        if side_active(other, current, method, split, model) {
            return Some(c.reason.clone());
        }
    }
    None
}

/// The reason a Profile's values (with its Speculative Method and Split
/// Mode) activate both sides of a declared conflict (38), if so — the save
/// endpoint refuses with it, so the launch never sends a combination the
/// Engine rejects. (EC-08) `split` is the Split Mode the placement resolves
/// to; a `kind = "split_mode"` side is active on it.
pub fn conflict_reason(
    m: &EngineManifest,
    values: &SettingValues,
    method: Option<&String>,
    split: Option<&str>,
    model: Option<&ModelRecord>,
) -> Option<String> {
    let method_str = method.map(|x| x.as_str());
    for c in &m.conflicts {
        if side_active(&c.a, values, method_str, split, model)
            && side_active(&c.b, values, method_str, split, model)
        {
            return Some(c.reason.clone());
        }
    }
    None
}

/// (EC-09) The files the Profile's chosen options load that the Model does
/// not have — the save refuses with them named, so the launch never asks
/// the Engine to read a path the Model's folder does not carry. Judged on
/// the values the launch uses (as the editor's option states are), so a
/// Model-stated default counts too.
pub fn missing_setting_files(
    m: &EngineManifest,
    values: &SettingValues,
    model: &ModelRecord,
) -> Vec<String> {
    m.settings
        .iter()
        .filter_map(|s| {
            let SettingType::Enum = s.kind else {
                return None;
            };
            let v = values.get(&s.id)?;
            let option = s
                .options
                .iter()
                .find(|o| Some(o.value.as_str()) == v.as_str())?;
            let file = option.file.as_deref()?;
            if model.files.iter().any(|f| f.name == file) {
                return None;
            }
            Some(file.to_string())
        })
        .collect()
}

/// A conflict side is active when a setting is at one of its values, the
/// Profile runs the method it names, when (EC-08) the launch runs the Split
/// Mode it names (`kind = "split_mode"`), or when (EC-08 batch 2a) the
/// Model the launch runs states one of the values it names (`kind =
/// "model"`).
fn side_active(
    side: &ConflictSide,
    values: &SettingValues,
    method: Option<&str>,
    split: Option<&str>,
    model: Option<&ModelRecord>,
) -> bool {
    if side.kind.as_deref() == Some("model") {
        model_side_active(side, model)
    } else if side.kind.as_deref() == Some("split_mode") {
        split.is_some_and(|s| s == side.id.as_str())
    } else if let Some(v) = values.get(&side.id) {
        side.values.iter().any(|x| x == &value_to_str(v))
    } else {
        method.is_some_and(|m| m == side.id.as_str())
    }
}

/// A draft that activates both sides of a declared conflict (38) can't
/// launch; the Footprint Estimate ignores it and prices the non-conflict
/// path: each conflicted setting falls back to the manifest default. The
/// reasons name what was ignored, for the estimate's warnings. A Model
/// predicate side (EC-08 batch 2a) is judged the same way — and an
/// un-judgeable one (a Model that states nothing) is not ignored at all.
pub fn neutralize_conflicts(
    m: &EngineManifest,
    values: &SettingValues,
    method: Option<&String>,
    split: Option<&str>,
    model: Option<&ModelRecord>,
) -> (SettingValues, Vec<String>) {
    let mut out = values.clone();
    let mut ignored: Vec<String> = Vec::new();
    let method_str = method.map(|x| x.as_str());
    for c in &m.conflicts {
        if !side_active(&c.a, values, method_str, split, model)
            || !side_active(&c.b, values, method_str, split, model)
        {
            continue;
        }
        ignored.push(c.reason.clone());
        for side in [&c.a, &c.b] {
            if let Some(s) = m.settings.iter().find(|s| s.id == side.id) {
                out.insert(side.id.clone(), s.default.clone());
            }
        }
    }
    (out, ignored)
}

/// (EC-08 batch 2a) A Model-predicate side (`kind = "model"`) is active
/// when the Model the launch runs *states* one of the side's values in the
/// attribute the side names: `architecture` is the GGUF
/// `general.architecture` the Library recorded (41's two-part Family
/// identity reads the same field), `quantization` the label from its
/// header's `general.file_type` or its file name. Compared ignoring case.
/// A Model that states nothing for the attribute — or no Model at all —
/// activates nothing: the conflict stays un-decided rather than firing on
/// a guess, so the Engine's own startup error remains the backstop for an
/// unidentifiable Model (as `compatibility`'s Uncertain answer says).
fn model_side_active(side: &ConflictSide, model: Option<&ModelRecord>) -> bool {
    let stated: Option<&str> = match (model, side.attr.as_deref()) {
        (Some(m), Some("architecture")) => m.architecture.as_deref(),
        (Some(m), Some("quantization")) => m.quantization.as_deref(),
        _ => None,
    };
    match &stated {
        None => false,
        Some("") => false,
        Some(s) => side.values.iter().any(|v| v.eq_ignore_ascii_case(s)),
    }
}

/// A setting value as the string the manifest's conflict `values` use.
fn value_to_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => v.to_string(),
    }
}
