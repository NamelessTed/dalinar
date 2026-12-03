// Dashboard: one small throughput chart per active Instance (ui-polish-07).
// Seeded by `GET /api/instances/{id}/metrics-history` on mount (the backlog),
// then layered with live `instance_metrics` ticks — merged by time, so a
// reload and the live topic agree. Each chart shows encode and decode as
// two lines, with the current and (trailing-10-minute, live-recalculated)
// median called out as text above the chart.

import { h, replace } from "../lib/dom.js";

const WINDOW_SEC = 600;

/** Median of the non-null values (even count: the mean of the middle two). */
function median(values) {
  const n = values.length;
  if (n === 0) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(n / 2);
  return n % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

export function mountGraph(section, ctx) {
  const grid = h("div", { class: "graph-grid", id: "throughput-graphs" });
  replace(section,
    h("div", { style: { display: "flex", alignItems: "baseline", gap: "12px" } },
      h("h2", { id: "dash-throughput-h" }, "Throughput — last 10 minutes")),
    grid);

  /** @type {Map<string, { name: string, raw: Map<number, {t, encode, decode}> }>} id → state */
  const histories = new Map();

  function windowSamples(id) {
    const hist = histories.get(id);
    if (!hist) return [];
    const now = Math.floor(Date.now() / 1000);
    return [...hist.raw.values()]
      .filter((s) => s.t >= now - WINDOW_SEC)
      .sort((a, b) => a.t - b.t);
  }

  async function ensureBacklog(inst) {
    if (histories.has(inst.id)) return;
    histories.set(inst.id, { name: inst.name, raw: new Map() });
    try {
      const view = await ctx.api.get(`/api/instances/${inst.id}/metrics-history`);
      const hist = histories.get(inst.id);
      hist.name = hist.name ?? inst.name;
      for (const s of view?.samples ?? []) {
        hist.raw.set(s.t, { t: s.t, encode: s.encode ?? null, decode: s.decode ?? null });
      }
    } catch {
      // The backlog is a convenience; a missing Instance or a failed fetch
      // just means the chart starts empty and fills in from live ticks.
    }
    render();
  }

  function render() {
    const entries = [...histories.entries()].filter(([, hist]) => hist.raw.size > 0);
    replace(grid,
      entries.length ? entries.map(([id, hist]) => card(id, hist)) : h("p", { class: "muted" },
        "No active Instance."));
  };

  function card(id, hist) {
    const samples = windowSamples(id);
    const enc = samples.map((s) => s.encode).filter((v) => v != null);
    const dec = samples.map((s) => s.decode).filter((v) => v != null);
    const lastSample = samples[samples.length - 1];
    const encNow = lastSample?.encode ?? null;
    const decNow = lastSample?.decode ?? null;
    const encMedian = median(enc);
    const decMedian = median(dec);
    return h("article", { class: "card graph-card", "data-instance-id": id },
      h("div", { class: "graph-head" },
        h("span", { class: "graph-name", title: "Launch Profile" }, hist.name ?? id)),
      h("div", { class: "graph-stats" },
        h("span", { class: "num" }, encNow != null ? `${encNow.toFixed(1)} enc/s` : "enc n/a"),
        h("span", { class: "num" }, decNow != null ? `${decNow.toFixed(1)} dec/s` : "dec n/a"),
        h("span", { class: "muted" }, encMedian != null ? `med ${encMedian.toFixed(1)} enc/s` : "med n/a"),
        h("span", { class: "muted" }, decMedian != null ? `med ${decMedian.toFixed(1)} dec/s` : "med n/a")),
      chart(samples));
  };

  /** An SVG pair of lines: encode in gold, decode in storm. */
  function chart(samples) {
    const width = 260, height = 84, pad = 6;
    const enc = samples.map((s) => s.encode).filter((v) => v != null);
    const dec = samples.map((s) => s.decode).filter((v) => v != null);
    const all = [...enc, ...dec];
    if (all.length < 1 || samples.length < 1) {
      return h("svg", { class: "graph", viewBox: `0 0 ${width} ${height}`, role: "img",
        "aria-label": "No data yet" },
        h("text", { x: width / 2, y: height / 2, "text-anchor": "middle", class: "graph-empty" },
          "waiting for samples…"));
    }
    const max = Math.max(...all);
    const scale = max > 0 ? (height - 2 * pad) / max : 1;
    const t0 = samples[0].t;
    const t1 = samples[samples.length - 1].t;
    const span = Math.max(1, t1 - t0);
    const xOf = (t) => pad + ((t - t0) / span) * (width - 2 * pad);
    const yOf = (v) => height - pad - v * scale;

    const poly = (key) => samples
      .filter((s) => s[key] != null)
      .map((s) => `${xOf(s.t).toFixed(1)},${yOf(s[key]).toFixed(1)}`)
      .join(" ");

    return h("svg", { class: "graph", viewBox: `0 0 ${width} ${height}`, role: "img",
      "aria-label": "Encode/decode tokens per second, last 10 minutes" },
      enc.length ? h("polyline", { class: "graph-line enc", points: poly("encode") }) : null,
      dec.length ? h("polyline", { class: "graph-line dec", points: poly("decode") }) : null);
  };

  const offInstances = ctx.subscribe("instances", (view) => {
    const active = (view?.instances ?? []).filter((i) => ["starting", "ready", "stopping", "restarting"].includes(i.state));
    const ids = new Set(active.map((i) => i.id));
    // Drop graphs for Instances that are gone or stopped.
    for (const id of [...histories.keys()]) {
      if (!ids.has(id)) histories.delete(id);
    }
    for (const inst of active) ensureBacklog(inst);
    render();
  });

  const offMetrics = ctx.subscribe("instance_metrics", (view) => {
    const now = Math.floor(Date.now() / 1000);
    for (const row of view?.instances ?? []) {
      const hist = histories.get(row.instance_id);
      if (!hist) {
        // The Instance appeared live and was never back-logged (race).
        histories.set(row.instance_id, { name: null, raw: new Map() });
      }
      const hist2 = histories.get(row.instance_id);
      hist2.raw.set(now, { t: now, encode: row.encode_tokens_per_second ?? null,
        decode: row.decode_tokens_per_second ?? null });
    }
    render();
  });

  return () => { offInstances(); offMetrics(); };
}
