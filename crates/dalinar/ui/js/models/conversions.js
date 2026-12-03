// Conversions (28): Models an Engine only offers as a Source Checkpoint to convert
// (an Engine Manifest's `convert` Paired Models). Live from the `conversions` topic: the
// Source Checkpoint downloading, then the Engine's converter running (its latest
// line, how much of the output it has written), then the new Model in the
// Library. Afterwards it asks whether to keep the Source Checkpoint; Keep is
// the default, and not answering keeps it too.

import { h, replace } from "../lib/dom.js";
import { bytes, percent } from "../lib/format.js";
import { status, banner } from "./shared.js";

/** Draw the conversions into `el`; returns the cleanup function. */
export function mountConversions(el, ctx) {
  let alive = true;
  const notice = h("div", { id: "conversions-notice", "aria-live": "polite" });
  const list = h("div", { id: "conversions-list" });
  const section = h("section", { "aria-labelledby": "conversions-h", id: "conversions", hidden: true },
    h("h2", { id: "conversions-h" }, "Conversions"),
    h("p", { class: "muted" },
      "Models published only as a Source Checkpoint are downloaded, then converted on this Host by their Engine's own converter."),
    notice,
    list);
  el.append(section);

  const fail = (what, err) => {
    if (alive) replace(notice, banner(`Couldn't ${what}: ${err.message}`, "conversions-error"));
  };
  const act = {
    source: (c, keep, confirm = false) => {
      replace(notice);
      ctx.api.post(`/api/conversions/${encodeURIComponent(c.id)}/source`, { keep, confirm })
        .catch((err) => {
          if (err.code === "model_used_by_profiles") {
            replace(notice, h("div", { class: "banner", role: "alert" }, err.message, " ",
              h("button", { class: "btn danger", type: "button", "data-action": "delete-source-anyway",
                onclick: () => act.source(c, false, true) }, "Delete it anyway"),
              h("button", { class: "btn", type: "button", onclick: () => act.source(c, true) }, "Keep it")));
          } else {
            fail("answer", err);
          }
        });
    },
    cancel: (c) => ctx.api.post(`/api/conversions/${encodeURIComponent(c.id)}/cancel`, {})
      .catch((err) => fail(`cancel ${c.name}`, err)),
    dismiss: (c) => ctx.api.delete(`/api/conversions/${encodeURIComponent(c.id)}`)
      .catch((err) => fail(`dismiss ${c.name}`, err)),
  };

  const off = ctx.subscribe("conversions", (view) => {
    const items = [...view.conversions].reverse(); // newest first
    section.hidden = items.length === 0;
    replace(list, items.map((c) => card(c, act)));
  });
  return () => { alive = false; off(); };
}

function card(c, act) {
  return h("article", { class: "card conversion", "data-conversion-id": c.id, "data-state": c.state },
    h("div", { class: "conversion-head" },
      h("div", {},
        h("div", { class: "model-name" }, c.name),
        h("div", { class: "model-sub" }, `${c.family.name} · from ${c.sources.map((s) => s.repo_id).join(" + ")}`)),
      state(c)),
    body(c, act));
}

function state(c) {
  switch (c.state) {
    case "downloading": return status("busy", "Downloading the Source Checkpoint");
    case "converting": return status("busy", "Converting");
    case "completed": return h("a", { href: "#/models-library" }, status("ready", "Converted · in Library"));
    case "cancelled": return status("off", "Cancelled");
    default: return status("error", "Failed");
  }
}

function body(c, act) {
  const p = c.progress;
  const btn = (action, label, onclick, extra = "") =>
    h("button", { class: `btn ${extra}`.trim(), type: "button", "data-action": action,
      onclick: (ev) => { ev.currentTarget.disabled = true; onclick(); } }, label);
  switch (c.state) {
    case "downloading":
      return [
        meter("Source Checkpoint downloaded", p.downloaded_bytes, p.total_bytes),
        h("div", { class: "row-actions" }, btn("cancel", "Cancel", () => act.cancel(c), "danger")),
      ];
    case "converting":
      return [
        meter("Converted output written", p.output_bytes, p.expected_output_bytes ?? 0, true),
        p.last_line ? h("pre", { class: "conversion-line mono", "data-last-line": "" }, p.last_line) : null,
        h("p", { class: "muted" }, "Large conversions can take about an hour."),
        h("div", { class: "row-actions" }, btn("cancel", "Cancel", () => act.cancel(c), "danger")),
      ];
    case "completed":
      return [sourcePrompt(c, act, btn), h("div", { class: "row-actions" }, btn("dismiss", "Dismiss", () => act.dismiss(c)))];
    case "cancelled":
      return h("div", { class: "row-actions" }, btn("dismiss", "Dismiss", () => act.dismiss(c)));
    default:
      return [
        h("pre", { class: "row-error mono" }, c.error?.message ?? "The conversion failed."),
        h("div", { class: "row-actions" }, btn("dismiss", "Dismiss", () => act.dismiss(c))),
      ];
  }
}

// After converting: keep the Source Checkpoint (the default, and what
// happens without an answer) or delete it.
function sourcePrompt(c, act, btn) {
  const repos = c.sources.map((s) => s.repo_id).join(" and ");
  switch (c.source_decision) {
    case "kept": return h("p", { class: "muted", "data-source-decision": "kept" }, `Kept the Source Checkpoint (${repos}).`);
    case "deleted": return h("p", { class: "muted", "data-source-decision": "deleted" }, `Deleted the Source Checkpoint (${repos}).`);
    default: {
      const keep = btn("keep-source", "Keep it", () => act.source(c, true), "primary");
      keep.autofocus = true;
      return h("div", { class: "conversion-prompt", role: "group", "aria-label": "Keep the Source Checkpoint?",
        "data-source-decision": "pending" },
        h("p", {}, `Keep the Source Checkpoint (${repos})? Other Engines may run it as it is; deleting it frees its disk space. Kept unless you delete it.`),
        h("div", { class: "row-actions" }, keep,
          btn("delete-source", "Delete the Source Checkpoint", () => act.source(c, false), "danger")));
    }
  }
}

// `approx`: the total is upstream's size for the output, not an exact one.
function meter(label, done, total, approx = false) {
  const pct = percent(done, total);
  return h("div", { class: "progress" },
    h("div", { class: "bar", role: "progressbar", "aria-label": label,
      "aria-valuemin": 0, "aria-valuemax": total, "aria-valuenow": done },
      h("i", { style: { width: `${total ? pct : 0}%` } })),
    h("div", { class: "meter-row" },
      h("span", { class: "num" }, total ? `${bytes(done)} / ${approx ? "about " : ""}${bytes(total)}` : bytes(done)),
      total ? h("span", { class: "num" }, `${Math.floor(Math.min(pct, 100))}%`) : null));
}
