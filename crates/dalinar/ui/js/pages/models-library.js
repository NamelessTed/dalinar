// Models → Library: every Model in the Model Library, grouped by Model
// Family, with format, quantization, architecture, size, provenance and
// disk usage per Model and per Family. Live from the `library` topic.
//
// A Model is deleted from here. The Control API refuses while an Instance
// runs on it, and otherwise answers with the Launch Profiles deleting it would
// break; those are listed before the deletion is confirmed (14).

import { h, replace, useStyles } from "../lib/dom.js";
import { bytes } from "../lib/format.js";
import { status, formatName, dash, sourceBadge, sourceLabel } from "../models/shared.js";
import { affectedProfiles, breakWarning, breaksProfiles } from "../lib/deletion.js";
import { compatBox } from "../models/compatibility.js";
import { supportBadge } from "../lib/badges.js";

export function mount(root, ctx) {
  useStyles("/css/pages/models.css");
  const summary = h("span", { class: "summary", id: "library-summary" }, "Loading…");
  const where = h("p", { class: "muted", id: "library-root" });
  const notice = h("div", { id: "library-notice", "aria-live": "polite" });
  const list = h("div", { class: "family-list", id: "library-families" });
  root.append(
    h("section", { "aria-labelledby": "library-h" },
      h("div", { class: "page-head" }, h("h1", { id: "library-h" }, "Library"), summary),
      where,
      notice,
      list));

  const say = (kind, text) => replace(notice,
    h("div", { class: `banner library-notice ${kind}`, role: kind === "error" ? "alert" : "status" }, text));

  const remove = async (m, confirmed) => {
    replace(notice);
    try {
      const r = await ctx.api.delete(`/api/library/models/${m.id}${confirmed ? "?confirm=true" : ""}`);
      const broke = r.broken_profiles.length
        ? ` Marked broken until it comes back: ${r.broken_profiles.map((p) => p.name).join(", ")}.`
        : "";
      say("ok", `Deleted ${m.name}. Freed ${bytes(r.freed_bytes)}.${broke}`);
    } catch (err) {
      if (breaksProfiles(err)) {
        // The warning the API asked for: every Launch Profile this breaks,
        // before anything is deleted.
        replace(notice, breakWarning({
          message: err.message,
          profiles: affectedProfiles(err),
          onConfirm: () => remove(m, true),
          onCancel: () => replace(notice),
        }));
      } else {
        say("error", `Couldn't delete ${m.name}: ${err.message}`);
      }
    }
  };

  const off = ctx.subscribe("library", (lib) => {
    replace(summary, h("span", { class: "num" }, bytes(lib.disk_usage_bytes)),
      ` on disk · ${lib.model_count} ${lib.model_count === 1 ? "Model" : "Models"} · ${lib.families.length} ${lib.families.length === 1 ? "Family" : "Families"}`);
    replace(where, "Stored under ", h("span", { class: "num" }, lib.root), " · ",
      h("a", { href: "#/settings" }, "change in Settings"));
    replace(list, lib.families.length ? lib.families.map((f) => familySection(f, remove, ctx.api)) : empty());
  });
  return () => off();
}

function familySection(f, remove, api) {
  // Collapsed by default: the header shows the Family name, Model count and
  // disk usage; expanding reveals the Model rows and the Family-level
  // Engines box (ui-polish-09).
  const section = h("section", { class: "family", "data-family-id": f.id, "data-collapsed": "true" });
  const toggle = h("button", {
    class: "family-toggle", type: "button", "aria-expanded": "false",
    title: "Show or hide this Family's Models",
    onclick: () => {
      const expanded = toggle.getAttribute("aria-expanded") !== "true";
      toggle.setAttribute("aria-expanded", String(expanded));
      section.setAttribute("data-collapsed", String(!expanded));
    },
  },
    h("span", { class: "family-name" },
      f.name, " ", h("span", { class: "family-id" }, f.id)),
    h("span", { class: "family-usage" },
      `${f.models.length} ${f.models.length === 1 ? "Model" : "Models"} · `,
      h("span", { class: "num" }, bytes(f.disk_usage_bytes)), " on disk"),
    h("span", { class: "family-caret" }, "▸"));
  const body = h("div", { class: "family-body" },
    h("div", { class: "table-wrap" }, h("table", { class: "table" },
      h("thead", {}, h("tr", {},
        h("th", {}, "Model"), h("th", {}, "Format"), h("th", {}, "Quantization"),
        h("th", {}, "Architecture"), h("th", { class: "right" }, "Size"),
        h("th", { class: "right" }, "On disk"), h("th", {}, "Provenance · Model Source"), h("th", {}, "Checksum"),
        h("th", {}))),
      h("tbody", {}, f.models.map((m) => modelRow(m, remove, api))))),
    h("div", { class: "family-compat" }, enginesBox(f, api)));
  section.append(toggle, body);
  return section;
}

// Runs on (08): the Engines and Builds that run this Model, installed and
// available; Engines that can't are hidden entirely (ADR-0017). The service
// answers the whole question.
function runsBox(m, api) {
  return compatBox(api, { model_id: m.id }, `Runs on: ${m.name}`, "hide", engineRow);
}

// Engines that can run some Model in this Family (08); Engines that can't
// are hidden entirely, not greyed out (ADR-0017).
function enginesBox(f, api) {
  return compatBox(api, { family_id: f.id }, "Engines that can run a Model in this Family", "hide", engineRow);
}

