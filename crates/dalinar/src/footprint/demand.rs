//! The arithmetic of a Footprint Estimate: an Engine Manifest's footprint
//! parameters, every setting's value, the Model's size and shape → bytes on
//! the GPU and in system RAM. Pure, and no Engine is named here (ADR-0002).

use serde_json::Value;

use super::shape::ModelShape;
use crate::catalog::launch::SettingValues;
use crate::catalog::manifest::{CacheScaling, EngineManifest, Setting};

/// What one Instance of a Launch Profile is predicted to hold, before it is
/// placed on particular Devices.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Demand {
    /// Model weights on the GPU, and the part left in system RAM because of
    /// the GPU-layers setting.
    pub weights_gpu: u64,
    pub weights_ram: u64,
    /// The context cache, split the same way. `None`: not estimable from
    /// what the Model's header says.
    pub cache_gpu: Option<u64>,
    pub cache_ram: Option<u64>,
    pub compute_buffer: u64,
    pub vram_overhead: u64,
    pub ram_overhead: u64,
    /// RAM reserved by settings (`footprint.ram_settings`).
    pub ram_settings: u64,
    /// The Model's layer count, and how many of them go on the GPU.
    pub layers: Option<u64>,
    pub gpu_layers: Option<u64>,
    /// The Drafter (16): its weights and its own context cache, all on the
    /// Primary Device. `drafter_cache` is `None` when not estimable.
    pub drafter_weights: u64,
    pub drafter_cache: Option<u64>,
    /// The Vision Projector (17): its weights, on the Primary Device.
    pub projector_weights: u64,
    /// What couldn't be counted, in words, for the `estimate_incomplete`
    /// warning.
    pub incomplete: Vec<String>,
    /// Total offloadable expert bytes, from the Model's own GGUF header
    /// (`footprint.expert_tiering.expert_tensors`); 0 when the block is
    /// absent or disabled or matches nothing.
    pub expert_total_bytes: u64,
    /// The expert block's `min_gpu_bytes` floor (0 when absent/disabled).
    pub expert_min_gpu_bytes: u64,
}

impl Demand {
    /// Predicted VRAM across `devices` Devices: the weights and cache once,
    /// the compute buffer and the overhead on every Device.
    pub fn vram_on(&self, devices: usize) -> u64 {
        self.weights_gpu
            + self.cache_gpu.unwrap_or(0)
            + self.drafter_bytes()
            + self.projector_weights
            + (self.compute_buffer + self.vram_overhead) * devices.max(1) as u64
    }

    /// Place the demand on Devices by `shares` (fractions summing to 1,
    /// Primary first): each Device holds its share of the weights and of the
    /// context cache (all of the cache on the Primary Device when
    /// `cache_on_primary`), plus its own compute buffer and overhead. Shares
    /// are rounded per Device and the Primary Device takes what rounding
    /// leaves, so every byte is placed exactly once.
    pub fn place(&self, shares: &[f64], cache_on_primary: bool) -> Vec<Placed> {
        let split = |total: u64| -> Vec<u64> {
            let mut parts: Vec<u64> = shares
                .iter()
                .map(|s| (total as f64 * s).round() as u64)
                .collect();
            if let Some(first) = parts.first_mut() {
                let others: u64 = shares
                    .iter()
                    .skip(1)
                    .map(|s| (total as f64 * s).round() as u64)
                    .sum();
                *first = total.saturating_sub(others);
            }
            parts
        };
        let weights = split(self.weights_gpu);
        let cache = self.cache_gpu.map(|c| {
            if cache_on_primary {
                let mut v = vec![0; shares.len()];
                if let Some(first) = v.first_mut() {
                    *first = c;
                }
                v
            } else {
                split(c)
            }
        });
        (0..shares.len())
            .map(|i| Placed {
                weights: weights[i],
                cache: cache.as_ref().map(|c| c[i]),
                compute_buffer: self.compute_buffer,
                overhead: self.vram_overhead,
                drafter: if i == 0 { self.drafter_bytes() } else { 0 },
                projector: if i == 0 { self.projector_weights } else { 0 },
            })
            .collect()
    }

