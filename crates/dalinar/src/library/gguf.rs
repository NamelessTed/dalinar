//! GGUF header reader: the metadata key/values at the start of a GGUF file.
//!
//! Spec: <https://github.com/ggml-org/ggml/blob/master/docs/gguf.md>.
//! Little-endian; `magic "GGUF"`, `u32 version` (2 and 3 supported),
//! `u64 tensor_count`, `u64 kv_count`, then the KVs. Arrays (tokenizer
//! vocabularies, several MB) are skipped without being stored.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub enum GgufValue {
    Uint(u64),
    Int(i64),
    Float(f64),
    Bool(bool),
    String(String),
    /// An array; only its length is kept.
    Array {
        len: u64,
    },
    /// A short array of integers (at most [`MAX_KEPT_INT_ARRAY`] elements),
    /// kept whole: per-layer values such as `<arch>.attention.head_count_kv`
    /// on Models whose layers differ.
    IntArray(Vec<i64>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct GgufHeader {
    pub version: u32,
    pub tensor_count: u64,
    pub metadata: BTreeMap<String, GgufValue>,
}

impl GgufHeader {
    pub fn string(&self, key: &str) -> Option<&str> {
        match self.metadata.get(key) {
            Some(GgufValue::String(s)) => Some(s),
            _ => None,
        }
    }

    pub fn uint(&self, key: &str) -> Option<u64> {
        match self.metadata.get(key) {
            Some(GgufValue::Uint(v)) => Some(*v),
            Some(GgufValue::Int(v)) => u64::try_from(*v).ok(),
            _ => None,
        }
    }

    /// An integer per layer: a kept integer array as is, or a scalar
    /// repeated `layers` times. `None` when absent or negative.
    pub fn uint_per_layer(&self, key: &str, layers: u64) -> Option<Vec<u64>> {
        match self.metadata.get(key) {
            Some(GgufValue::IntArray(v)) => v.iter().map(|x| u64::try_from(*x).ok()).collect(),
            _ => self.uint(key).map(|v| vec![v; layers as usize]),
        }
    }

    /// The length of an array value (e.g. `tokenizer.ggml.tokens`).
    pub fn array_len(&self, key: &str) -> Option<u64> {
        match self.metadata.get(key) {
            Some(GgufValue::Array { len }) => Some(*len),
            Some(GgufValue::IntArray(v)) => Some(v.len() as u64),
            _ => None,
        }
    }

    /// `general.architecture`, e.g. `qwen3`, `llama`, `clip`.
    pub fn architecture(&self) -> Option<&str> {
        self.string("general.architecture")
    }

    /// `general.file_type` (llama.cpp `llama_ftype`).
    pub fn file_type(&self) -> Option<u64> {
        self.uint("general.file_type")
    }
}

#[derive(Debug)]
pub enum GgufError {
    NotGguf,
    UnsupportedVersion(u32),
    Malformed(&'static str),
    Io(io::Error),
}

impl std::fmt::Display for GgufError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GgufError::NotGguf => f.write_str("not a GGUF file"),
            GgufError::UnsupportedVersion(v) => write!(f, "unsupported GGUF version {v}"),
            GgufError::Malformed(what) => write!(f, "malformed GGUF header: {what}"),
            GgufError::Io(e) => write!(f, "reading GGUF header: {e}"),
        }
    }
}

impl std::error::Error for GgufError {}

impl From<io::Error> for GgufError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            GgufError::Malformed("file ends inside the header")
        } else {
            GgufError::Io(e)
        }
    }
}

/// Whether the Model carries multi-token-prediction (MTP / NextN) layers:
/// `<arch>.nextn_predict_layers` above zero, the key llama.cpp's converter
/// writes for them. Such a Model can use an MTP Speculative Method without a
/// separate Drafter (16).
pub fn has_mtp_layers(h: &GgufHeader) -> bool {
    h.architecture()
        .and_then(|a| h.uint(&format!("{a}.nextn_predict_layers")))
        .is_some_and(|n| n > 0)
}

/// Read the header of the GGUF file at `path`.
/// A GGUF that ships next to a Model but is not one, by its own header
/// (STD-12): `general.type` `mmproj` (a Vision Projector), `imatrix` or
/// `adapter` (LoRA), or a `clip` vision encoder. Engine-neutral, unlike
/// file names.
pub fn is_sidecar(h: &GgufHeader) -> bool {
    matches!(
        h.string("general.type"),
        Some("mmproj" | "imatrix" | "adapter")
    ) || h.architecture() == Some("clip")
}

/// Each tensor's data size in bytes, from the tensor index after the
/// header (SPEC-A-8). Sizes are the gaps between data offsets (the last
/// one runs to the end of the file), so no table of quantization block
/// sizes is needed; alignment padding is counted with the tensor before.
pub fn tensor_sizes(path: &Path) -> Result<BTreeMap<String, u64>, GgufError> {
    read_with_tensors(path).map(|(_, sizes)| sizes)
}