function engineRow(o) {
  const kind = o.status === "incompatible" ? "off" : o.status === "uncertain" ? "warn" : "ready";
  const label = o.status === "incompatible" ? "Can't run" : o.status === "uncertain" ? "Uncertain" : "Can run";
  return h("li", { class: `compat-option compat-${o.status}`, "data-compat-status": o.status },
    h("span", { class: "compat-name" }, o.name),
    supportBadge(o.support_level),
    status(kind, label, o.reason ?? undefined),
    o.reason ? h("span", { class: "compat-reason" }, o.reason) : null,
    h("ul", { class: "compat-builds" }, (o.builds ?? []).map((b) => h("li", {
      class: `compat-build compat-${b.status}`, "data-installed": String(b.installed) },
      h("span", { class: "compat-name" }, `${b.name} ${b.version}`),
      b.installed ? h("span", { class: "muted" }, " · installed") : null,
      b.reason ? h("span", { class: "compat-reason" }, ` — ${b.reason}`) : null))));
}

// Provenance (13): where a Model came from. A download names its repo and
// revision AT the Model Source it was fetched from (EC-01) — the source's own
// label and page URL come from the service, so a non-Hugging-Face download
// reads as itself and never as Hugging Face. An import names the
// folder its files were copied from, and says nothing about a Model Source
// (14's honest absence): the badge is the service's `model_source` field,
// rendered only when the service filled it. Never a blank cell.
function provenance(p) {
  if (p.source === "imported") {
    return h("div", {},
      h("div", { class: "model-name" }, "Imported"),
      h("div", { class: "model-sub num" }, p.path ? p.path : "the chosen folder"));
  }
  if (p.source === "converted") {
    // Converted on this Host (28): from the Source Checkpoint at this repo.
    return h("div", {},
      h("div", { class: "model-name" }, "Converted here"),
      h("div", { class: "model-sub" }, "from ", p.url
        ? h("a", { href: p.url, target: "_blank", rel: "noopener noreferrer" }, p.repo_id)
        : "a Source Checkpoint"));
  }
  if (p.source === "url") {
    // A Paired Model's direct URL (16): no Model Source was involved.
    return h("div", {},
      h("a", { href: p.url, target: "_blank", rel: "noopener noreferrer" }, p.url),
      h("div", { class: "model-sub" }, "Direct URL · no Model Source"));
  }
  // EC-01: the source is the service's own `model_source`; a Model from Hugging
  // Face says so, one from another source says that source, and neither case
  // is invented here.
  const from = p.model_source ? sourceLabel(p.model_source) : "Hugging Face";
  return h("div", {},
    h("a", { href: p.url, target: "_blank", rel: "noopener noreferrer" }, p.repo_id),
    h("div", { class: "model-sub" }, `${from} · ${p.revision.slice(0, 7)}`));
}

function modelRow(m, remove, api) {
  const p = m.provenance;
  const files = m.files.length;
  const mainRow = h("tr", { "data-model-id": m.id },
    h("td", {},
      h("button", {
        class: "model-toggle", type: "button", "aria-expanded": "false",
        "aria-controls": `model-detail-${m.id}`,
        title: "Show or hide this Model's compatible Engines",
        onclick: (ev) => {
          const btn = ev.currentTarget;
          const detail = document.getElementById(`model-detail-${m.id}`);
          const expanded = btn.getAttribute("aria-expanded") !== "true";
          btn.setAttribute("aria-expanded", String(expanded));
          if (detail) detail.hidden = !expanded;
        },
      }, "▸"),
      // EC-01: the card names its Model Source; no badge when the service
      // gave the Model none (an import, a direct URL, a conversion here).
      h("div", { class: "model-name" }, m.name, " ", sourceBadge(m.provenance.model_source)),
      h("div", { class: "model-sub num" }, files > 1 ? `${m.path} · ${files} files` : m.path)),
    h("td", {}, formatName(m.format)),
    h("td", { class: "num" }, dash(m.quantization)),
    h("td", { class: "num" }, dash(m.architecture)),
    h("td", { class: "right num" }, bytes(m.size_bytes)),
    h("td", { class: "right num" }, bytes(m.disk_usage_bytes)),
    h("td", { "data-provenance": p.source, "data-model-source": p.model_source ?? null }, provenance(p)),
    h("td", {}, m.verified
      ? status("ready", "Verified", p.source === "imported"
        ? "Every copied file was re-hashed against the original"
        : p.source === "converted"
          ? "Converted by the Engine's own converter from a verified Source Checkpoint"
          : "Every file matched the checksum Hugging Face publishes")
      : status("warn", "Unverified", "No checksum was checked for this Model")),
    h("td", { class: "right actions" },
      h("a", {
        class: "btn", href: `#/launch-profiles/new?model=${encodeURIComponent(m.id)}`, "data-action": "new-profile",
        title: "Start a Launch Profile with this Model; Engines that can't run it are greyed out with the reason",
      }, "Create Launch Profile"),
      " ",
      h("button", {
        class: "btn danger", type: "button", "data-action": "delete-model",
        title: "Delete this Model from the Library; Launch Profiles that use it are listed first",
        onclick: () => remove(m, false),
      }, "Delete")));
  const detailRow = h("tr", { class: "model-detail", id: `model-detail-${m.id}`, "data-model-detail": m.id, hidden: true },
    h("td", { colspan: "9" }, runsBox(m, api)));
  return [mainRow, detailRow];
}

function empty() {
  return h("section", { class: "empty", id: "library-empty" },
    h("h2", {}, "The Library is empty"),
    h("p", {}, "Find a Model on ", h("a", { href: "#/models-discover" }, "Discover"),
      " and download it; it lands here, organized by Model Family."));
}