    /// The Drafter's weights and context cache.
    pub fn drafter_bytes(&self) -> u64 {
        self.drafter_weights + self.drafter_cache.unwrap_or(0)
    }

    /// Add a Drafter of `bytes` whose header gave `shape`: its weights, and
    /// its own context cache at the Profile's context length and cache
    /// types when the footprint model derives the cache from the Model's
    /// shape (`model_kv`). A `fixed_per_token` cache describes the target
    /// Model only, so the Drafter's is left out and said so.
    pub fn add_drafter(
        &mut self,
        m: &EngineManifest,
        values: &SettingValues,
        bytes: u64,
        shape: &ModelShape,
    ) {
        self.drafter_weights = bytes;
        self.drafter_cache = match m.footprint.context_cache.scaling {
            CacheScaling::ModelKv => context_cache(m, values, shape).map(|b| b.round() as u64),
            CacheScaling::FixedPerToken => None,
        };
        if self.drafter_cache.is_none() {
            self.incomplete
                .push("the Drafter's own context cache".into());
        }
    }

    /// Predicted system RAM, not counting integrated Devices.
    pub fn ram(&self) -> u64 {
        self.weights_ram + self.cache_ram.unwrap_or(0) + self.ram_overhead + self.ram_settings
    }
}

/// One Device's part of a [`Demand`] ([`Demand::place`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Placed {
    pub weights: u64,
    /// `None`: not estimable.
    pub cache: Option<u64>,
    pub compute_buffer: u64,
    pub overhead: u64,
    /// The Drafter, on the Primary Device only (16).
    pub drafter: u64,
    /// The Vision Projector, on the Primary Device only (17).
    pub projector: u64,
}

impl Placed {
    pub fn vram(&self) -> u64 {
        self.weights
            + self.cache.unwrap_or(0)
            + self.compute_buffer
            + self.overhead
            + self.drafter
            + self.projector
    }
}

/// The `fill_free_vram` rule: of `expert_total` offloadable expert bytes,
/// `min(expert_total, max(min_gpu_bytes, free_vram_remaining))` stay on the
/// GPU and the remainder goes to system RAM as Designed Offload.
pub fn expert_split(expert_total: u64, free_vram_remaining: u64, min_gpu_bytes: u64) -> (u64, u64) {
    let on_gpu = expert_total.min(free_vram_remaining.max(min_gpu_bytes));
    (on_gpu, expert_total - on_gpu)
}

