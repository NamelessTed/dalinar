// Engines: the Engine Catalog. One card per Engine with its description,
// Support Level, installed state and Builds. An Engine whose manifest is
// invalid is shown as unavailable with the validation reasons.
//
// Each Build can be installed (pulls its pinned image) and uninstalled from
// here. Install state and progress arrive live on the `engines` topic, whose
// payload is the same as GET /api/engines.

import { h, replace, useStyles } from "../lib/dom.js";
import { bytes, percent } from "../lib/format.js";
import { affectedProfiles, breakWarning, breaksProfiles } from "../lib/deletion.js";
import { compatBox } from "../models/compatibility.js";
import { supportBadge } from "../lib/badges.js";

export function mount(root, ctx) {
  useStyles("/css/pages/engines.css");
  const grid = h("div", { class: "card-grid engine-grid", id: "engine-cards" },
    h("p", { class: "muted" }, "Loading the Engine Catalog…"));
  const notice = h("div", { id: "engine-notice", "aria-live": "polite" });
  root.append(
    h("section", { "aria-labelledby": "engines-h" },
      h("h1", { id: "engines-h" }, "Engines"),
      h("p", { class: "muted intro" },
        "The Engine Catalog: every Engine Dalinar can install, each running in its own container."),
      notice,
      grid));

  let alive = true;
  const say = (kind, text) => replace(notice,
    h("div", { class: `banner engine-notice ${kind}`, role: kind === "error" ? "alert" : "status" }, text));
  const actions = {
    install: async (e, b) => {
      replace(notice);
      try { await ctx.api.post(`/api/engines/${e.id}/builds/${b.id}/install`); }
      catch (err) { say("error", `Couldn't install ${e.name} ${b.name}: ${err.message}`); }
    },
    // One click installs the Catalog's newly pinned version (15); the
    // version in use stays on disk, so a rollback is one click away.
    update: async (e, b) => {
      replace(notice);
      try { await ctx.api.post(`/api/engines/${e.id}/builds/${b.id}/update`); }
      catch (err) { say("error", `Couldn't update ${e.name} ${b.name}: ${err.message}`); }
    },
    rollback: async (e, b) => {
      replace(notice);
      try {
        const r = await ctx.api.post(`/api/engines/${e.id}/builds/${b.id}/rollback`);
        say("ok", `${e.name} ${b.name} launches from ${r.install.version} again. Running Instances keep their version until they restart.`);
      } catch (err) { say("error", `Couldn't roll ${e.name} ${b.name} back: ${err.message}`); }
    },
    uninstall: async (e, b, confirmed) => {
      replace(notice);
      try {
        const r = await ctx.api.delete(
          `/api/engines/${e.id}/builds/${b.id}/install${confirmed ? "?confirm=true" : ""}`,
        );
        const broke = r.broken_profiles.length
          ? ` Marked broken until it is installed again: ${r.broken_profiles.map((p) => p.name).join(", ")}.`
          : "";
        say("ok", `Uninstalled ${e.name} ${b.name}. Freed ${bytes(r.freed_bytes)}.${broke}`);
      } catch (err) {
        if (breaksProfiles(err)) {
          // The warning the API asked for: every Launch Profile this breaks,
          // before anything is removed.
          replace(notice, breakWarning({
            message: err.message,
            profiles: affectedProfiles(err),
            onConfirm: () => actions.uninstall(e, b, true),
            onCancel: () => replace(notice),
          }));
        } else {
          say("error", `Couldn't uninstall ${e.name} ${b.name}: ${err.message}`);
        }
      }
    },
  };
  const render = (catalog) => {
    if (alive) replace(grid, catalog.engines.length ? catalog.engines.map((e) => engineCard(e, actions, ctx.api)) : empty());
  };
  ctx.api.get("/api/engines").then(render,
    (err) => { if (alive) replace(grid, h("div", { class: "banner", role: "alert" }, `Couldn't load the Engine Catalog: ${err.message}`)); });
  const off = ctx.subscribe("engines", render);
  return () => { alive = false; off(); };
}

function engineCard(e, actions, api) {
  return h("article", {
    class: e.available ? "card engine-card" : "card engine-card unavailable",
    "data-engine-id": e.id,
    "data-available": String(e.available),
  },
    h("div", { class: "engine-head" },
      h("div", { class: "medallion", "aria-hidden": "true" }, "\u2699"),
      h("div", { class: "engine-title" },
        h("h2", { class: "engine-name" }, e.name),
        h("div", { class: "engine-meta" }, engineStatus(e), supportBadge(e.support_level),
          e.disk_bytes ? h("span", { class: "muted num", title: "Disk space of the installed Builds" }, `${bytes(e.disk_bytes)} on disk`) : null))),
    e.description ? h("p", { class: "engine-desc" }, e.description) : null,
    upstreamCheckNotice(e),
    e.available ? available(e, actions) : problems(e),
    e.available ? newProfile(e) : null,
    e.available ? modelSearchesSection(e) : null,
    e.available ? modelsSection(e, api) : null);
}

