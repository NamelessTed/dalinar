// Models → Downloads: the download queue with live progress from the
// `downloads` topic. About two run at once (the service's setting); the rest
// wait as "Queued". Each row shows which Model Source its bytes come from
// (EC-01) and can be paused, resumed or cancelled (cancel deletes what was
// downloaded); finished rows can be dismissed. A failed download says why,
// and gated Models say whether a token is missing or a licence must be
// accepted on Hugging Face. The source is picked on Discover, where a
// download starts.

import { h, replace, useStyles } from "../lib/dom.js";
import { bytes, percent } from "../lib/format.js";
import { status, dash, banner, sourceBadge } from "../models/shared.js";
import { mountConversions } from "../models/conversions.js";

const GATED_TOKEN = new Set(["gated_token_required", "gated_token_rejected"]);

export function mount(root, ctx) {
  useStyles("/css/pages/models.css");
  const summary = h("span", { class: "summary", id: "downloads-summary" });
  const notice = h("div", { id: "downloads-notice", "aria-live": "polite" });
  const body = h("div", { id: "downloads-list" }, h("p", { class: "muted" }, "Loading…"));
  root.append(
    h("section", { "aria-labelledby": "downloads-h" },
      h("div", { class: "page-head" }, h("h1", { id: "downloads-h" }, "Downloads"), summary),
      notice,
      body));
  // Conversions (28) wait on downloads, so they are shown here too.
  const offConversions = mountConversions(root, ctx);

  let alive = true;
  const act = (d, action) => {
    replace(notice);
    const req = action === "dismiss"
      ? ctx.api.delete(`/api/downloads/${encodeURIComponent(d.id)}`)
      : ctx.api.post(`/api/downloads/${encodeURIComponent(d.id)}/${action}`, {});
    req.catch((err) => {
      if (alive) replace(notice, banner(`Couldn't ${action} ${d.model_name}: ${err.message}`, "downloads-error"));
    });
  };

  const off = ctx.subscribe("downloads", (view) => {
    const list = [...view.downloads].reverse(); // newest first
    const count = (s) => list.filter((d) => d.state === s).length;
    const parts = [];
    if (count("downloading")) parts.push(`${count("downloading")} running`);
    if (count("queued")) parts.push(`${count("queued")} queued`);
    if (count("paused")) parts.push(`${count("paused")} paused`);
    parts.push(`up to ${view.max_concurrent} at once`);
    summary.textContent = parts.join(" · ");
    replace(body, list.length ? table(list, act) : empty());
  });
  return () => { alive = false; off(); offConversions(); };
}

function table(list, act) {
  return h("div", { class: "table-wrap" }, h("table", { class: "table" },
    h("thead", {}, h("tr", {},
      h("th", {}, "Model"), h("th", {}, "Model Source"), h("th", {}, "Family"),
      h("th", {}, "Quantization"), h("th", {}, "Progress"), h("th", {}, "State"),
      h("th", { class: "right" }, ""))),
    h("tbody", {}, list.map((d) => row(d, act)))));
}

function row(d, act) {
  return h("tr", { "data-download-id": d.id, "data-state": d.state },
    h("td", {},
      h("div", { class: "model-name" }, d.model_name),
      h("div", { class: "model-sub" }, d.repo_id)),
    h("td", { class: "source-cell", "data-source": d.source }, sourceBadge(d.source)),
    h("td", {}, d.family.name),
    h("td", { class: "num" }, dash(d.quantization)),
    h("td", {}, progress(d)),
    h("td", {}, state(d)),
    h("td", { class: "right" }, actions(d, act)));
}

function progress(d) {
  const pct = percent(d.downloaded_bytes, d.total_bytes);
  return h("div", { class: "progress" },
    h("div", { class: "bar", role: "progressbar", "aria-label": "Downloaded",
      "aria-valuemin": 0, "aria-valuemax": d.total_bytes, "aria-valuenow": d.downloaded_bytes },
      h("i", { style: { width: `${pct}%` } })),
    h("div", { class: "meter-row" },
      h("span", { class: "num" }, `${bytes(d.downloaded_bytes)} / ${bytes(d.total_bytes)}`),
      h("span", { class: "num" }, `${Math.floor(pct)}%`)));
}

function state(d) {
  switch (d.state) {
    case "queued": return status("off", "Queued", "Waiting for a free download slot");
    case "downloading": return status("busy", "Downloading");
    case "paused": return status("off", "Paused", "What was downloaded is kept; resume continues from there");
    case "cancelled": return status("off", "Cancelled", "Its partial files were deleted");
    case "completed":
      return h("a", { href: "#/models-library" }, status("ready", "Verified · in Library"));
    default: return failure(d);
  }
}

function failure(d) {
  const code = d.error?.code;
  const label = code === "checksum_mismatch" ? "Checksum mismatch"
    : GATED_TOKEN.has(code) ? "Needs a Hugging Face token"
    : code === "gated_license_required" ? "Licence not accepted"
    : code === "download_interrupted" ? "Interrupted"
    : "Failed";
  const help = [];
  if (GATED_TOKEN.has(code)) {
    help.push(h("a", { href: "#/settings", "data-help": "settings" }, "Open Settings"));
  }
  if (code === "gated_license_required") {
    help.push(h("a", { href: `https://huggingface.co/${d.repo_id}`, target: "_blank", rel: "noopener noreferrer",
      "data-help": "huggingface" }, `Open ${d.repo_id} on Hugging Face`));
  }
  return h("div", {},
    status("error", label),
    h("div", { class: "row-error" }, d.error?.message ?? "The download failed.",
      code === "download_interrupted" ? null : " Nothing was added to the Library."),
    help.length ? h("div", { class: "row-help" }, ...help) : null);
}

function actions(d, act) {
  const btn = (action, label, extra = "") =>
    h("button", { class: `btn ${extra}`.trim(), type: "button", "data-action": action,
      onclick: (ev) => { ev.currentTarget.disabled = true; act(d, action); } }, label);
  switch (d.state) {
    case "queued":
    case "downloading":
      return h("div", { class: "row-actions" }, btn("pause", "Pause"), btn("cancel", "Cancel", "danger"));
    case "paused":
      return h("div", { class: "row-actions" }, btn("resume", "Resume", "primary"), btn("cancel", "Cancel", "danger"));
    case "failed":
      return h("div", { class: "row-actions" },
        btn("resume", d.error?.code === "download_interrupted" ? "Resume" : "Retry", "primary"),
        btn("dismiss", "Dismiss"));
    default:
      return h("div", { class: "row-actions" }, btn("dismiss", "Dismiss"));
  }
}

function empty() {
  return h("section", { class: "empty", id: "downloads-empty" },
    h("h2", {}, "No downloads"),
    h("p", {}, "Start one from ", h("a", { href: "#/models-discover" }, "Discover"),
      " — there you pick the Model Source it comes from."));
}