/// `values` holds every setting (from `resolve_settings`), the context
/// length included.
pub fn demand(
    m: &EngineManifest,
    values: &SettingValues,
    model_bytes: u64,
    shape: &ModelShape,
) -> Demand {
    let fp = &m.footprint;
    let mut d = Demand {
        vram_overhead: fp.vram_overhead_bytes,
        ram_overhead: fp.ram_overhead_bytes,
        layers: shape.layers,
        ..Demand::default()
    };
    let setting = |id: &str| m.settings.iter().find(|s| s.id == id);
    let as_number = |v: &Value| -> Option<f64> {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
    };
    let number = |id: &str| -> Option<f64> {
        // EC-07: an option value that isn't a number — an `auto`-style
        // sentinel the Engine accepts as-is — is priced at the setting's
        // manifest default (the researched value); a numeric option value
        // ("1024") is parsed as itself.
        let raw = values.get(id);
        if let Some(v) = raw {
            as_number(v).or_else(|| setting(id).and_then(|s| as_number(&s.default)))
        } else {
            None
        }
    };

    // How much of the Model sits on the GPU.
    let gpu_share = match fp.gpu_layers_setting.as_deref().and_then(number) {
        None => {
            d.gpu_layers = shape.layers;
            1.0
        }
        Some(g) => {
            let g = g.max(0.0) as u64;
            match shape.layers {
                Some(n) => {
                    // At or above the layer count (e.g. a `999` maximum)
                    // means every layer.
                    let on_gpu = g.min(n);
                    d.gpu_layers = Some(on_gpu);
                    on_gpu as f64 / n as f64
                }
                None if g == 0 => {
                    d.gpu_layers = Some(0);
                    0.0
                }
                None => {
                    d.incomplete.push(
                        "the Model's header doesn't give its layer count, so every layer is assumed on the GPU"
                            .into(),
                    );
                    1.0
                }
            }
        }
    };
    let split = |bytes: f64| {
        let gpu = (bytes * gpu_share).round() as u64;
        (gpu, (bytes.round() as u64).saturating_sub(gpu))
    };
    // Tensors the Engine places itself (SPEC-A-8): the ones it keeps in
    // system RAM, and the output layer, on the GPU only above the layer
    // count. The rest of the weights follow the GPU-layers share.
    let bytes_of =
        |names: &[String]| -> u64 { names.iter().filter_map(|n| shape.tensor_bytes.get(n)).sum() };
    let host = (bytes_of(&fp.host_tensors) + fp.host_model_bytes).min(model_bytes);
    d.incomplete.extend(fp.unsourced.iter().cloned());
    let mut expert_total = 0u64;
    if let Some(t) = &fp.expert_tiering
        && t.enabled
    {
        expert_total = bytes_of(&t.expert_tensors);
        if expert_total == 0 {
            d.incomplete.push(
                "the Model's header matches no expert_tensors pattern, so the offloadable expert bytes are 0"
                    .into(),
            );
        }
    }
    let output = bytes_of(&fp.output_tensors).min(model_bytes - host);
    let output_on_gpu = match (
        fp.gpu_layers_setting.as_deref().and_then(number),
        shape.layers,
    ) {
        (Some(g), Some(n)) => g.max(0.0) as u64 > n,
        (Some(g), None) => g > 0.0,
        (None, _) => true,
    };
    let (layers_gpu, layers_ram) = split((model_bytes - host - output - expert_total) as f64);
    d.weights_gpu = layers_gpu + if output_on_gpu { output } else { 0 };
    d.weights_ram = layers_ram + host + if output_on_gpu { 0 } else { output };
    d.expert_total_bytes = expert_total;
    d.expert_min_gpu_bytes = fp
        .expert_tiering
        .as_ref()
        .map(|t| t.min_gpu_bytes)
        .unwrap_or(0);

    // The context cache.
    let c = &fp.context_cache;
    let context = context_tokens(m, values);
    let parallel = c
        .parallel_setting
        .as_deref()
        .and_then(number)
        .unwrap_or(1.0);
    let cache = match c.scaling {
        CacheScaling::FixedPerToken => {
            let per_token = c.bytes_per_token.unwrap_or(0) as f64;
            // Each cache type setting covers an equal part of the cache, at
            // its chosen cost against its default's.
            let ratios: Vec<f64> = c
                .cache_type_settings
                .iter()
                .filter_map(|id| {
                    let s = setting(id)?;
                    Some(bytes_per_element(s, values.get(id))? / bytes_per_element(s, None)?)
                })
                .collect();
            let ratio = if ratios.is_empty() {
                1.0
            } else {
                ratios.iter().sum::<f64>() / ratios.len() as f64
            };
            Some(per_token * ratio * context * parallel)
        }
        CacheScaling::ModelKv => match context_cache(m, values, shape) {
            Some(bytes) => Some(bytes),
            None => {
                d.incomplete.push(
                        "the context cache: the Model's header doesn't give its layers and attention heads"
                            .into(),
                    );
                None
            }
        },
    };
    if let Some(bytes) = cache {
        let (gpu, ram) = split(bytes);
        (d.cache_gpu, d.cache_ram) = (Some(gpu), Some(ram));
    }

    // The compute buffer.
    if let Some(cb) = &fp.compute_buffer {
        let mut bytes = cb.base_bytes as f64;
        for t in &cb.terms {
            if let Some(w) = &t.when {
                let now = match values.get(&w.setting) {
                    Some(Value::Bool(b)) => b.to_string(),
                    Some(Value::String(s)) => s.clone(),
                    _ => continue,
                };
                if !w.values.contains(&now) {
                    continue;
                }
            }
            let mut product = t.bytes;
            let mut missing = None;
            for q in &t.per {
                match number(q).or_else(|| shape.quantity(q)) {
                    Some(x) => product *= x,
                    None => missing = Some(q.clone()),
                }
            }
            match missing {
                None => bytes += product,
                Some(q) => d.incomplete.push(format!(
                    "part of the compute buffer: the Model's header doesn't give `{q}`"
                )),
            }
        }
        d.compute_buffer = bytes.round() as u64;
    }

    // System RAM reserved by settings.
    d.ram_settings = fp
        .ram_settings
        .iter()
        .filter_map(|r| number(&r.setting).map(|v| (v.max(0.0) * r.bytes_per_unit as f64) as u64))
        .sum();
    d
}