/// The header and [`tensor_sizes`] in one pass over the file.
pub fn read_with_tensors(path: &Path) -> Result<(GgufHeader, BTreeMap<String, u64>), GgufError> {
    let file_len = std::fs::metadata(path)?.len();
    let mut r = Counting {
        inner: BufReader::with_capacity(1 << 20, File::open(path)?),
        read: 0,
    };
    let header = read_header(&mut r)?;
    if header.tensor_count > MAX_TENSORS {
        return Err(GgufError::Malformed("too many tensors"));
    }
    let mut infos: Vec<(String, u64)> = Vec::with_capacity(header.tensor_count as usize);
    for _ in 0..header.tensor_count {
        let len = u64_le(&mut r)?;
        if len > MAX_KEY {
            return Err(GgufError::Malformed("tensor name too long"));
        }
        let name = String::from_utf8(read_vec(&mut r, len)?)
            .map_err(|_| GgufError::Malformed("tensor name is not UTF-8"))?;
        let dims = u32_le(&mut r)?;
        if dims > 8 {
            return Err(GgufError::Malformed("tensor has too many dimensions"));
        }
        skip(&mut r, u64::from(dims) * 8)?;
        let _type = u32_le(&mut r)?;
        let offset = u64_le(&mut r)?;
        infos.push((name, offset));
    }
    let align = header
        .uint("general.alignment")
        .filter(|a| *a > 0)
        .unwrap_or(32);
    let data_start = r.read.div_ceil(align) * align;
    let mut by_offset: Vec<u64> = infos.iter().map(|(_, o)| *o).collect();
    by_offset.sort_unstable();
    by_offset.dedup();
    let data_len = file_len.saturating_sub(data_start);
    let sizes = infos
        .into_iter()
        .map(|(name, offset)| {
            let end = by_offset
                .iter()
                .find(|o| **o > offset)
                .copied()
                .unwrap_or(data_len);
            (name, end.saturating_sub(offset))
        })
        .collect();
    Ok((header, sizes))
}

const MAX_TENSORS: u64 = 1 << 20;

/// A reader that knows how far it got (where the tensor data starts).
struct Counting<R> {
    inner: R,
    read: u64,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        Ok(n)
    }
}

pub fn read_file(path: &Path) -> Result<GgufHeader, GgufError> {
    read_header(&mut BufReader::with_capacity(1 << 20, File::open(path)?))
}

const MAX_KVS: u64 = 1 << 20;
const MAX_KEY: u64 = 65_535;
/// Longer string values (none of the keys Dalinar reads) are skipped.
const MAX_KEPT_STRING: u64 = 1 << 20;
/// Integer arrays up to this long are kept (per-layer values); longer ones
/// (tokenizer token types) only keep their length.
pub const MAX_KEPT_INT_ARRAY: u64 = 4096;

pub fn read_header(r: &mut impl Read) -> Result<GgufHeader, GgufError> {
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    if &magic != b"GGUF" {
        return Err(GgufError::NotGguf);
    }
    let version = u32_le(r)?;
    if !(2..=3).contains(&version) {
        return Err(GgufError::UnsupportedVersion(version));
    }
    let tensor_count = u64_le(r)?;
    let kv_count = u64_le(r)?;
    if kv_count > MAX_KVS {
        return Err(GgufError::Malformed("too many metadata keys"));
    }
    let mut metadata = BTreeMap::new();
    for _ in 0..kv_count {
        let len = u64_le(r)?;
        if len > MAX_KEY {
            return Err(GgufError::Malformed("metadata key too long"));
        }
        let key = String::from_utf8(read_vec(r, len)?)
            .map_err(|_| GgufError::Malformed("metadata key is not UTF-8"))?;
        let ty = u32_le(r)?;
        if let Some(value) = read_value(r, ty)? {
            metadata.insert(key, value);
        }
    }
    Ok(GgufHeader {
        version,
        tensor_count,
        metadata,
    })
}

