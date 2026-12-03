// Pieces shared by the Model pages (Library, Discover, Downloads).

import { h } from "../lib/dom.js";

/** A status label: colored dot + text (never color-only). */
export function status(kind, label, title) {
  return h("span", { class: `status ${kind}`, "data-status": kind, title }, h("span", { class: "dot" }), label);
}

/** "GGUF · Q4_K_M" style format/quantization text. */
export function formatName(format) {
  return format ? String(format).toUpperCase() : "–";
}

export function dash(v) {
  return v == null || v === "" ? "–" : v;
}

/** Model Source (EC-01): where a Model's bytes came from, in words.
 *  The names come from the service (`GET /api/sources`, `provenance.model_source`,
 *  a download's `source`); only the label is UI copy. Hugging Face is the
 *  only shipped Model Source (59); other names still render via the
 *  fallback below so a registered test/future adapter isn't unlabeled. */
const SOURCE_LABELS = {
  huggingface: "Hugging Face",
};

export function sourceLabel(name) {
  return SOURCE_LABELS[name] ?? String(name);
}

/** A Model Source badge: the name in a chip, never color-only. Renders nothing
    when the service gave no Model Source (an import, a direct URL, a conversion
    on this Host): honest absence, not an invented source (14). */
export function sourceBadge(name) {
  return name
    ? h("span", { class: "source-badge", "data-source": name, title: `Model Source: ${sourceLabel(name)}` }, sourceLabel(name))
    : null;
}

/** Error banner (role=alert) with an optional id for tests and smoke scripts. */
export function banner(message, id) {
  return h("div", { class: "banner", role: "alert", id }, message);
}
