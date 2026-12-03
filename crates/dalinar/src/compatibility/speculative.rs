//! Speculative Methods and Drafters (16): which of an Engine's Speculative
//! Methods a Model can use, and which Drafters fit a Method for a Model.
//! Manifest data and the Model's Library record only, no Engine named:
//!
//! - a Method limited to `builds` or `model_families` is out for others;
//! - a Method whose drafter is `built_in` (MTP heads, a drafter merged into
//!   the Model's file) needs a Model that carries that kind
//!   (`built_in_speculative`, from the GGUF header or the manifest);
//! - a Method that `needs_drafter` needs some Drafter for the Model's
//!   Family: one in the Library (a Model that drafts for the Family with
//!   this kind), or one the Engine Manifest pairs with a Paired Model of
//!   the Family, offered for download. Several Paired Models of one Family
//!   can share one Drafter (Inkling's quants share its DSpark Drafter,
//!   27): the picker lists each Drafter once, by its manifest id.
//!
//! The same rules back `POST /api/speculative-options`, Launch Profile
//! validation and nothing else, so the editor and the save can't disagree.

use serde::Serialize;

use crate::catalog::manifest::{
    DrafterSource, EngineManifest, SpeculativeKind, SpeculativeMethod, SupportLevel,
};
use crate::library::{Family, ModelRecord, PairedRef, StoredModel, draft_only_kind};

/// Why `method` can't be used for `model` on `build_id`, apart from
/// Drafter availability. Empty: it can.
pub fn method_reasons(
    m: &EngineManifest,
    method: &SpeculativeMethod,
    build_id: Option<&str>,
    model: &ModelRecord,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if let Some(b) = build_id
        && !method.builds.is_empty()
        && !method.builds.iter().any(|x| x == b)
    {
        let names: Vec<&str> = m
            .builds
            .iter()
            .filter(|x| method.builds.contains(&x.id))
            .map(|x| x.name.as_str())
            .collect();
        reasons.push(format!(
            "{} works only with the {} Build of {}",
            method.name,
            names.join(" or "),
            m.engine.name
        ));
    }
    if !method.model_families.is_empty()
        && !model.family.matches(
            &method.model_families,
            &method.model_architectures,
            model.architecture.as_deref(),
        )
    {
        reasons.push(format!(
            "{} on {} supports only the {} Model Families; {} is {}",
            method.name,
            m.engine.name,
            method.model_families.join(", "),
            model.name,
            model.family.name
        ));
    }
    if let Some(a) = &method.applies_to
        && let Some(why) = not_applying(m, a, model)
    {
        reasons.push(format!("{} {why}", method.name));
    }
    if method.only_without_built_in_drafter
        && let Some(own) = model
            .built_in_speculative
            .iter()
            .find(|k| **k != SpeculativeKind::Ngram)
    {
        reasons.push(format!(
            "{} carries its own {} drafter, which {} doesn't combine with {}",
            model.name,
            own.as_str(),
            m.engine.name,
            method.name
        ));
    }
    if method.drafter_source() == DrafterSource::BuiltIn
        && !model.built_in_speculative.contains(&method.kind)
    {
        reasons.push(if method.kind == SpeculativeKind::Mtp {
            format!("{} has no MTP heads", model.name)
        } else {
            format!("{} carries no built-in {} drafter", model.name, method.name)
        });
    }
    reasons
}

/// Why `drafter` can't draft for `model` with `method`. `None`: it can.
pub fn drafter_reason(
    method: &SpeculativeMethod,
    model: &ModelRecord,
    drafter: &ModelRecord,
) -> Option<String> {
    let stated = drafter.drafter.as_ref();
    // The same one question as the main-Model gate (42): a Model that is
    // neither metadata nor a draft-only architecture is not a Drafter at all.
    if stated.is_none() && !drafter.is_draft_only() {
        return Some(format!("{} is not a Drafter", drafter.name));
    }
    // A Drafter without the drafts-for metadata: the Family its own record
    // states is the one it drafts for, and its draft-only architecture states
    // the kind ([`library::DRAFT_ONLY_ARCHITECTURES`]).
    let family: &Family = match stated {
        Some(of) => &of.family,
        None => &drafter.family,
    };
    if !family.same_as(&model.family) {
        return Some(format!(
            "{} drafts for {}, not for {}",
            drafter.name, family.name, model.family.name
        ));
    }
    let kind_fits = match stated {
        Some(of) => of.kinds.contains(&method.kind),
        None => match &drafter.architecture {
            Some(a) => draft_only_kind(a) == Some(method.kind),
            None => false,
        },
    };
    if !kind_fits {
        return Some(format!("{} is not a {} Drafter", drafter.name, method.name));
    }
    None
}

/// One choice in the speculative-decoding dropdown.
#[derive(Debug, Clone, Serialize)]
pub struct MethodOption {
    /// `null` for Off.
    pub id: Option<String>,
    pub name: String,
    pub kind: Option<SpeculativeKind>,
    pub description: Option<String>,
    pub needs_drafter: bool,
    /// The editor starts on this Method for a new Profile (the manifest's
    /// `recommended`).
    pub recommended: bool,
    pub support_level: SupportLevel,
    /// Whether it can be chosen for this Model; `reasons` say why not.
    pub available: bool,
    pub reasons: Vec<String>,
    /// Methods that need a Drafter: the Drafters for the Model's Family,
    /// those in the Library first, then those that can be downloaded.
    pub drafters: Vec<DrafterOption>,
}

