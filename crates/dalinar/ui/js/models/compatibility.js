// Compatibility panel (08): asks the service who can run what, in both
// directions — Engine to Models, Model to Engines, Family to Engines. The
// service answers with every option: compatible, incompatible (with a
// human-readable reason) and uncertain, each with its Support Level. The
// panel knows only the Engine Manifest schema; it computes no rules itself.
//
// `mode` is the one caller-supplied behavior switch (ADR-0017):
//   - "grey": render every option; incompatible ones greyed out with the reason.
//     Used by the Launch Profile editor's own picker-adjacent paths.
//   - "hide": render only compatible/uncertain entries; incompatible ones are
//     omitted with no trace (no count, no "N hidden" affordance). Used by the
//     browsing pages — Models → Library, Discover, Engines.

import { h, replace } from "../lib/dom.js";
import { bytes } from "../lib/format.js";
import { status } from "./shared.js";
import { supportBadge } from "../lib/badges.js";

/** Ask the service one compatibility question: exactly one of `engine_id`,
 * `model_id` or `family_id`. */
export function ask(api, request) {
  return api.post("/api/compatibility", request);
}

/** One option row: name, Support Level, status, and the reason when the
 * pairing is incompatible or uncertain. Incompatible options are greyed out,
 * never hidden. `extra` is appended (e.g. Paired Model downloads).
 * `mode` is "grey" (default) or "hide"; in hide mode an incompatible entry is
 * defended against by returning nothing, though compatBox should already have
 * filtered it out. */
export function optionRow(o, extra = null, mode = "grey") {
  if (mode === "hide" && o.status === "incompatible") return null;
  const kind = o.status === "incompatible" ? "off" : o.status === "uncertain" ? "warn" : "ready";
  const label = o.status === "incompatible" ? "Can't run" : o.status === "uncertain" ? "Uncertain" : "Can run";
  return h("li", {
    class: `compat-option compat-${o.status}`,
    "data-compat-status": o.status,
  },
    h("span", { class: "compat-name" }, o.name ?? o.id),
    supportBadge(o.support_level),
    status(kind, label, o.reason ?? undefined),
    o.reason ? h("span", { class: "compat-reason" }, o.reason) : null,
    extra);
}

/** A Paired Model's downloads (16): the Model itself and each of its
 * Drafters, straight from the Engine's page, through the download queue
 * (from wherever the Engine Manifest says they live). A Model the Engine
 * only offers as a Source Checkpoint (`get: "convert"`, 28) gets one Convert
 * button instead: download the Source Checkpoint, then convert it on this Host. */
function pairedDownloads(api, engineId, o) {
  if (o.kind !== "paired") return null;
  if (o.get === "convert") return pairedConversion(api, engineId, o);
  const size = o.download_bytes ?? null;
  const sizeLabel = size ? ` (${bytes(size)})` : "";
  const labelFor = (l) => `Download ${l}${sizeLabel}`;
  const button = (label, body, done, sizeOverride) => {
    // Drafters carry their own size when the service declares one; the Model
    // itself uses its option-level size.
    const label2 = sizeOverride != null ? `Download ${label} (${bytes(sizeOverride)})` : labelFor(label);
    if (done) return h("span", { class: "status ready" }, h("span", { class: "dot" }), `${label}: in the Library`);
    const btn = h("button", {
      class: "btn", type: "button", "data-action": "download-paired",
      onclick: async () => {
        btn.disabled = true;
        btn.textContent = "Queued…";
        try { await api.post("/api/downloads", body); btn.textContent = "Downloading — see Downloads"; }
        catch (err) { btn.disabled = false; btn.textContent = label2; btn.title = err.message; }
      },
    }, label2);
    return btn;
  };
  return h("div", { class: "compat-downloads", "data-paired-model": o.id },
    button(o.name, { engine_id: engineId, paired_model_id: o.id }, o.installed),
    (o.drafters ?? []).map((d) => button(`Drafter ${d.name}`,
      { engine_id: engineId, paired_model_id: o.id, drafter_id: d.id }, d.installed, d.download_bytes ?? null)));
}

