//! Tiny but valid GGUF files for the fake Model Source.
//!
//! Only the header matters to Dalinar (format, architecture, quantization),
//! so the "tensor data" is filler bytes. Layout per the GGUF spec:
//! magic, version, tensor count, KV count, KVs; everything little-endian.

/// A GGUF metadata value.
#[derive(Debug, Clone)]
pub enum Value {
    U32(u32),
    U64(u64),
    F32(f32),
    Bool(bool),
    Str(String),
    /// An array of strings (like `tokenizer.ggml.tokens`).
    StrArray(Vec<String>),
    /// An array of INT32, as `gguf-py` writes per-layer values (e.g.
    /// `<arch>.attention.head_count_kv` on hybrid Models).
    I32Array(Vec<i32>),
}

#[derive(Debug, Clone)]
pub struct Gguf {
    kvs: Vec<(String, Value)>,
    filler: usize,
    /// Named tensors and their data sizes, laid out after the header
    /// (32-byte aligned, as llama.cpp writes them).
    tensors: Vec<(String, usize)>,
}

/// A GGUF file with `general.architecture = arch` and 4 KiB of filler.
pub fn gguf(arch: &str) -> Gguf {
    Gguf {
        kvs: vec![],
        filler: 4096,
        tensors: vec![],
    }
    .str("general.architecture", arch)
}

/// A GGUF whose header states no architecture at all (a hand-merged file
/// that lost `general.architecture`): valid, but Dalinar can't say which
/// architecture it is — the shape a Model-predicate conflict side must
/// leave un-decided.
pub fn gguf_without_architecture() -> Gguf {
    Gguf {
        kvs: vec![],
        filler: 4096,
        tensors: vec![],
    }
}

impl Gguf {
    pub fn kv(mut self, key: &str, value: Value) -> Self {
        self.kvs.push((key.to_owned(), value));
        self
    }

    pub fn str(self, key: &str, value: &str) -> Self {
        self.kv(key, Value::Str(value.to_owned()))
    }

    pub fn u32(self, key: &str, value: u32) -> Self {
        self.kv(key, Value::U32(value))
    }

    /// A vocabulary of `n` tokens (`tokenizer.ggml.tokens`), which is how a
    /// GGUF says its vocabulary size.
    pub fn vocab(self, n: usize) -> Self {
        self.kv(
            "tokenizer.ggml.tokens",
            Value::StrArray((0..n).map(|i| format!("t{i}")).collect()),
        )
    }

    /// `general.name`
    pub fn name(self, name: &str) -> Self {
        self.str("general.name", name)
    }

    /// `general.file_type` (llama.cpp `llama_ftype`, e.g. 15 = Q4_K_M).
    pub fn file_type(self, ftype: u32) -> Self {
        self.u32("general.file_type", ftype)
    }

    /// Bytes of fake tensor data after the header (changes the file size).
    pub fn filler(mut self, bytes: usize) -> Self {
        self.filler = bytes;
        self
    }

    /// A tensor named `name` with `bytes` of data. With tensors, the file is
    /// header, tensor infos, then their data (the filler is not used).
    pub fn tensor(mut self, name: &str, bytes: usize) -> Self {
        self.tensors.push((name.to_owned(), bytes));
        self.filler = 0;
        self
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"GGUF");
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&(self.tensors.len() as u64).to_le_bytes());
        b.extend_from_slice(&(self.kvs.len() as u64).to_le_bytes());
        for (k, v) in &self.kvs {
            put_str(&mut b, k);
            match v {
                Value::U32(x) => {
                    b.extend_from_slice(&4u32.to_le_bytes());
                    b.extend_from_slice(&x.to_le_bytes());
                }
                Value::U64(x) => {
                    b.extend_from_slice(&10u32.to_le_bytes());
                    b.extend_from_slice(&x.to_le_bytes());
                }
                Value::F32(x) => {
                    b.extend_from_slice(&6u32.to_le_bytes());
                    b.extend_from_slice(&x.to_le_bytes());
                }
                Value::Bool(x) => {
                    b.extend_from_slice(&7u32.to_le_bytes());
                    b.push(u8::from(*x));
                }
                Value::Str(s) => {
                    b.extend_from_slice(&8u32.to_le_bytes());
                    put_str(&mut b, s);
                }
                Value::I32Array(items) => {
                    b.extend_from_slice(&9u32.to_le_bytes());
                    b.extend_from_slice(&5u32.to_le_bytes());
                    b.extend_from_slice(&(items.len() as u64).to_le_bytes());
                    for x in items {
                        b.extend_from_slice(&x.to_le_bytes());
                    }
                }
                Value::StrArray(items) => {
                    b.extend_from_slice(&9u32.to_le_bytes());
                    b.extend_from_slice(&8u32.to_le_bytes());
                    b.extend_from_slice(&(items.len() as u64).to_le_bytes());
                    for s in items {
                        put_str(&mut b, s);
                    }
                }
            }
        }
        // Tensor infos: name, one dimension (its byte count, as I8), type,
        // offset into the 32-byte aligned data section.
        let align = |n: usize| n.div_ceil(32) * 32;
        let mut offset = 0usize;
        for (name, size) in &self.tensors {
            put_str(&mut b, name);
            b.extend_from_slice(&1u32.to_le_bytes());
            b.extend_from_slice(&(*size as u64).to_le_bytes());
            b.extend_from_slice(&24u32.to_le_bytes()); // GGML_TYPE_I8
            b.extend_from_slice(&(offset as u64).to_le_bytes());
            offset += align(*size);
        }
        if !self.tensors.is_empty() {
            b.resize(align(b.len()), 0);
            for (i, (_, size)) in self.tensors.iter().enumerate() {
                let start = b.len();
                b.extend((0..*size).map(|j| ((i + j) % 251) as u8));
                if i + 1 < self.tensors.len() {
                    b.resize(start + align(*size), 0);
                }
            }
        }
        // Deterministic filler so equal builders give equal files.
        b.extend((0..self.filler).map(|i| (i % 251) as u8));
        b
    }
}

fn put_str(b: &mut Vec<u8>, s: &str) {
    b.extend_from_slice(&(s.len() as u64).to_le_bytes());
    b.extend_from_slice(s.as_bytes());
}

/// A minimal RAD2 `.rad` container whose header states architecture `arch`
/// (49): the fixed `RadFileHeader` layout of `abi/rad_format.h` in the radiance
/// repo — magic `RAD1`, u32 version 2, u64 file size, then interned-string
/// offsets: `arch_id` at byte 16 (0: offset 0 into the blob), `str_off` = 72.
/// Dalinar now reads this header (`library/radfile.rs`), so the fakes carry
/// real architecture ids, padded like the GGUF fakes.
pub fn rad_container(arch: &str) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"RAD1");
    b.extend_from_slice(&2u32.to_le_bytes());
    b.extend_from_slice(&(6_000u64).to_le_bytes()); // file_bytes
    b.extend_from_slice(&0u64.to_le_bytes()); // arch_id: 0, the blob's start
    b.extend_from_slice(&0u64.to_le_bytes()); // model_name
    b.extend_from_slice(&0u64.to_le_bytes()); // quant
    b.extend_from_slice(&0u64.to_le_bytes()); // recipe
    b.extend_from_slice(&0u64.to_le_bytes()); // created_by
    b.extend_from_slice(&(72u64).to_le_bytes()); // str_off
    b.extend_from_slice(&((arch.len() + 1) as u64).to_le_bytes()); // str_bytes
    b.extend_from_slice(arch.as_bytes());
    b.push(0); // the string blob: NUL-terminated
    b.resize(6_000, 0x5a);
    b
}