/// One entry of the Drafter picker.
#[derive(Debug, Clone, Serialize)]
pub struct DrafterOption {
    pub name: String,
    /// The Library Model, once downloaded.
    pub model_id: Option<String>,
    pub installed: bool,
    pub size_bytes: Option<u64>,
    /// How to download it (`POST /api/downloads` takes this body).
    pub download: Option<PairedRef>,
    pub support_level: Option<SupportLevel>,
}

/// `POST /api/speculative-options`.
#[derive(Debug, Clone, Serialize)]
pub struct SpeculativeOptions {
    pub engine_id: String,
    pub model_id: String,
    /// Off first, then the Engine's Methods in manifest order.
    pub methods: Vec<MethodOption>,
}

/// The dropdown for `model` on this Engine (and Build, when known).
pub fn options(
    m: &EngineManifest,
    build_id: Option<&str>,
    model: &StoredModel,
    library: &[StoredModel],
) -> SpeculativeOptions {
    let r = &model.record;
    let mut methods = vec![MethodOption {
        id: None,
        name: "Off".into(),
        kind: None,
        description: None,
        needs_drafter: false,
        recommended: false,
        support_level: m.engine.support_level,
        available: true,
        reasons: vec![],
        drafters: vec![],
    }];
    for method in &m.speculative_methods {
        let mut reasons = method_reasons(m, method, build_id, r);
        let drafters = if method.needs_drafter {
            drafters_for(m, method, r, library)
        } else {
            vec![]
        };
        if method.needs_drafter && drafters.is_empty() {
            reasons.push(format!(
                "No {} Drafter is known for the {} Family",
                method.name, r.family.name
            ));
        }
        methods.push(MethodOption {
            id: Some(method.id.clone()),
            name: method.name.clone(),
            kind: Some(method.kind),
            description: method.description.clone(),
            needs_drafter: method.needs_drafter,
            recommended: method.recommended,
            support_level: method.support_level.unwrap_or(m.engine.support_level),
            available: reasons.is_empty(),
            reasons,
            drafters,
        });
    }
    SpeculativeOptions {
        engine_id: m.engine.id.clone(),
        model_id: r.id.clone(),
        methods,
    }
}

/// Library Drafters that fit, then this manifest's paired Drafters for
/// the Family that aren't in the Library yet.
fn drafters_for(
    m: &EngineManifest,
    method: &SpeculativeMethod,
    model: &ModelRecord,
    library: &[StoredModel],
) -> Vec<DrafterOption> {
    let mut out: Vec<DrafterOption> = library
        .iter()
        .map(|s| &s.record)
        .filter(|d| d.id != model.id && drafter_reason(method, model, d).is_none())
        .map(|d| DrafterOption {
            name: d.name.clone(),
            model_id: Some(d.id.clone()),
            installed: true,
            size_bytes: Some(d.size_bytes),
            download: None,
            support_level: None,
        })
        .collect();
    let mut offered: std::collections::HashSet<String> = std::collections::HashSet::new();
    for pm in &m.paired_models {
        if !Family::from_id(&pm.family).same_as(&model.family) {
            continue;
        }
        for d in &pm.drafters {
            if d.speculative_method.as_deref() != Some(method.id.as_str()) {
                continue;
            }
            // One Drafter shared by several Paired Models of the Family is
            // offered once, by its manifest id.
            if !offered.insert(d.id.clone()) {
                continue;
            }
            let reference = PairedRef {
                engine_id: m.engine.id.clone(),
                paired_model_id: pm.id.clone(),
                drafter_id: Some(d.id.clone()),
            };
            let have = library
                .iter()
                .any(|s| s.record.paired.as_ref() == Some(&reference));
            if have {
                continue;
            }
            out.push(DrafterOption {
                name: d.name.clone(),
                model_id: None,
                installed: false,
                size_bytes: None,
                download: Some(reference),
                support_level: Some(pm.support_level),
            });
        }
    }
    out
}

/// Why `a` doesn't hold for `model` (38): the value the Model gives the
/// setting (else its default) isn't one of `a.values`. `None`: it holds.
/// The scope's own wording comes from
/// [`crate::catalog::manifest::AppliesTo::why_not`] (48), so the
/// Library's note and the editor's grey-out can't drift.
fn not_applying(
    m: &EngineManifest,
    a: &crate::catalog::manifest::AppliesTo,
    model: &ModelRecord,
) -> Option<String> {
    let on = m.settings.iter().find(|s| s.id == a.setting)?;
    let mut values = crate::catalog::launch::model_defaults(m, model);
    values
        .entry(on.id.clone())
        .or_insert_with(|| on.default.clone());
    if a.holds(&values) {
        return None;
    }
    let w = a.why_not(on, &values);
    Some(format!(
        "on {} is only for {}; {} runs as {}",
        m.engine.name, w.wanted, model.name, w.current
    ))
}