function pairedConversion(api, engineId, o) {
  if (o.installed) {
    return h("div", { class: "compat-downloads", "data-paired-model": o.id },
      h("span", { class: "status ready" }, h("span", { class: "dot" }), `${o.name}: in the Library`));
  }
  const btn = h("button", {
    class: "btn", type: "button", "data-action": "convert-paired",
    title: "Downloads the Source Checkpoint, then converts it on this Host with the Engine's own converter",
    onclick: async () => {
      btn.disabled = true;
      btn.textContent = "Starting…";
      try {
        await api.post("/api/conversions", { engine_id: engineId, paired_model_id: o.id });
        btn.textContent = "Converting — see Downloads";
      } catch (err) { btn.disabled = false; btn.textContent = `Convert ${o.name}`; btn.title = err.message; }
    },
  }, `Convert ${o.name}`);
  return h("div", { class: "compat-downloads", "data-paired-model": o.id, "data-get": "convert" }, btn);
}

/** Why an Engine runs none of the Library's Models (33): the service's
 * one line, and a link to Discover filtered to the format it names. */
export function libraryNote(note) {
  if (!note) return null;
  const f = note.discover_format;
  return h("p", { class: "compat-library-note", "data-library-note": note.code },
    status("warn", note.message),
    f ? h("a", {
      class: "compat-discover", href: `#/models-discover/?format=${encodeURIComponent(f)}`, "data-discover-format": f,
    }, `Find ${f} Models in Discover`) : null);
}

/** A list of options under a heading, fed by one `ask`.
 *
 * `mode` ("grey" default, or "hide"): "hide" omits incompatible entries
 * entirely and suppresses the library note — the browsing pages show only
 * what can actually run, with no further explanation (ADR-0017).
 * `renderRow(o, extra)` is the optional row renderer; the default is
 * `optionRow`. It receives the extra element (Paired Model downloads, or
 * null) so callers that render richer rows (e.g. Library's per-Engine
 * Builds) can keep their own markup.
 * `opts` (ui-polish-11): `{ collapse: true }` renders the section collapsed
 * by default behind a toggle (identity/title stays visible; the body hides
 * until expanded); `{ groupByFamily: true }` renders the rows grouped by
 * Model Family -> exact file. Both are off by default. */
export function compatBox(api, request, title, mode = "grey", renderRow = optionRow, opts = {}) {
  const box = h("div", { class: "compat-box" });
  const collapse = opts.collapse === true;
  const groupByFamily = opts.groupByFamily === true;
  let body = h("div", { class: "compat-body" });
  let toggle = null;
  if (collapse) {
    toggle = h("button", {
      class: "compat-toggle", type: "button", "aria-expanded": "false",
      title: "Show or hide this list",
      onclick: () => {
        const expanded = toggle.getAttribute("aria-expanded") !== "true";
        toggle.setAttribute("aria-expanded", String(expanded));
        box.setAttribute("data-collapsed", String(!expanded));
      },
    }, h("span", { class: "compat-title" }, title), h("span", { class: "compat-caret" }, "\u25b8"));
    body = h("div", { class: "compat-body" });
    box.setAttribute("data-collapsed", "true");
    box.append(toggle, body);
  } else {
    box.append(h("h3", { class: "compat-title" }, title), body);
  }
  ask(api, request).then((reply) => {
    let items = reply.models ?? reply.engines ?? [];
    if (mode === "hide") items = items.filter((o) => o.status !== "incompatible");
    const showNote = mode !== "hide";
    const list = items.length
      ? groupByFamily
        ? familyGroups(items, renderRow, request, mode)
        : h("ul", { class: "compat-list" }, items.map((o) =>
          renderRow(o, request.engine_id ? pairedDownloads(api, request.engine_id, o) : null, mode)))
      : h("p", { class: "muted" }, "Nothing to show.");
    replace(body,
      showNote ? libraryNote(reply.library_note) : null,
      list);
  }, () => replace(body, h("p", { class: "muted" }, "Compatibility is not available.")));
  return box;
}

// Group the service's rows Model Family -> exact file (ui-polish-11). Families
// come from the service's own `family` field; each file keeps its row renderer
// and its extra element (Paired Model downloads).
function familyGroups(items, renderRow, request, mode) {
  const order = [];
  const byFamily = new Map();
  for (const o of items) {
    const f = o.family ?? "—";
    if (!byFamily.has(f)) { byFamily.set(f, []); order.push(f); }
    byFamily.get(f).push(o);
  }
  return h("div", { class: "compat-families" }, order.map((f) =>
    h("div", { class: "compat-family", "data-family": f },
      h("h4", { class: "compat-family-head" }, f),
      h("ul", { class: "compat-list" }, byFamily.get(f).map((o) =>
        renderRow(o, request.engine_id ? pairedDownloads(api, request.engine_id, o) : null, mode))))));
}
