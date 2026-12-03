// Models → Import (13): point Dalinar at a folder of Models this Host already
// has. The scan detects each Model's format, architecture and quantization
// from its contents and guesses its Family; an unsure guess is confirmed,
// corrected, or skipped — a skipped Model stays usable, marked unverified.
// Import always makes a full copy into the Library; the originals go only when
// the user ticks the box and the copy has verified. Contents already in the
// Library are reported as duplicates and not copied again.
//
// The page knows no Engine, no Model and no format name: every word it shows
// comes from the scan, and every rule is the service's.

import { h, replace, useStyles } from "../lib/dom.js";
import { bytes } from "../lib/format.js";
import { status, formatName, dash } from "../models/shared.js";

export function mount(root, ctx) {
  useStyles("/css/pages/models-import.css");

  const pathInput = h("input", {
    class: "input", type: "text", id: "import-path", name: "path",
    placeholder: "Absolute path of a folder of Model files",
    "aria-label": "Folder of Model files to scan",
  });
  const scanBtn = h("button", { class: "btn primary", type: "submit", id: "import-scan" }, "Scan");
  const notice = h("div", { id: "import-notice", "aria-live": "polite" });
  const results = h("div", { id: "import-results" });
  // Off by default: the originals are the user's, and only go after a
  // verified copy, when they asked for it.
  const deleteBox = h("input", {
    type: "checkbox", id: "import-delete-originals",
    "aria-label": "Delete the originals after the copy is verified",
  });
  const importBtn = h("button", { class: "btn primary", type: "button", id: "import-run", disabled: true }, "Import");
  const outcomes = h("div", { id: "import-outcomes" });

  // Per Model, keyed by its files: which Models are chosen, the name to give
  // them, and the Family the user settled on (confirmed, corrected, skipped).
  const picked = new Set();
  const names = new Map();
  const settled = new Map();
  let scan = null;
  let alive = true;

  root.append(
    h("section", { "aria-labelledby": "import-h" },
      h("div", { class: "page-head" },
        h("h1", { id: "import-h" }, "Import"),
        h("span", { class: "summary" }, "Models this Host already has")),
      h("p", { class: "muted" },
        "Dalinar reads each file's contents, copies the Model into the Library, and leaves the originals alone unless you ask."),
      h("form", {
        class: "scan-row", role: "search",
        onsubmit: (ev) => { ev.preventDefault(); scanFolder(pathInput.value); },
      }, pathInput, scanBtn),
      notice,
      results,
      h("div", { class: "import-options", id: "import-options" },
        h("label", { class: "check", for: "import-delete-originals" },
          deleteBox, "Delete the originals after the copy is verified"),
        importBtn),
      outcomes));

  const key = (m) => m.files.join("\n");

  function scanFolder(p) {
    p = p.trim();
    if (!p) return;
    scanBtn.disabled = true;
    replace(notice);
    replace(outcomes);
    replace(results, h("p", { class: "muted" }, "Reading the folder…"));
    ctx.api.post("/api/import/scan", { path: p }).then(
      (view) => {
        if (!alive) return;
        scan = view;
        picked.clear();
        names.clear();
        settled.clear();
        view.models.forEach((m) => picked.add(key(m)));
        draw();
      },
      (err) => {
        if (!alive) return;
        scan = null;
        replace(results);
        replace(notice, errorBanner(err, "import-error"));
      },
    ).finally(() => { scanBtn.disabled = false; });
  }

  function draw() {
    if (!scan) return;
    importBtn.disabled = picked.size === 0;
    replace(results, scan.models.length
      ? scanSection(scan.models)
      : h("section", { class: "empty", id: "import-empty" },
        h("h2", {}, "No Model files found"),
        h("p", {}, `Nothing under ${scan.root} is a Model. Shards of one Model are grouped together; Vision Projectors, draft heads and imatrices are not Models of their own.`)));
  }

  function scanSection(models) {
    return h("section", { class: "family", id: "import-scan-results" },
      h("div", { class: "family-head" },
        h("h2", {}, models.length === 1 ? "1 Model" : `${models.length} Models`),
        h("span", { class: "family-usage num" }, scan.root)),
      h("div", { class: "table-wrap" }, h("table", { class: "table" },
        h("thead", {}, h("tr", {},
          h("th", {}, "Model"), h("th", {}, "Format"), h("th", {}, "Quantization"),
          h("th", {}, "Architecture"), h("th", { class: "right" }, "Size"),
          h("th", {}, "Family"), h("th", {}))),
        h("tbody", {}, models.map(modelRow)))));
  }

  function modelRow(m) {
    const k = key(m);
    const files = m.files.length;
    const check = h("input", {
      type: "checkbox", "data-model-check": m.name,
      "aria-label": `Import ${m.name}`,
      onchange: () => {
        if (picked.has(k)) picked.delete(k); else picked.add(k);
        importBtn.disabled = picked.size === 0;
      },
    });
    check.checked = picked.has(k);
    const nameInput = h("input", {
      class: "input name-input", type: "text", "data-model-name": m.name,
      value: names.get(k) ?? m.name, "aria-label": `Model name for ${m.name}`,
      oninput: () => names.set(k, nameInput.value),
    });
    return h("tr", { "data-import-model": m.name },
      h("td", {}, h("div", { class: "model-check" }, check, nameInput),
        h("div", { class: "model-sub num" }, files > 1 ? `${m.files[0]} · ${files} files` : m.files[0])),
      h("td", {}, formatName(m.format)),
      h("td", { class: "num" }, dash(m.quantization)),
      h("td", { class: "num" }, dash(m.architecture)),
      h("td", { class: "right num" }, bytes(m.size_bytes)),
      h("td", {}, familyCell(m)),
      h("td", { class: "right" }, familyCellActions(m)));
  }

  // The Family the scan guessed: a confident one is shown as it is; a guess
  // the service flagged is confirmed, corrected in the box, or skipped.
  function familyCell(m) {
    const k = key(m);
    const cell = h("div", { class: "family-cell", "data-family-for": m.name });
    const s = settled.get(k);
    if (s) {
      replace(cell, s.unverified
        ? status("off", "Unverified · usable", "The guess stands, unconfirmed; the Model is usable with its identity uncertain")
        : status("ready", `Confirmed · ${s.family.name}`, `Family ${s.family.id}`));
      return cell;
    }
    if (!m.family.needs_confirmation) {
      replace(cell, status("ready", `Family · ${m.family.name}`, `Family ${m.family.id}`));
      return cell;
    }
    // The guess itself goes into the box the user confirms or corrects, so it
    // is not shown twice.
    replace(cell, status("warn", "Family needs confirmation", "The service is not sure which Family this Model belongs to"));
    return cell;
  }

  function familyCellActions(m) {
    const k = key(m);
    if (settled.has(k) || !m.family.needs_confirmation) return null;
    const input = h("input", {
      class: "input family-input", type: "text", "data-family-input": m.name,
      value: m.family.id, "aria-label": `Model Family for ${m.name}`,
      title: "org/Model — the Family this Model belongs to",
    });
    const confirm = h("button", { class: "btn primary", type: "button", "data-action": "confirm-family" }, "Confirm");
    const skip = h("button", { class: "btn", type: "button", "data-action": "skip-family" }, "Skip");
    confirm.addEventListener("click", () => {
      const id = input.value.trim();
      if (!id) return;
      settled.set(k, { family: { id, name: id.split("/").pop() }, unverified: false });
      draw();
    });
    skip.addEventListener("click", () => {
      settled.set(k, { unverified: true });
      draw();
    });
    return h("div", { class: "family-edit" }, input, h("div", { class: "family-actions" }, confirm, skip));
  }

  function chosen() {
    return scan.models.filter((m) => picked.has(key(m))).map((m) => {
      const k = key(m);
      const item = { files: m.files, name: names.get(k) ?? m.name };
      const s = settled.get(k);
      if (s?.unverified) item.unverified = true;
      else if (s?.family) item.family = s.family;
      else if (!m.family.needs_confirmation) item.family = { id: m.family.id, name: m.family.name };
      return item;
    });
  }

  // The running import, followed on the `imports` topic (the POST only
  // starts it: copying and verifying many GB takes a while).
  let watching = null;
  let offImports = null;
  importBtn.addEventListener("click", () => {
    const models = chosen();
    if (!models.length) return;
    importBtn.disabled = true;
    replace(notice);
    replace(outcomes, h("p", { class: "muted" }, "Starting the import…"));
    ctx.api.post("/api/import", { models, delete_originals: deleteBox.checked }).then(
      (job) => {
        if (!alive) return;
        watching = job.id;
        progress(job);
        offImports?.();
        offImports = ctx.subscribe("imports", (all) => {
          const j = all.imports.find((x) => x.id === watching);
          if (!j || !alive) return;
          if (j.state === "running") { progress(j); return; }
          offImports?.(); offImports = null; watching = null;
          importBtn.disabled = picked.size === 0;
          if (j.state === "failed") {
            replace(notice, errorBanner(j.error, "import-error"));
            if (j.imported.length) report(j, true); else replace(outcomes);
          } else report(j);
        });
      },
      (err) => {
        if (!alive) return;
        importBtn.disabled = picked.size === 0;
        replace(outcomes);
        replace(notice, errorBanner(err, "import-error"));
      },
    );
  });

  function progress(j) {
    const done = j.hashed_bytes + j.copied_bytes + j.verified_bytes;
    const all = Math.max(1, 3 * j.total_bytes);
    replace(outcomes, h("div", { class: "import-progress", id: "import-progress", "data-state": j.state },
      h("p", {}, j.current ? `Importing ${j.current}…` : "Importing…"),
      h("div", { class: "bar", role: "progressbar", "aria-valuemin": 0, "aria-valuemax": 100, "aria-valuenow": Math.round(100 * done / all) },
        h("i", { style: `width: ${(100 * done / all).toFixed(1)}%` })),
      h("p", { class: "muted num" },
        `Read ${bytes(j.hashed_bytes)} · copied ${bytes(j.copied_bytes)} · verified ${bytes(j.verified_bytes)} of ${bytes(j.total_bytes)}`)));
  }

  function report(view, partial = false) {
    if (!partial) replace(notice, h("div", { class: "banner import-notice ok", role: "status", id: "import-ok" },
      `${view.imported.length} ${view.imported.length === 1 ? "Model" : "Models"} reported. `,
      h("a", { href: "#/models-library" }, "See them in the Library")));
    replace(outcomes, h("section", { class: "family", id: "import-outcome-list" },
      h("div", { class: "family-head" }, h("h2", {}, "Import results")),
      h("div", { class: "table-wrap" }, h("table", { class: "table" },
        h("thead", {}, h("tr", {},
          h("th", {}, "Model"), h("th", {}, "Family"), h("th", {}, "Result"),
          h("th", {}, "Originals"))),
        h("tbody", {}, view.imported.map(outcomeRow))))));
  }

  function outcomeRow(r) {
    return h("tr", { "data-imported-id": r.id, "data-duplicate": String(r.duplicate) },
      h("td", {}, r.name),
      h("td", { class: "num" }, r.family_id),
      h("td", {}, r.duplicate
        ? status("off", "Already in the Library · not copied again", "The same contents are already a Model here")
        : status("ready", "Copied and verified", "Every byte was re-hashed against the original")),
      h("td", {}, r.deleted_originals
        ? status("warn", "Deleted after the verified copy")
        : "Kept"));
  }

  // The codes the Import API answers with, in the user's words.
  function errorBanner(err, id) {
    const byCode = {
      invalid_scan_path: `Dalinar can't scan that folder: ${err.message}`,
      invalid_import_request: `The import was refused before anything was copied: ${err.message}`,
      family_needs_confirmation: `A Model Family needs confirming, correcting, or skipping before import: ${err.message}`,
      import_failed: `The import failed: ${err.message}`,
    };
    return h("div", { class: "banner", role: "alert", id }, byCode[err.code] ?? `Import failed: ${err.message}`);
  }

  pathInput.focus();
  return () => { alive = false; offImports?.(); };
}
