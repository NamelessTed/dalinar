// Models → Discover: search a Model Source (through the service) and download
// a Model into the Library. Results are grouped by Model Family and show
// each Model's format, quantization and size. Download state is live from
// the `downloads` topic.
//
// The query is kept in the hash (#/models-discover/<query>) so a result
// list survives navigation and reloads. `?format=<format>` after it
// (#/models-discover/?format=safetensors, linked from an Engine that reads
// only that format) lists only Models of that format (33). `&source=<name>`
// picks which Model Source is searched (EC-01): the page offers exactly the
// sources the service has an adapter for (`GET /api/sources`), searches
// `/api/sources/<source>/search`, and starts a download naming the source
// that answered, so the Library records where the bytes came from.

import { h, replace, useStyles } from "../lib/dom.js";
import { bytes } from "../lib/format.js";
import { status, formatName, dash, banner, sourceLabel, sourceBadge } from "../models/shared.js";

/** The query, the `?format=` filter and the `&source=` choice in the address. */
function fromHash() {
  const rest = location.hash.replace(/^#\/?models-discover\/?/, "");
  const [q, qs] = rest.split("?");
  const params = new URLSearchParams(qs ?? "");
  return {
    query: decodeURIComponent(q ?? ""),
    format: params.get("format") || null,
    source: params.get("source") || "huggingface",
  };
}

export function mount(root, ctx) {
  useStyles("/css/pages/models.css");
  let format = fromHash().format;
  let source = fromHash().source; // the Model Source being searched
  const input = h("input", {
    class: "input", type: "search", id: "discover-query", name: "q",
    placeholder: "Search a Model Source, e.g. Qwen3 GGUF", "aria-label": "Search a Model Source",
  });
  const go = h("button", { class: "btn primary", type: "submit", id: "discover-search" }, "Search");
  const sourceRow = h("div", { class: "source-row", id: "discover-sources" });
  const results = h("div", { class: "family-list", id: "discover-results" });
  const notice = h("div", { id: "discover-notice" });
  const summary = h("span", { class: "summary", id: "discover-summary" });
  function drawSummary() {
    // The Model Source being offered, and the format filter, in one line.
    replace(summary,
      `${format ? format : "GGUF"} Models from `,
      sourceLabel(source),
      format
        ? [
          " · ",
          h("a", {
            href: "#/models-discover", id: "discover-all-formats", "data-format": format,
            onclick: (ev) => { ev.preventDefault(); format = null; drawSummary(); search(input.value); },
          }, "all formats"),
        ]
        : null);
  }
  drawSummary();
  const formatPicker = h("div", { class: "source-row", id: "discover-formats", role: "group", "aria-label": "Format" },
    h("span", { class: "muted" }, "Format:"),
    formatPick("GGUF", null),
    formatPick("Safetensors", "safetensors"));
  root.append(
    h("section", { "aria-labelledby": "discover-h" },
      h("div", { class: "page-head" }, h("h1", { id: "discover-h" }, "Discover"), summary),
      sourcePicker(),
      formatPicker,
      h("form", { class: "search-row", role: "search", onsubmit: (ev) => { ev.preventDefault(); search(input.value); } },
        input, go),
      notice,
      results));

  // Visible alternative to the `?format=` URL param: switches the Model
  // format Discover searches for (33's "unasked format defaults to GGUF",
  // which otherwise needs a link from a specific Engine, or the URL by
  // hand, to ever change).
  function formatPick(label, value) {
    const chosen = format === value;
    return h("button", {
      class: `btn source-pick${chosen ? " selected" : ""}`, type: "button",
      "data-format-pick": value ?? "gguf", "aria-pressed": String(chosen),
      title: `Search ${label} Models`,
      onclick: (ev) => {
        if (format === value) return;
        format = value;
        const qs = `#/models-discover/${encodeURIComponent(input.value)}${queryParams()}`;
        if (location.hash !== qs) history.replaceState(null, "", qs);
        drawSummary();
        redrawFormatPicker(ev.currentTarget);
        if (input.value.trim()) search(input.value);
      },
    }, label);
  }

  function redrawFormatPicker(btn) {
    for (const b of btn.parentNode.querySelectorAll("button")) {
      const chosen = (b.getAttribute("data-format-pick") === "gguf" ? null : b.getAttribute("data-format-pick")) === format;
      b.classList.toggle("selected", chosen);
      b.setAttribute("aria-pressed", String(chosen));
    }
  }

  let alive = true;
  let last = null; // last SearchView
  let downloads = []; // current DownloadView list

  // EC-01: the sources on offer are the service's own list, never a guess.
  function sourcePicker() {
    const box = h("div", { class: "source-row", id: "discover-sources", role: "group", "aria-label": "Model Source" },
      h("span", { class: "muted" }, "Model Source:"));
    ctx.api.get("/api/sources").then((reply) => {
      const names = reply.sources.map((s) => s.name);
      if (!names.includes(source)) source = names[0] ?? "huggingface";
      replace(box,
        h("span", { class: "muted" }, "Model Source:"),
        names.map((name) => pick(name, names)));
    }, (err) => {
      if (alive) replace(box, h("span", { class: "muted" }, `Model Sources unavailable: ${err.message}`));
    });
    return box;
  }

  function pick(name, names) {
    const chosen = name === source;
    return h("button", {
      class: `btn source-pick${chosen ? " selected" : ""}`, type: "button",
      "data-source": name, "aria-pressed": String(chosen),
      title: `Search ${sourceLabel(name)}; a Model downloaded from here records ${sourceLabel(name)} as its Model Source`,
      onclick: (ev) => {
        const btn = ev.currentTarget;
        if (name === source) return;
        source = name;
        const qs = `#/models-discover/${encodeURIComponent(input.value)}${queryParams()}`;
        if (location.hash !== qs) history.replaceState(null, "", qs);
        drawSummary();
        redrawPicker(btn, names);
        if (input.value.trim()) search(input.value);
        else replace(results, h("p", { class: "muted" }, `Choose a ${sourceLabel(name)} search.`));
      },
    }, sourceLabel(name));
  }

  function redrawPicker(btn, names) {
    for (const b of btn.parentNode.querySelectorAll("button")) {
      const chosen = b.getAttribute("data-source") === source;
      b.classList.toggle("selected", chosen);
      b.setAttribute("aria-pressed", String(chosen));
    }
  }

  function queryParams() {
    const parts = [];
    if (format) parts.push(`format=${encodeURIComponent(format)}`);
    if (source !== "huggingface") parts.push(`source=${encodeURIComponent(source)}`);
    return parts.length ? `?${parts.join("&")}` : "";
  }

  function search(q) {
    q = q.trim();
    if (!q) return;
    const filter = format ? `?format=${encodeURIComponent(format)}` : "";
    const hash = `#/models-discover/${encodeURIComponent(q)}${queryParams()}`;
    if (location.hash !== hash) history.replaceState(null, "", hash);
    go.disabled = true;
    replace(notice);
    replace(results, h("p", { class: "muted" }, `Searching ${sourceLabel(source)}…`));
    const only = format ? `&format=${encodeURIComponent(format)}` : "";
    ctx.api.get(`/api/sources/${encodeURIComponent(source)}/search?q=${encodeURIComponent(q)}${only}`).then(
      (view) => { if (alive) { last = view; draw(); } },
      (err) => { if (alive) { last = null; replace(results); replace(notice, banner(`Search failed: ${err.message}`, "discover-error")); } },
    ).finally(() => { go.disabled = false; });
  }

  function draw() {
    if (!last) return;
    // The answer names the Model Source that served it: the page labels itself
    // from the service's reply, not from what it asked for.
    source = last.source;
    drawSummary();
    replace(results, last.families.length
      ? last.families.map(familySection)
      : h("section", { class: "empty", id: "discover-empty" },
        h("h2", {}, `No ${format ?? "GGUF"} Models found`),
        h("p", {}, `Nothing at ${sourceLabel(last.source)} matched “${last.query}” with ${format ?? "GGUF"} files.`)));
  }

  // ui-polish-10: search results group Model Family (collapsed) → series
  // (the publishing org the repo belongs to, collapsed) → exact files.
  // Family identity is untouched; this is a display concept only.
  function orgOf(m) {
    return m.repo_id.split("/")[0] || "unknown";
  }

  function familySection(f) {
    const byOrg = new Map();
    for (const m of f.models) {
      const org = orgOf(m);
      if (!byOrg.has(org)) byOrg.set(org, []);
      byOrg.get(org).push(m);
    }
    const section = h("section", { class: "family", "data-family-id": f.id, "data-source": last.source, "data-collapsed": "true" });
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
      h("span", { class: "family-usage" }, `${f.models.length} ${f.models.length === 1 ? "Model" : "Models"}`),
      h("span", { class: "family-caret" }, "▸"));
    const body = h("div", { class: "family-body" },
      [...byOrg].map(([org, models]) => seriesSection(f, org, models)));
    section.append(toggle, body);
    return section;
  }

  function seriesSection(f, org, models) {
    // Sort state lives on THIS node: sorting one series never reorders
    // sibling series or the top-level Families.
    const state = { key: null, dir: "asc" };
    const section = h("section", { class: "series", "data-family-id": f.id, "data-org": org, "data-collapsed": "true" });
    const toggle = h("button", {
      class: "series-toggle", type: "button", "aria-expanded": "false",
      title: "Show or hide this series' files",
      onclick: () => {
        const expanded = toggle.getAttribute("aria-expanded") !== "true";
        toggle.setAttribute("aria-expanded", String(expanded));
        section.setAttribute("data-collapsed", String(!expanded));
      },
    },
      h("span", { class: "series-name" }, org),
      h("span", { class: "series-usage" }, `${models.length} file${models.length === 1 ? "" : "s"}`),
      h("span", { class: "family-caret" }, "▸"));

    const thead = h("thead", {}, h("tr", {},
      sortTh("name", "Model"),
      h("th", {}, "Format"),
      sortTh("quantization", "Quantization"),
      h("th", {}, "Architecture"),
      sortTh("size_bytes", "Size", "right"),
      h("th", {}, "")));
    const tbody = h("tbody", {});

    function sortTh(key, label, cls) {
      return h("th", { class: `sortable${cls ? ` ${cls}` : ""}`, "data-sort": key, title: `Sort by ${label.toLowerCase()}`, onclick: () => {
        if (state.key === key) state.dir = state.dir === "asc" ? "desc" : "asc";
        else { state.key = key; state.dir = "asc"; }
        renderRows();
      } }, label);
    }

    function compareImpl(a, b) {
      if (state.key === "size_bytes") return a.size_bytes - b.size_bytes;
      if (state.key === "quantization") return (a.quantization ?? "").localeCompare(b.quantization ?? "");
      return a.name.localeCompare(b.name);
    }

    function renderRows() {
      const sorted = [...models];
      if (state.key) {
        const sign = state.dir === "asc" ? 1 : -1;
        sorted.sort((a, b) => sign * compareImpl(a, b));
      }
      tbody.replaceChildren(...sorted.map(modelRow));
      for (const th of thead.querySelectorAll("th[data-sort]")) {
        const active = th.getAttribute("data-sort") === state.key;
        th.classList.toggle("sorted", active);
        th.setAttribute("aria-sort", active ? (state.dir === "asc" ? "ascending" : "descending") : "none");
        const label = th.textContent.replace(/\s*[▲▼]$/, "");
        th.textContent = active ? `${label} ${state.dir === "asc" ? "▲" : "▼"}` : label;
      }
    }

    const body = h("div", { class: "series-body" },
      h("div", { class: "table-wrap" }, h("table", { class: "table" }, thead, tbody)));
    section.append(toggle, body);
    renderRows();
    return section;
  }

  function modelRow(m) {
    return h("tr", { "data-repo-id": m.repo_id, "data-file": m.file, "data-source": last.source },
      h("td", {},
        h("div", { class: "model-name" }, m.name, " ", sourceBadge(last.source)),
        h("div", { class: "model-sub" }, m.repo_id, m.file_count > 1 ? ` · ${m.file_count} files` : null)),
      h("td", {}, formatName(m.format)),
      h("td", { class: "num" }, dash(m.quantization)),
      h("td", { class: "num" }, dash(m.architecture)),
      h("td", { class: "right num" }, bytes(m.size_bytes)),
      h("td", { class: "right" }, action(m)));
  }

  function action(m) {
    const d = downloads.find((x) => x.repo_id === m.repo_id && x.file === m.file
      && !["failed", "cancelled"].includes(x.state));
    if (m.in_library || d?.state === "completed") {
      return h("a", { href: "#/models-library" }, status("ready", "In Library"));
    }
    if (d) {
      const [kind, label] = d.state === "downloading" ? ["busy", "Downloading…"]
        : d.state === "queued" ? ["off", "Queued"] : ["off", "Paused"];
      return h("a", { href: "#/models-downloads" }, status(kind, label));
    }
    const gated = m.gated
      ? h("span", { class: "gated-note", title: "Gated on Hugging Face: downloading needs your Hugging Face token "
          + "(Settings) from an account that accepted this Model's licence." },
        status("warn", "Gated · needs token + licence"))
      : null;
    const btn = h("button", { class: "btn", type: "button", "data-action": "download" }, "Download");
    const cell = h("div", {}, btn, gated);
    btn.addEventListener("click", () => {
      btn.disabled = true;
      replace(notice);
      // The source is named with the Model, so the queue and the Library
      // record where the bytes came from.
      ctx.api.post("/api/downloads", { repo_id: m.repo_id, file: m.file, source: last.source }).then(
        (view) => { downloads = [...downloads.filter((x) => x.id !== view.id), view]; draw(); },
        (err) => {
          btn.disabled = false;
          if (alive) replace(notice, banner(`Couldn't download ${m.name}: ${err.message}`, "discover-error"));
        });
    });
    return cell;
  }

  const off = ctx.subscribe("downloads", (view) => { downloads = view.downloads; draw(); });
  const initial = fromHash();
  if (initial.query) { input.value = initial.query; source = initial.source; drawSummary(); search(initial.query); } else { input.focus(); }
  return () => { alive = false; off(); };
}
