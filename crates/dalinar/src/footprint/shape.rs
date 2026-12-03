//! A Model's shape as the Footprint Estimator needs it, read from the
//! Model's own header (GGUF today): layer count, attention heads, head
//! sizes, vocabulary size.
//!
//! Keys (llama.cpp `gguf-py` `Keys`, research/huggingface.md): every
//! per-architecture key is prefixed with `general.architecture`, e.g.
//! `llama.block_count`. `attention.head_count_kv` may be one number or one
//! per layer (hybrid Models give recurrent layers 0 KV heads); it defaults to
//! `attention.head_count`. Hybrid Models with one scalar instead say which
//! layers are attention with `full_attention_interval` (Qwen3.5/3.6). `attention.key_length` / `value_length` default
//! to `embedding_length / head_count`.

use crate::library::gguf::GgufHeader;

/// What the header says; `None` = the header doesn't say.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelShape {
    pub layers: Option<u64>,
    pub embedding_length: Option<u64>,
    pub feed_forward_length: Option<u64>,
    /// Per layer.
    pub head_count: Option<Vec<u64>>,
    /// Per layer.
    pub head_count_kv: Option<Vec<u64>>,
    pub key_length: Option<u64>,
    pub value_length: Option<u64>,
    pub vocab_size: Option<u64>,
    /// Each tensor's data size by GGUF name (all of the Model's files), for
    /// the manifest's `host_tensors` / `output_tensors` (SPEC-A-8). Empty
    /// when the tensor index wasn't read.
    pub tensor_bytes: std::collections::BTreeMap<String, u64>,
}

impl ModelShape {
    /// A shape declared as data (an Engine Manifest's `kv_shape`, 28):
    /// only what the context cache needs.
    pub fn from_kv_shape(k: crate::catalog::manifest::KvShape) -> Self {
        Self {
            layers: Some(k.layers),
            head_count_kv: Some(vec![k.head_count_kv; k.layers as usize]),
            key_length: Some(k.key_length),
            value_length: Some(k.value_length),
            ..Self::default()
        }
    }

    pub fn from_gguf(h: &GgufHeader) -> Self {
        let Some(arch) = h.architecture() else {
            return Self::default();
        };
        let key = |k: &str| format!("{arch}.{k}");
        let layers = h.uint(&key("block_count")).filter(|n| *n > 0);
        let per_layer = |k: &str| {
            layers.and_then(|n| h.uint_per_layer(&key(k), n).filter(|v| v.len() as u64 == n))
        };
        let head_count = per_layer("attention.head_count");
        let mut head_count_kv = per_layer("attention.head_count_kv").or_else(|| head_count.clone());
        // Hybrid attention/recurrent Models (Qwen3-Next, Qwen3.5/3.6:
        // `qwen3next`, `qwen35`, `qwen35moe`) give one KV head count for
        // all layers and say that only every `full_attention_interval`-th
        // layer is attention; llama.cpp marks layer `i` recurrent unless
        // `(i + 1) % interval == 0`. Recurrent layers hold no KV cache
        // (SPEC-A-1).
        if let (Some(kv), Some(interval)) = (
            head_count_kv.as_mut(),
            h.uint(&key("full_attention_interval")).filter(|n| *n > 0),
        ) {
            for (i, heads) in kv.iter_mut().enumerate() {
                if !(i as u64 + 1).is_multiple_of(interval) {
                    *heads = 0;
                }
            }
        }
        Self {
            layers,
            embedding_length: h.uint(&key("embedding_length")),
            feed_forward_length: h.uint(&key("feed_forward_length")),
            head_count_kv,
            head_count,
            key_length: h.uint(&key("attention.key_length")),
            value_length: h.uint(&key("attention.value_length")),
            vocab_size: h.array_len("tokenizer.ggml.tokens"),
            tensor_bytes: Default::default(),
        }
    }

    /// Σ over layers of the K row and the V row (KV heads × head size):
    /// the elements one token of context adds to each half of the cache.
    pub fn kv_elements_per_token(&self) -> Option<(f64, f64)> {
        let kv = self.head_count_kv.as_ref()?;
        let heads = self.head_count.as_ref();
        let (mut k, mut v) = (0.0, 0.0);
        for (i, &kv_heads) in kv.iter().enumerate() {
            if kv_heads == 0 {
                continue; // a recurrent layer: no KV cache
            }
            let default_len = || {
                let h = *heads?.get(i)?;
                (h > 0).then(|| self.embedding_length.map(|e| e / h))?
            };
            let k_len = self.key_length.or_else(default_len)?;
            let v_len = self.value_length.or_else(default_len)?;
            k += (kv_heads * k_len) as f64;
            v += (kv_heads * v_len) as f64;
        }
        Some((k, v))
    }

    /// A Model quantity named in a compute-buffer term
    /// (`catalog::manifest::MODEL_QUANTITIES`). Per-layer values give their
    /// largest layer.
    pub fn quantity(&self, name: &str) -> Option<f64> {
        let max = |v: &Option<Vec<u64>>| v.as_ref().and_then(|v| v.iter().max().copied());
        let n = match name {
            "model.layers" => self.layers,
            "model.embedding_length" => self.embedding_length,
            "model.feed_forward_length" => self.feed_forward_length,
            "model.head_count" => max(&self.head_count),
            "model.head_count_kv" => max(&self.head_count_kv),
            "model.vocab_size" => self.vocab_size,
            _ => None,
        };
        n.map(|n| n as f64)
    }
}
