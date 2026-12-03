// The Footprint Estimate beside the Launch Profile editor (09): predicted
// memory per Device and in system RAM against what is free right now, and
// the service's warnings. Warnings never block saving or starting.
//
// The service does all the arithmetic and owns the warning rules (Designed
// Offload, integrated Devices, other Instances): this panel only sends the
// draft the editor has and draws the answer, so it knows no Engine. It asks
// again whenever the draft changes and whenever the `host` or `instances`
// topic moves (free memory is live), never on a timer.

import { h, replace } from "../lib/dom.js";
import { bytes, percent } from "../lib/format.js";

/** Mount into `root`; returns `{ update(draft), destroy() }`. `draft` is the
 * body the editor would save (or null when it isn't complete yet). */
export function mountFootprint(root, ctx) {
  let draft = null;
  let sent = 0;      // request counter: only the latest answer is drawn
  let timer = null;
  let alive = true;

  const ask = () => {
    clearTimeout(timer);
    timer = setTimeout(run, 120); // typing in a number box sends one request
  };

  async function run() {
    if (!alive) return;
    if (!draft) {
      replace(root, heading(), h("p", { class: "muted" }, "Choose a Model and a Device to see the estimate."));
      return;
    }
    const n = ++sent;
    try {
      const estimate = await ctx.api.post("/api/footprint-estimates", draft);
      if (alive && n === sent) draw(estimate);
    } catch (err) {
      if (alive && n === sent) {
        replace(root, heading(), h("p", { class: "muted", id: "footprint-none" }, `No estimate: ${err.message}`));
      }
    }
  }

  function heading() {
    return h("h2", { id: "footprint-h" }, "Footprint Estimate");
  }

  function draw(e) {
    replace(root,
      heading(),
      warnings(e.warnings),
      notes(e.notes ?? []),
      ...e.devices.map(device),
      ram(e.ram),
      h("p", { class: "muted footprint-foot" },
        "An estimate, never a limit: you can save and start whatever it says. ",
        e.model_layers != null ? `${e.layers_on_gpu ?? e.model_layers} of ${e.model_layers} layers on the GPU.` : ""));
  }

  function warnings(list) {
    if (!list.length) {
      return h("div", { class: "status ready", id: "footprint-fits" }, h("span", { class: "dot" }), "Fits in what is free now");
    }
    return h("ul", { class: "footprint-warnings", id: "footprint-warnings" },
      list.map((w) => h("li", { class: "status warn", "data-warning": w.code },
        h("span", { class: "dot" }), h("span", {}, `⚠ ${w.message}`))));
  }

  /** Facts, not problems (partial offload chosen on purpose): muted. */
  function notes(list) {
    if (!list.length) return null;
    return h("ul", { class: "footprint-notes", id: "footprint-notes" },
      list.map((n) => h("li", { class: "muted", "data-note": n.code }, n.message)));
  }

  function device(d, i, all) {
    const fromRam = d.counts_against === "system_ram";
    const over = !fromRam && d.vram_bytes > d.free_bytes && !d.designed_offload_bytes;
    return h("section", { class: "footprint-block", "data-device-id": d.device_id },
      h("h3", {}, d.name,
        all.length > 1 && i === 0 ? h("span", { class: "muted" }, " · Primary") : null,
        d.split_percent != null ? h("span", { class: "muted num" }, ` · ${d.split_percent} %`) : null,
        h("span", { class: "muted" }, fromRam ? " · uses system RAM" : " · VRAM")),
      meter(d.vram_bytes, d.free_bytes, over),
      rows([
        ["Weights", d.weights_bytes],
        ["Context cache", d.context_cache_bytes],
        ["Compute buffer", d.compute_buffer_bytes],
        ["Engine overhead", d.overhead_bytes],
        ...(d.drafter_bytes ? [["Drafter", d.drafter_bytes]] : []),
      ], d.vram_bytes),
      line(`${bytes(d.free_bytes)} free now${fromRam ? " in system RAM" : ""}`
        + (d.reserved_bytes ? ` (after ${bytes(d.reserved_bytes)} for Instances still loading)` : "")),
      d.designed_offload_bytes
        ? line(`About ${bytes(d.designed_offload_bytes)} goes to system RAM, as this Engine is designed to.`)
        : null,
      d.shared_with.length
        ? line(`Shared with ${d.shared_with.map((s) => `${s.name} (${s.state})`).join(", ")}`)
        : null);
  }

  function ram(r) {
    const needed = r.bytes + r.integrated_devices_bytes;
    return h("section", { class: "footprint-block", id: "footprint-ram" },
      h("h3", {}, "System RAM"),
      meter(needed, r.free_bytes, needed > r.free_bytes),
      rows([
        ["Weights left in RAM", r.weights_bytes],
        ["Their context cache", r.context_cache_bytes],
        ["Engine overhead", r.overhead_bytes],
        ["Reserved by settings", r.settings_bytes],
        ["Integrated Devices", r.integrated_devices_bytes],
      ].filter(([, v]) => v !== 0), needed),
      line(`${bytes(r.free_bytes)} free now`
        + (r.reserved_bytes ? ` (after ${bytes(r.reserved_bytes)} for Instances still loading)` : "")));
  }

  function meter(need, free, over) {
    return h("div", { class: `bar footprint-bar${over ? " over" : ""}`, role: "img",
      "aria-label": `${bytes(need)} predicted, ${bytes(free)} free` },
    h("i", { style: { width: `${percent(need, Math.max(need, free))}%` } }));
  }

  function rows(list, total) {
    return h("table", { class: "footprint-rows" }, h("tbody", {},
      list.map(([label, v]) => h("tr", {}, h("td", {}, label),
        h("td", { class: "num right" }, v == null ? "not known" : bytes(v)))),
      h("tr", { class: "total" }, h("td", {}, "Predicted"), h("td", { class: "num right" }, bytes(total)))));
  }

  const line = (text) => h("p", { class: "footprint-line" }, text);

  const offs = [
    ctx.subscribe("host", () => { if (draft) ask(); }),
    ctx.subscribe("instances", () => { if (draft) ask(); }),
  ];
  run();
  return {
    update(next) {
      const same = JSON.stringify(next) === JSON.stringify(draft);
      draft = next;
      if (!same) ask();
    },
    destroy() {
      alive = false;
      clearTimeout(timer);
      offs.forEach((off) => off());
    },
  };
}
