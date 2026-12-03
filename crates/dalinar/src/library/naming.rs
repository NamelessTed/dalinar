//! What a Model file's name says about it: shards, sidecars, quantization.
//!
//! Shared by Model Source search (repo file lists) and the Model Library
//! (downloaded and, later, imported files).

/// `Q8_0/Qwen3.6-27B-Q8_0-00001-of-00002.gguf` →
/// `("Q8_0/Qwen3.6-27B-Q8_0.gguf", Some((1, 2)))`. Unsharded paths come back
/// unchanged with `None`.
pub fn split_shard(path: &str) -> (String, Option<(u32, u32)>) {
    let suffix = if strip_suffix_ci(path, ".gguf").is_some() {
        ".gguf"
    } else if strip_suffix_ci(path, ".safetensors").is_some() {
        ".safetensors"
    } else {
        return (path.to_owned(), None);
    };
    let stem = strip_suffix_ci(path, suffix).unwrap();
    // "-NNNNN-of-NNNNN" is 15 bytes.
    if stem.len() > 15 && stem.is_char_boundary(stem.len() - 15) {
        let (base, tail) = stem.split_at(stem.len() - 15);
        let b = tail.as_bytes();
        let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
        if b[0] == b'-' && digits(1..6) && &tail[6..10] == "-of-" && digits(10..15) {
            let no = tail[1..6].parse().unwrap_or(0);
            let count = tail[10..15].parse().unwrap_or(0);
            return (format!("{base}{suffix}"), Some((no, count)));
        }
    }
    (path.to_owned(), None)
}

/// The file name without directories and without `.gguf` / `.safetensors`
/// (or Radiance's `.rad`).
pub fn model_name(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    strip_suffix_ci(base, ".gguf")
        .or_else(|| strip_suffix_ci(base, ".safetensors"))
        .or_else(|| strip_suffix_ci(base, ".rad"))
        .unwrap_or(base)
        .to_owned()
}

pub fn is_gguf(path: &str) -> bool {
    strip_suffix_ci(path, ".gguf").is_some()
}

/// A safetensors Model file (24): vLLM reads safetensors repos, not files.
pub fn is_safetensors(path: &str) -> bool {
    strip_suffix_ci(path, ".safetensors").is_some()
}

/// A Radiance container file (49): self-contained — its header carries
/// the architecture (`library/radfile.rs`), so one file is one Model.
pub fn is_rad(path: &str) -> bool {
    strip_suffix_ci(path, ".rad").is_some()
}

/// The small files a safetensors Model needs next to its shards to load
/// (`config.json`, the tokenizer, the generation config, the shard index,
/// chat template, custom code): non-hidden text-ish files. READMEs, images
/// and other weight formats are not (SPEC-C-1, SPEC-B-3).
pub fn is_support_file(path: &str) -> bool {
    const KINDS: [&str; 6] = [".json", ".txt", ".model", ".jinja", ".tiktoken", ".py"];
    let base = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    !base.starts_with('.') && KINDS.iter().any(|k| base.ends_with(k))
}

/// GGUF files that ship next to a Model but are not Models themselves:
/// Vision Projectors (`mmproj*`), MTP draft heads (`mtp-*`) and importance
/// matrices (`imatrix*`).
pub fn is_sidecar(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    base.starts_with("mmproj") || base.starts_with("mtp-") || base.contains("imatrix")
}

/// A Vision Projector file (`mmproj*`): the sidecar that lets a
/// vision-capable Model read pictures (17).
pub fn is_projector(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase()
        .starts_with("mmproj")
}

/// The quantization label in a Model file name, e.g. `Q4_K_M`, `IQ4_XS`,
/// `UD-Q3_K_XL`, `BF16`. Vendor prefixes like Unsloth's `UD-` are kept
/// because the file metadata does not carry them.
pub fn quantization_from_name(name: &str) -> Option<String> {
    let (unsharded, _) = split_shard(name);
    let stem = model_name(&unsharded);
    let tokens: Vec<&str> = stem.split(['-', '.']).collect();
    for (i, t) in tokens.iter().enumerate().rev() {
        if is_quant_token(t) {
            let q = t.to_ascii_uppercase();
            if i > 0 && tokens[i - 1].eq_ignore_ascii_case("UD") {
                return Some(format!("UD-{q}"));
            }
            return Some(q);
        }
    }
    None
}

fn is_quant_token(t: &str) -> bool {
    const EXACT: [&str; 10] = [
        "F32",
        "F16",
        "BF16",
        "FP16",
        "FP32",
        "FP8",
        "F8_E4M3",
        "MXFP4",
        "MXFP4_MOE",
        "NVFP4",
    ];
    let u = t.to_ascii_uppercase();
    if EXACT.contains(&u.as_str()) {
        return true;
    }
    ["IQ", "TQ", "Q"].iter().any(|p| {
        u.strip_prefix(p).is_some_and(|rest| {
            rest.starts_with(|c: char| c.is_ascii_digit())
                && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    })
}

/// GGUF `general.file_type` (llama.cpp `llama_ftype`) as a label.
pub fn file_type_name(ftype: u64) -> String {
    let name = match ftype {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        7 => "Q8_0",
        8 => "Q5_0",
        9 => "Q5_1",
        10 => "Q2_K",
        11 => "Q3_K_S",
        12 => "Q3_K_M",
        13 => "Q3_K_L",
        14 => "Q4_K_S",
        15 => "Q4_K_M",
        16 => "Q5_K_S",
        17 => "Q5_K_M",
        18 => "Q6_K",
        19 => "IQ2_XXS",
        20 => "IQ2_XS",
        21 => "Q2_K_S",
        22 => "IQ3_XS",
        23 => "IQ3_XXS",
        24 => "IQ1_S",
        25 => "IQ4_NL",
        26 => "IQ3_S",
        27 => "IQ3_M",
        28 => "IQ2_S",
        29 => "IQ2_M",
        30 => "IQ4_XS",
        31 => "IQ1_M",
        32 => "BF16",
        36 => "TQ1_0",
        37 => "TQ2_0",
        38 => "MXFP4_MOE",
        39 => "NVFP4",
        40 => "Q1_0",
        41 => "Q2_0",
        42 => "F8_E4M3",
        other => return format!("ftype {other}"),
    };
    name.to_owned()
}

fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let n = s.len().checked_sub(suffix.len())?;
    (s.is_char_boundary(n) && s[n..].eq_ignore_ascii_case(suffix)).then(|| &s[..n])
}