/// Read one value of type `ty`; `None` when it was skipped.
fn read_value(r: &mut impl Read, ty: u32) -> Result<Option<GgufValue>, GgufError> {
    let v = match ty {
        0 => GgufValue::Uint(u64::from(bytes::<1>(r)?[0])),
        1 => GgufValue::Int(i64::from(i8::from_le_bytes(bytes(r)?))),
        2 => GgufValue::Uint(u64::from(u16::from_le_bytes(bytes(r)?))),
        3 => GgufValue::Int(i64::from(i16::from_le_bytes(bytes(r)?))),
        4 => GgufValue::Uint(u64::from(u32_le(r)?)),
        5 => GgufValue::Int(i64::from(i32::from_le_bytes(bytes(r)?))),
        6 => GgufValue::Float(f64::from(f32::from_le_bytes(bytes(r)?))),
        7 => GgufValue::Bool(bytes::<1>(r)?[0] != 0),
        8 => {
            let len = u64_le(r)?;
            if len > MAX_KEPT_STRING {
                skip(r, len)?;
                return Ok(None);
            }
            match String::from_utf8(read_vec(r, len)?) {
                Ok(s) => GgufValue::String(s),
                Err(_) => return Ok(None),
            }
        }
        9 => {
            let elem = u32_le(r)?;
            let len = u64_le(r)?;
            let integer = matches!(elem, 0..=5 | 10 | 11);
            if integer && len <= MAX_KEPT_INT_ARRAY {
                let mut values = Vec::with_capacity(len as usize);
                for _ in 0..len {
                    match read_value(r, elem)? {
                        Some(GgufValue::Uint(v)) => {
                            values.push(i64::try_from(v).unwrap_or(i64::MAX))
                        }
                        Some(GgufValue::Int(v)) => values.push(v),
                        _ => return Err(GgufError::Malformed("integer array element")),
                    }
                }
                GgufValue::IntArray(values)
            } else {
                skip_array(r, elem, len)?;
                GgufValue::Array { len }
            }
        }
        10 => GgufValue::Uint(u64_le(r)?),
        11 => GgufValue::Int(i64::from_le_bytes(bytes(r)?)),
        12 => GgufValue::Float(f64::from_le_bytes(bytes(r)?)),
        _ => return Err(GgufError::Malformed("unknown metadata value type")),
    };
    Ok(Some(v))
}

fn skip_array(r: &mut impl Read, elem: u32, len: u64) -> Result<(), GgufError> {
    let fixed = match elem {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4..=6 => Some(4),
        10..=12 => Some(8),
        _ => None,
    };
    match (fixed, elem) {
        (Some(size), _) => {
            let total = len
                .checked_mul(size)
                .ok_or(GgufError::Malformed("array too large"))?;
            skip(r, total)
        }
        (None, 8) => {
            for _ in 0..len {
                let n = u64_le(r)?;
                skip(r, n)?;
            }
            Ok(())
        }
        (None, 9) => {
            for _ in 0..len {
                let inner = u32_le(r)?;
                let n = u64_le(r)?;
                skip_array(r, inner, n)?;
            }
            Ok(())
        }
        _ => Err(GgufError::Malformed("unknown array element type")),
    }
}

fn skip(r: &mut impl Read, n: u64) -> Result<(), GgufError> {
    let copied = io::copy(&mut r.take(n), &mut io::sink())?;
    if copied < n {
        return Err(GgufError::Malformed("file ends inside the header"));
    }
    Ok(())
}

fn read_vec(r: &mut impl Read, len: u64) -> Result<Vec<u8>, GgufError> {
    let mut v = Vec::with_capacity(len.min(1 << 16) as usize);
    r.take(len).read_to_end(&mut v)?;
    if (v.len() as u64) < len {
        return Err(GgufError::Malformed("file ends inside the header"));
    }
    Ok(v)
}

fn bytes<const N: usize>(r: &mut impl Read) -> Result<[u8; N], GgufError> {
    let mut b = [0u8; N];
    r.read_exact(&mut b)?;
    Ok(b)
}

fn u32_le(r: &mut impl Read) -> Result<u32, GgufError> {
    Ok(u32::from_le_bytes(bytes(r)?))
}

fn u64_le(r: &mut impl Read) -> Result<u64, GgufError> {
    Ok(u64::from_le_bytes(bytes(r)?))
}

#[cfg(test)]
mod real_file {
    /// Opt-in check against a real GGUF (`DALINAR_REAL_GGUF=<path>`): the
    /// tensor sizes add up to the data section and the embeddings are there.
    #[test]
    #[ignore = "needs a real GGUF file"]
    fn tensor_sizes_of_a_real_gguf() {
        let path = std::path::PathBuf::from(std::env::var("DALINAR_REAL_GGUF").unwrap());
        let sizes = super::tensor_sizes(&path).unwrap();
        let h = super::read_file(&path).unwrap();
        let total: u64 = sizes.values().sum();
        let len = std::fs::metadata(&path).unwrap().len();
        eprintln!(
            "{} tensors, {total} of {len} bytes; token_embd {:?}, output {:?}; arch {:?}",
            sizes.len(),
            sizes.get("token_embd.weight"),
            sizes.get("output.weight"),
            h.architecture()
        );
        assert_eq!(sizes.len() as u64, h.tensor_count);
        assert!(total <= len && total > len * 9 / 10);
    }
}