/// `model_kv`: the context cache of a Model of this shape at the chosen
/// context length, parallel requests and cache types. `None` when the
/// header or the cache types don't say enough.
fn context_cache(m: &EngineManifest, values: &SettingValues, shape: &ModelShape) -> Option<f64> {
    let c = &m.footprint.context_cache;
    let setting = |id: &str| m.settings.iter().find(|s| s.id == id);
    let number = |id: &str| values.get(id).and_then(Value::as_f64);
    let cost = |id: &str| setting(id).and_then(|s| bytes_per_element(s, values.get(id)));
    let parallel = c
        .parallel_setting
        .as_deref()
        .and_then(number)
        .unwrap_or(1.0);
    let ids = &c.cache_type_settings;
    let k = ids.first().and_then(|id| cost(id))?;
    let v = ids.get(1).or(ids.first()).and_then(|id| cost(id))?;
    let (k_rows, v_rows) = shape.kv_elements_per_token()?;
    Some((k_rows * k + v_rows * v) * context_tokens(m, values) * parallel)
}

/// The value of the context-length setting.
fn context_tokens(m: &EngineManifest, values: &SettingValues) -> f64 {
    let Some(ctx) = crate::catalog::launch::context_length_setting(m) else {
        return 0.0;
    };
    values.get(&ctx.id).and_then(Value::as_f64).unwrap_or(0.0)
}