// Model Search Entries (engine-catalog-freshness 03): a link to a
// pre-filled Discover search, visually distinct from a pinned-download
// button. Entries only render for an Engine that offers them; the
// `?format=` filter rides the existing Discover hash+query-param
// mechanism (spec 33).
function modelSearchesSection(e) {
  if (!e.model_searches || !e.model_searches.length) return null;
  return h("div", { class: "model-searches", "data-model-searches": "true" },
    h("h3", { class: "model-searches-title" }, "Search Models"),
    h("ul", { class: "model-searches-list" }, e.model_searches.map((ms) => {
      const qs = `?format=${encodeURIComponent(ms.format)}`;
      const href = `#/models-discover/${encodeURIComponent(ms.query)}${ms.format ? qs : ""}`;
      return h("li", { class: "model-search-entry" },
        h("a", { class: "btn model-search-link", href, "data-model-search": "true", "data-query": ms.query, "data-format": ms.format ?? "" }, ms.label),
        h("span", { class: "muted" }, ` · ${ms.family}`));
    })));
}

// Start a Launch Profile from this Engine (spec 75); greyed out with the
// reason until one of its Builds is installed.
function newProfile(e) {
  const ready = e.builds.some((b) => b.installed);
  return h("div", { class: "engine-new-profile" }, ready
    ? h("a", {
      class: "btn", href: `#/launch-profiles/new?engine=${encodeURIComponent(e.id)}`, "data-action": "new-profile",
      title: "Start a Launch Profile with this Engine; Models it can't run are greyed out with the reason",
    }, "Create Launch Profile")
    : h("button", {
      class: "btn", type: "button", "data-action": "new-profile", disabled: true,
      title: "Install one of its Builds first",
    }, "Create Launch Profile (install a Build first)"));
}

// Models this Engine runs (08): paired Models first, then compatible Library
// Models; incompatible ones are hidden with no trace (ADR-0017). The
// service answers the whole question.
function modelsSection(e, api) {
  // ui-polish-11: collapsed by default (identity/description/install state
  // stay visible — they live outside this section), rows grouped Model
  // Family -> exact file. Incompatible rows are hidden entirely (ADR-0017).
  return compatBox(api, { engine_id: e.id }, "Models this Engine runs", "hide", undefined,
    { collapse: true, groupByFamily: true });
}

// The upstream-version check (engine-catalog-freshness): a non-blocking
// line naming the newer version when one exists, linking to the upstream
// source. `up_to_date` stays silent; `unreachable` names the reason.
function upstreamCheckNotice(e) {
  const u = e.upstream_check;
  if (!u) return null;
  if (u.status === "newer_available") {
    return h("p", { class: "upstream-check", "data-upstream-check": "newer_available" },
      h("span", { class: "status warn" }, h("span", { class: "dot" }),
        u.version ? `Newer upstream version: ${u.version}` : "Newer upstream version available"),
      e.homepage ? h("a", { class: "upstream-link", href: e.homepage, target: "_blank", rel: "noreferrer noopener" }, "Check upstream") : null);
  }
  if (u.status === "unreachable") {
    return h("p", { class: "upstream-check muted", "data-upstream-check": "unreachable", title: u.reason ?? "" },
      `Upstream check: ${u.reason ?? "unreachable"}`);
  }
  return null;
}

function engineStatus(e) {
  if (!e.available) return status("error", "Unavailable");
  return e.installed ? status("ready", "Installed") : status("off", "Not installed");
}

function status(kind, label) {
  return h("span", { class: `status ${kind}`, "data-status": kind }, h("span", { class: "dot" }), label);
}


function available(e, actions) {
  return [
    h("table", { class: "builds" },
      h("thead", {}, h("tr", {},
        h("th", { scope: "col" }, "Build"),
        h("th", { scope: "col" }, "Version"),
        h("th", { scope: "col" }, "GPUs"),
        h("th", { scope: "col" }, "State"))),
      h("tbody", {}, e.builds.map((b) => buildRows(e, b, actions)))),
    features(e.features),
    e.homepage ? h("a", { class: "engine-link", href: e.homepage, target: "_blank", rel: "noreferrer noopener" }, "Upstream project") : null,
  ];
}

function buildRows(e, b, actions) {
  const archs = b.gpu_architectures.includes("any") ? `Any ${stackName(b.gpu_stack)} GPU` : b.gpu_architectures.join(", ");
  const source = b.source.kind === "image" ? `Image ${b.source.image}` : `Install steps on ${b.source.base_image}`;
  const inst = b.install;
  const row = h("tr", { "data-build-id": b.id, "data-install-state": inst.state,
    "data-update-available": String(inst.update_available),
    "data-previous-version": inst.previous_version ?? "" },
    h("td", {}, h("span", { title: source }, b.name), b.support_level === "beta" ? [" ", supportBadge("beta")] : null),
    // The version in use, not the Catalog's pin: after a rollback the active
    // install is older than the pin (15).
    h("td", { class: "num" }, inst.version ?? b.version),
    h("td", { class: "archs" }, archs),
    h("td", { class: "install-cell" }, installCell(e, b, actions)));
  if (!inst.error) return row;
  return [row, h("tr", { class: "install-error", "data-build-id": b.id },
    h("td", { colspan: "4", role: "note" },
      h("span", { class: "error-text" }, "\u2716 Install failed: "), inst.error.message))];
}

