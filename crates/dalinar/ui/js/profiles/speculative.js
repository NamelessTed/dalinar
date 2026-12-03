// The speculative-decoding part of the Launch Profile editor (16): one
// dropdown, always in the basic settings, and — when the chosen Speculative
// Method needs one — a Drafter picker with an inline download.
//
// The service decides what may be offered (`POST /api/speculative-options`):
// Off, then each of the Engine's Speculative Methods, greyed out with the
// reason when this Model can't use it, and for a Method that needs a Drafter
// the Drafters for the Model's Family (in the Library, or downloadable as the
// Engine Manifest pairs them). This module only draws that answer, so it
// knows no Engine and no Method by name.

import { h } from "../lib/dom.js";
import { bytes } from "../lib/format.js";
import { supportBadge } from "../lib/badges.js";

/** The dropdown plus, for a Method that needs one, the Drafter picker.
 * `method` is the chosen Method id ("" = Off), `drafter` the chosen Drafter
 * Model id. `downloading` holds the download bodies already queued. */
export function speculativeFields({ options, method, drafter, downloading = [], onMethod, onDrafter, onDownload }) {
  const methods = options?.methods ?? [{ id: null, name: "Off", available: true, reasons: [] }];
  const chosen = methods.find((m) => (m.id ?? "") === method);
  const select = h("select", {
    class: "input", id: "profile-speculative", name: "speculative_method",
    onchange: (ev) => onMethod(ev.target.value),
  }, methods.map((m) => h("option", {
    value: m.id ?? "",
    selected: (m.id ?? "") === method,
    // Impossible Methods stay visible, greyed out, with the reason.
    disabled: !m.available && (m.id ?? "") !== method,
    title: m.reasons?.join(" ") ?? "",
    "data-available": String(m.available),
  }, label(m))));
  const help = chosen && !chosen.available && chosen.reasons?.length
    ? h("div", { class: "help warn-text", id: "profile-speculative-why" }, chosen.reasons.join(" "))
    : h("div", { class: "help" }, chosen?.description ?? "Speculative decoding: a faster way to generate the same answer.");
  const fields = [h("div", { class: "form-field" },
    h("label", { for: "profile-speculative" }, "Speculative decoding"), select, help)];
  if (chosen?.needs_drafter) fields.push(drafterPicker({ method: chosen, drafter, downloading, onDrafter, onDownload }));
  return fields;
}

function label(m) {
  const beta = m.support_level === "beta" ? " (beta)" : "";
  const why = m.available ? "" : " — not for this Model";
  return `${m.name}${beta}${why}`;
}

/** Drafters for the Model's Family and this Method: the Library's first,
 * then the ones the Engine Manifest offers for download. */
function drafterPicker({ method, drafter, downloading, onDrafter, onDownload }) {
  const drafters = method.drafters ?? [];
  if (!drafters.length) {
    return h("div", { class: "form-field" },
      h("label", { for: "profile-drafter" }, "Drafter"),
      h("p", { class: "muted", id: "profile-drafter" }, `No ${method.name} Drafter is known for this Model's Family.`));
  }
  const installed = drafters.filter((d) => d.installed);
  const offered = drafters.filter((d) => !d.installed);
  const queued = (d) => downloading.some((q) => JSON.stringify(q) === JSON.stringify(d.download));
  return h("div", { class: "form-field drafter-field" },
    h("label", { for: "profile-drafter" }, "Drafter"),
    installed.length
      ? h("select", {
        class: "input", id: "profile-drafter", name: "drafter_model_id",
        onchange: (ev) => onDrafter(ev.target.value),
      },
        h("option", { value: "", selected: !drafter }, "Choose a Drafter…"),
        installed.map((d) => h("option", { value: d.model_id, selected: d.model_id === drafter },
          d.size_bytes != null ? `${d.name} · ${bytes(d.size_bytes)}` : d.name)))
      : h("p", { class: "muted", id: "profile-drafter" }, "No Drafter downloaded yet."),
    offered.length
      ? h("ul", { class: "drafter-offers" }, offered.map((d) => h("li", { "data-drafter": d.name },
        h("span", {}, d.name),
        d.support_level === "beta" ? supportBadge("beta") : null,
        h("button", {
          class: "btn", type: "button", "data-action": "download-drafter", disabled: queued(d),
          onclick: () => onDownload(d.download),
        }, queued(d) ? "Downloading…" : "Download"))))
      : null,
    h("div", { class: "help" }, "Counts in the Footprint Estimate."));
}