/// What one cache element costs with `value` chosen (`None`: the default).
/// An option that doesn't say costs what the default option costs.
fn bytes_per_element(s: &Setting, value: Option<&Value>) -> Option<f64> {
    let option = |v: &str| s.options.iter().find(|o| o.value == v);
    let default = s.default.as_str().and_then(option)?.bytes_per_element;
    match value.and_then(Value::as_str).and_then(option) {
        Some(o) => o.bytes_per_element.or(default),
        None => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::launch::{SettingValues, resolve_settings};
    use crate::catalog::{Catalog, ManifestFile};

    const GIB: u64 = 1024 * 1024 * 1024;
    /// The Paiton 3-bit weights on disk: 108.5 GiB (HF card, \"Size on disk\").
    const WEIGHTS_ON_DISK: u64 = 217 * GIB / 2;
    /// The n-gram table, pinned in host RAM (HF card, Hardware requirements).
    const NGRAM_TABLE: u64 = 52_505_975_194;

    fn paiton() -> EngineManifest {
        let catalog = Catalog::load(&[ManifestFile::new(
            "paiton-flashnext.toml",
            include_str!("../../engines/paiton-flashnext.toml"),
        )]);
        let m = catalog
            .manifest("paiton-flashnext")
            .expect("the Paiton manifest is valid");
        (**m).clone()
    }

    fn values(m: &EngineManifest) -> SettingValues {
        resolve_settings(m, 98_304, &SettingValues::new(), &SettingValues::new())
            .expect("the default settings resolve")
    }

    #[test]
    fn the_n_gram_table_stays_in_host_ram_and_the_rest_of_the_weights_go_to_the_cards() {
        let m = paiton();
        let d = demand(&m, &values(&m), WEIGHTS_ON_DISK, &ModelShape::default());
        assert_eq!(d.weights_ram, NGRAM_TABLE);
        assert_eq!(d.weights_gpu, WEIGHTS_ON_DISK - NGRAM_TABLE);
        // Split evenly over two cards: about 29.8 GiB each before the
        // unsourced parts (the release's peak is 30.3-31.5 GiB per card).
        let per_card = d.place(&[0.5, 0.5], false);
        assert_eq!(per_card[0].weights + per_card[1].weights, d.weights_gpu);
    }

    #[test]
    fn the_engine_host_tables_are_the_ram_overhead_over_both_cards() {
        let m = paiton();
        let d = demand(&m, &values(&m), WEIGHTS_ON_DISK, &ModelShape::default());
        assert_eq!(d.ram_overhead, 59_055_800_320, "55 GiB, HF card");
        assert_eq!(d.ram(), NGRAM_TABLE + 59_055_800_320);
    }

    #[test]
    fn the_unsourced_terms_are_named_as_not_counted() {
        let m = paiton();
        let d = demand(&m, &values(&m), WEIGHTS_ON_DISK, &ModelShape::default());
        assert!(
            d.incomplete.iter().any(|s| s.contains("per-Device")),
            "{:?}",
            d.incomplete
        );
        assert!(
            d.incomplete.iter().any(|s| s.contains("compute buffer")),
            "{:?}",
            d.incomplete
        );
        assert!(
            d.incomplete.iter().any(|s| s.contains("context cache")),
            "{:?}",
            d.incomplete
        );
    }

    #[test]
    fn expert_split_fills_free_vram_up_to_the_total() {
        assert_eq!(expert_split(10 * GIB, 4 * GIB, 0), (4 * GIB, 6 * GIB));
        assert_eq!(expert_split(10 * GIB, 0, 0), (0, 10 * GIB));
        assert_eq!(expert_split(10 * GIB, GIB, 2 * GIB), (2 * GIB, 8 * GIB));
        assert_eq!(expert_split(GIB, 4 * GIB, 0), (GIB, 0));
        // The floor guards against dropping 100% of experts to RAM.
        assert_eq!(expert_split(3 * GIB, 0, 2 * GIB), (2 * GIB, GIB));
    }

    #[test]
    fn the_expert_total_comes_from_the_models_tensor_index() {
        let edited = include_str!("../../../dalinar-testkit/engines/fake-engine.toml").replace(
            "[footprint.context_cache]",
            "[footprint.expert_tiering]\nenabled = true\nexpert_tensors = [\"blk.0.ffn_up.weight\", \"blk.1.ffn_up.weight\"]\nmode = \"fill_free_vram\"\nmin_gpu_bytes = 0\n\n[footprint.context_cache]",
        );
        let catalog = Catalog::load(&[ManifestFile::new("fake-engine.toml", &edited)]);
        let m = catalog.manifest("fake-engine").expect("valid manifest");
        let mut shape = ModelShape::default();
        shape
            .tensor_bytes
            .insert("blk.0.ffn_up.weight".into(), 3 * GIB);
        shape
            .tensor_bytes
            .insert("blk.1.ffn_up.weight".into(), 2 * GIB);
        shape
            .tensor_bytes
            .insert("blk.2.ffn_up.weight".into(), 9 * GIB);
        let d = demand(m, &values(m), 5 * GIB, &shape);
        assert_eq!(d.expert_total_bytes, 5 * GIB);
    }

    #[test]
    fn the_n_gram_table_never_exceeds_a_smaller_model() {
        let m = paiton();
        let d = demand(&m, &values(&m), GIB, &ModelShape::default());
        assert_eq!(d.weights_ram, GIB);
        assert_eq!(d.weights_gpu, 0);
    }
    #[test]
    fn expert_patterns_matching_nothing_are_named_as_not_counted() {
        let edited = include_str!("../../../dalinar-testkit/engines/fake-engine.toml").replace(
            "[footprint.context_cache]",
            "[footprint.expert_tiering]\nenabled = true\nexpert_tensors = [\"blk.0.nope.weight\"]\nmode = \"fill_free_vram\"\n\n[footprint.context_cache]",
        );
        let catalog = Catalog::load(&[ManifestFile::new("fake-engine.toml", &edited)]);
        let m = catalog.manifest("fake-engine").expect("valid manifest");
        let mut shape = ModelShape::default();
        shape.tensor_bytes.insert("blk.0.nope.weight".into(), 0);
        let d = demand(m, &values(m), 5 * GIB, &shape);
        assert_eq!(d.expert_total_bytes, 0);
        assert!(
            d.incomplete
                .iter()
                .any(|s| s.contains("no expert_tensors pattern")),
            "expected an honest not-counted note: {:?}",
            d.incomplete
        );
    }
}
