// Devices section: one card per Device plus a Host RAM card, updated live
// from the "host" topic of the streaming channel (never polled).

import { h, replace } from "../lib/dom.js";
import { bytes, usedOfTotal, percent } from "../lib/format.js";

export function mountDevices(section, ctx) {
  const grid = h("div", { class: "card-grid", id: "device-cards" });
  const live = h("span", { class: "status busy", id: "devices-live" }, h("span", { class: "dot" }), "Connecting…");
  replace(section,
    h("div", { style: { display: "flex", alignItems: "baseline", gap: "12px" } },
      h("h2", { id: "devices-h" }, "Devices"), live),
    grid);

  const offConn = ctx.onConnection((ok) => {
    live.className = ok ? "status ready" : "status busy";
    replace(live, h("span", { class: "dot" }), ok ? "Live" : "Reconnecting…");
  });
  const offHost = ctx.subscribe("host", (host) => {
    replace(grid,
      host.devices.length ? host.devices.map(deviceCard) : noDevices(),
      ramCard(host.ram));
  });
  return () => { offConn(); offHost(); };
}

function deviceCard(d) {
  const integrated = d.kind === "integrated";
  const used = percent(d.vram_used_bytes, d.vram_total_bytes);
  const sensors = [
    d.load_percent != null ? ["Load", `${d.load_percent}%`] : null,
    d.temperature_c != null ? ["Temp", `${Math.round(d.temperature_c)}°C`] : null,
    d.power_w != null ? ["Power", `${Math.round(d.power_w)} W`] : null,
  ].filter(Boolean);
  return h("article", { class: "card device-card", "data-device-id": d.id, "data-kind": d.kind },
    h("div", { class: "device-head" },
      h("div", { class: "medallion", "aria-hidden": "true" }, "\u25C6"),
      h("div", {},
        h("div", { class: "device-name" }, `${d.name} · ${d.index}`),
        h("div", { class: "device-sub" },
          [d.architecture, bytes(d.vram_total_bytes)].filter(Boolean).join(" · "),
          h("span", { class: integrated ? "badge info" : "badge muted", title: integrated
            ? "Integrated GPU: its VRAM is borrowed from system RAM"
            : "Discrete GPU with its own VRAM" }, integrated ? "Integrated" : "Discrete")))),
    h("div", { class: "bar", role: "meter", "aria-label": "VRAM used",
      "aria-valuemin": 0, "aria-valuemax": d.vram_total_bytes, "aria-valuenow": d.vram_used_bytes },
      h("i", { style: { width: `${used}%` } })),
    h("div", { class: "meter-row" },
      h("span", { class: "num" }, usedOfTotal(d.vram_used_bytes, d.vram_total_bytes)),
      h("span", { class: "num" }, `${bytes(d.vram_free_bytes)} free`)),
    sensors.length ? h("div", { class: "kpi-row" },
      ...sensors.map(([label, value]) => h("div", { class: "kpi" },
        h("span", { class: "kpi-label" }, label),
        h("span", { class: "num kpi-value" }, value)))) : null);
}

function ramCard(ram) {
  const usedBytes = ram.total_bytes - ram.free_bytes;
  return h("article", { class: "card ram-card", id: "host-ram" },
    h("div", { class: "device-head" },
      h("div", { class: "medallion", "aria-hidden": "true" }, "\u25A6"),
      h("div", {},
        h("div", { class: "device-name" }, "Host RAM"),
        h("div", { class: "device-sub" }, `${bytes(ram.total_bytes)} system memory`))),
    h("div", { class: "bar", role: "meter", "aria-label": "RAM used",
      "aria-valuemin": 0, "aria-valuemax": ram.total_bytes, "aria-valuenow": usedBytes },
      h("i", { class: "secondary", style: { width: `${percent(usedBytes, ram.total_bytes)}%` } })),
    h("div", { class: "meter-row" },
      h("span", { class: "num" }, usedOfTotal(usedBytes, ram.total_bytes)),
      h("span", { class: "num" }, `${bytes(ram.free_bytes)} free`)));
}

function noDevices() {
  return h("article", { class: "card", id: "no-devices" },
    h("div", { class: "device-name" }, "No GPUs detected"),
    h("p", { class: "muted" }, "Dalinar found no AMD GPU on this Host. Models can only run once a Device is available."));
}