const STEP = { pulling: "Downloading", verifying: "Verifying", finishing: "Finishing" };

function installCell(e, b, actions) {
  const inst = b.install;
  switch (inst.state) {
    case "installing": {
      const p = inst.progress ?? { step: "pulling", downloaded_bytes: 0, total_bytes: 0 };
      const amount = p.total_bytes ? `${bytes(p.downloaded_bytes)} / ${bytes(p.total_bytes)}` : bytes(p.downloaded_bytes);
      return h("div", { class: "install-progress" },
        status("busy", STEP[p.step] ?? "Installing"),
        h("div", { class: "bar", role: "progressbar", "aria-label": `Installing ${b.name}`,
          "aria-valuemin": "0", "aria-valuemax": String(p.total_bytes || 0), "aria-valuenow": String(p.downloaded_bytes) },
          h("i", { style: { width: `${percent(p.downloaded_bytes, p.total_bytes)}%` } })),
        h("span", { class: "num muted", title: p.message ?? "" }, amount));
    }
    case "installed":
      return h("div", { class: "install-actions" },
        status("ready", "Installed"),
        inst.disk_bytes != null ? h("span", { class: "num muted", title: "Disk space of this Build's images" }, bytes(inst.disk_bytes)) : null,
        inst.update_available ? updateAffordance(e, b, inst, actions) : null,
        inst.previous_version ? rollbackAffordance(e, b, inst, actions) : null,
        h("button", { class: "btn", type: "button", "data-action": "uninstall", onclick: () => actions.uninstall(e, b) }, "Uninstall"));
    case "uninstalling":
      return status("busy", "Uninstalling…");
    default: {
      // Both sources install (29): an image Build pulls, an install-steps
      // Build downloads upstream's archive and unpacks it into Dalinar's own
      // directory. The size is only known for image Builds, so a tarball
      // Build's button just says Install.
      const size = b.source.download_bytes;
      return h("div", { class: "install-actions" },
        status("off", "Not installed"),
        h("button", {
          class: "btn primary", type: "button", "data-action": "install",
          title: size ? `Downloads ${bytes(size)}` : "Downloads the Build's files",
          onclick: () => actions.install(e, b),
        }, size ? `Install (${bytes(size)})` : "Install"));
    }
  }
}

// The Catalog pins a newer version than the installed one (15): the indicator
// names the version, and one click installs it while the current one stays on
// disk. Warning is ember with a label, never color-only (visual-style.md).
function updateAffordance(e, b, inst, actions) {
  return [
    h("span", { class: "status warn", "data-update-available": "true" },
      h("span", { class: "dot" }), `Update to ${inst.available_version}`),
    h("button", {
      class: "btn primary", type: "button", "data-action": "update",
      title: `Installs ${inst.available_version} and keeps ${inst.version} on disk`,
      onclick: () => actions.update(e, b),
    }, "Update"),
  ];
}

// The previous version is still on disk, so switching back is one click (15).
// Running Instances keep their version until they restart.
function rollbackAffordance(e, b, inst, actions) {
  return h("button", {
    class: "btn", type: "button", "data-action": "rollback",
    title: `Switches back to ${inst.previous_version}, which is still on disk. Running Instances keep their version until they restart.`,
    onclick: () => actions.rollback(e, b),
  }, `Roll back to ${inst.previous_version}`);
}

function stackName(stack) {
  return stack === "rocm" ? "ROCm" : stack === "vulkan" ? "Vulkan" : stack;
}

function features(f) {
  if (!f) return null;
  const items = [
    ["Model formats", f.model_formats.join(", ").toUpperCase()],
    ["Multiple Devices", f.multi_device ? `Yes (${f.split_modes.map((s) => s.name).join(", ")})` : "No"],
    ["Speculative decoding", f.speculative_methods.length ? f.speculative_methods.map((s) => s.name).join(", ") : "None"],
    ["Read pictures", f.vision ? "Yes" : "No"],
    ["Designed Offload", f.designed_offload ? "Yes" : "No"],
    f.paired_models ? ["Paired Models", String(f.paired_models)] : null,
  ].filter(Boolean);
  return h("dl", { class: "engine-features" },
    items.map(([k, v]) => [h("dt", {}, k), h("dd", {}, v)]));
}

function problems(e) {
  return h("div", { class: "engine-problems", role: "note" },
    h("p", {}, h("span", { class: "error-text" }, "\u2716 "),
      `Its Engine Manifest (${e.manifest_file}) is invalid, so this Engine can't be installed or launched:`),
    h("ul", {}, e.problems.map((p) =>
      h("li", {}, p.path ? [h("code", { class: "mono" }, p.path), ": "] : null, p.message))));
}

function empty() {
  return h("section", { class: "empty" }, h("h2", {}, "No Engines"), h("p", {}, "This Dalinar ships no Engine Manifests."));
}
