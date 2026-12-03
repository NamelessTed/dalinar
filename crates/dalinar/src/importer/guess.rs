//! Guessing the Model Family an imported file belongs to, from the file
//! metadata and its name.
//!
//! Evidence, strongest first: the name already carries an org
//! (`Qwen/Qwen3.6-27B`), or the GGUF `general.name` and the file name agree
//! on a base model. An org that is only implied by convention is made up as
//! `local/…` and the guess is flagged for confirmation — a wrong Family
//! would group the Model with siblings it has nothing to do with.

use crate::library::naming;

use super::view::FamilyGuess;

/// Guess the Family of an imported Model file.
///
/// * `model_name` — the file name without extension (and shard suffix).
/// * `header_name` — the GGUF `general.name`, when present.
/// * `known` — Families already in the Library; a base model matching one
///   of them is a confident answer, not a guess worth asking about.
pub fn guess_family(
    model_name: &str,
    header_name: Option<&str>,
    known: &[FamilyGuess],
) -> FamilyGuess {
    // The header names the underlying model; the file name must at least
    // not contradict it.
    let from_name = strip_quant(model_name);
    let base = match header_name.map(strip_quant) {
        Some(h) if !h.is_empty() => h,
        _ => from_name.clone(),
    };
    let base = if base.is_empty() {
        model_name.to_owned()
    } else {
        base
    };

    // A Library Family for this exact base model: the import joins it.
    if let Some(family) = known.iter().find(|f| {
        let tail = f.id.rsplit('/').next().unwrap_or(&f.id);
        tail.eq_ignore_ascii_case(&base) || f.name.eq_ignore_ascii_case(&base)
    }) {
        return FamilyGuess {
            id: family.id.clone(),
            name: family.name.clone(),
            needs_confirmation: false,
        };
    }

    if base.contains('/') {
        // The org is stated: keep it as given.
        return guess(base, false);
    }
    // A bare name gives no org. Use a made-up `local/` org and ask.
    guess(format!("local/{base}"), true)
}

/// The Family of a file found in a Hugging Face cache, whose folder names
/// the repo (`org/name`): a Library Family of that base model if there is
/// one, else the repo itself, confidently (the org is stated).
pub fn guess_from_repo(repo: &str, known: &[FamilyGuess]) -> FamilyGuess {
    let base = repo.rsplit('/').next().unwrap_or(repo);
    if let Some(family) = known.iter().find(|f| {
        let tail = f.id.rsplit('/').next().unwrap_or(&f.id);
        tail.eq_ignore_ascii_case(base) || f.id.eq_ignore_ascii_case(repo)
    }) {
        return FamilyGuess {
            id: family.id.clone(),
            name: family.name.clone(),
            needs_confirmation: false,
        };
    }
    guess(repo.to_owned(), false)
}

fn guess(id: String, needs_confirmation: bool) -> FamilyGuess {
    FamilyGuess {
        name: id.rsplit('/').next().unwrap_or(&id).to_owned(),
        id,
        needs_confirmation,
    }
}

/// `Qwen3.6-27B-Q4_K_M` → `Qwen3.6-27B`; names without a quantization
/// suffix come back unchanged.
fn strip_quant(name: &str) -> String {
    let Some(q) = naming::quantization_from_name(name) else {
        return name.to_owned();
    };
    let Some(pos) = name.to_ascii_lowercase().rfind(&q.to_ascii_lowercase()) else {
        return name.to_owned();
    };
    let mut cut = pos;
    while cut > 0 {
        let prev = name[..cut].chars().next_back().unwrap();
        if prev == '-' || prev == '.' {
            cut -= prev.len_utf8();
        } else {
            break;
        }
    }
    if cut == 0 {
        // The name *is* the quantization; there is no base left.
        name.to_owned()
    } else {
        name[..cut].to_owned()
    }
}
