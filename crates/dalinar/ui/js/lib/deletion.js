// Shared wording and banner for a deletion the Control API refuses until the
// user accepts it (14). Deleting a Model or uninstalling an Engine Build is
// blocked while an Instance runs on it; otherwise the refusal lists the Launch
// Profiles it would break, and the same call with `?confirm=true` goes ahead.
// The Profiles are never deleted — they are marked broken and heal themselves
// when what they point at comes back.

import { h } from "./dom.js";

/** True when `err` is the "these Launch Profiles would break" refusal. */
export function breaksProfiles(err) {
  return err.code === "model_used_by_profiles" || err.code === "build_used_by_profiles";
}

/** The Launch Profiles a refusal names: `[{id, name}]`. */
export function affectedProfiles(err) {
  return err.details?.affected_profiles ?? [];
}

/**
 * The warning a refused deletion puts on screen: what breaks, in the API's own
 * words, plus the button that does it anyway and the one that doesn't. The API
 * refused while an Instance runs on it for a different reason, so that refusal
 * only needs its own message, which already names the Instance.
 */
export function breakWarning({ message, profiles, onConfirm, onCancel }) {
  return h("div", { class: "banner deletion-warning", role: "alert", "data-testid": "deletion-warning" },
    h("div", {}, message),
    h("ul", { class: "deletion-list" }, profiles.map((p) => h("li", {}, p.name))),
    h("div", { class: "deletion-actions" },
      h("button", {
        class: "btn danger", type: "button", "data-action": "confirm-deletion",
        onclick: onConfirm,
      }, "Yes, break them"),
      h("button", { class: "btn", type: "button", "data-action": "keep", onclick: onCancel },
        "Keep it")));
}

/**
 * A broken Launch Profile's marker: it is still saved and still the user's, it
 * just can't start until what it points at is back.
 */
export function brokenMarker(missing) {
  const what = (missing ?? []).map((m) => (m === "model" ? "Model" : "Engine Build")).join(" and ");
  return h("span", {
    class: "status warn", "data-status": "warn", "data-testid": "profile-broken",
    title: `Missing ${what || "something"}, so this Profile can't start. It stays saved and fixes itself when that comes back.`,
  }, h("span", { class: "dot" }), "Broken");
}
