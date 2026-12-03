// Dashboard Instances table (18): every active Instance plus the single
// most-recently-stopped Instance, with Devices, throughput and memory.
// throughput and memory. State and the Instance→Device mapping come from the
// pushed "instances" topic, live numbers from "instance_metrics", Device
// labels from "host" — all pushed, never polled. It reads only topic
// vocabulary: it knows no Engine, no metric names, no launch flags.

import { h, replace } from "../lib/dom.js";
import { bytes } from "../lib/format.js";
import { instanceStatus, deviceLabel, isActive } from "../instances/shared.js";
import { dashboardInstances } from "./scope.js";

export function mountInstances(section, ctx) {
  const table = h("table", { class: "table", id: "dash-instance-table" });
  const notice = h("div", { class: "banner", role: "alert", id: "dash-instance-notice", hidden: true });
  replace(section,
    h("div", { style: { display: "flex", alignItems: "baseline", gap: "12px" } },
      h("h2", { id: "dash-instances-h" }, "Instances"),
      h("a", { class: "muted", href: "#/instances" }, "All instances →")),
    h("div", { class: "table-wrap" }, table),
    notice);

  function showError(err) {
    replace(notice, err?.message ?? String(err));
    notice.hidden = false;
  }

  function clearError() {
    replace(notice);
    notice.hidden = true;
  }

  async function stop(inst) {
    clearError();
    try {
      await ctx.api.post(`/api/instances/${inst.id}/stop`);
    } catch (err) {
      showError(err);
    }
  }

  async function dismiss(inst) {
    clearError();
    try {
      await ctx.api.delete(`/api/instances/${inst.id}`);
    } catch (err) {
      showError(err);
    }
  }

  async function start(inst) {
    clearError();
    try {
      await ctx.api.post("/api/instances", { launch_profile_id: inst.launch_profile_id });
    } catch (err) {
      showError(err);
    }
  }

  let instances = null;
  let host = null;
  let metrics = new Map();

  const render = () => {
    if (!instances) return;
    const rows = dashboardInstances(instances);
    replace(table,
      h("tr", {},
        h("th", {}, "Launch Profile"), h("th", {}, "State"), h("th", {}, "Devices"),
        h("th", { class: "right" }, "Encode · Decode · Active"),
        h("th", { class: "right" }, "Memory (actual / est.)"),
        h("th", { class: "right" }, "Actions")),
      ...(rows.length ? rows.map(row) : [emptyRow()]));
  };

  const row = (inst) => {
    const m = metrics.get(inst.id) ?? {};
    const devices = (inst.devices ?? []).map((d) => deviceLabel(host, d)).join(", ");
    return h("tr", { "data-instance-id": inst.id },
      h("td", {}, inst.name),
      h("td", {}, instanceStatus(inst)),
      h("td", { class: "mono" }, devices || "–"),
      h("td", { class: "num right", "aria-label": "Token rate and active requests" }, throughput(m)),
      h("td", { class: "num right" }, memory(inst, m)),
      h("td", { class: "right actions" },
        isActive(inst)
          ? h("button", { class: "btn", type: "button", "data-action": "stop", disabled: inst.state === "stopping",
            title: inst.state === "stopping" ? "Already stopping" : "Stop this Instance",
            onclick: () => stop(inst) }, "Stop")
          : inst.state === "stopped"
            ? h("button", { class: "btn", type: "button", "data-action": "start", title: "Start a new Instance from this Launch Profile",
              onclick: () => start(inst) }, "Start")
            : null,
        !isActive(inst)
          ? h("button", { class: "btn", type: "button", "data-action": "dismiss", title: "Remove this Instance permanently",
            onclick: () => dismiss(inst) }, "Dismiss")
          : null));
  };

  const throughput = (m) => {
    const enc = m.encode_tokens_per_second != null ? `${m.encode_tokens_per_second.toFixed(1)} enc` : "n/a";
    const dec = m.decode_tokens_per_second != null ? `${m.decode_tokens_per_second.toFixed(1)} dec` : "n/a";
    const act = m.active_requests != null ? `${m.active_requests} active` : "n/a";
    return `${enc} · ${dec} · ${act}`;
  };

  const memory = (inst, m) => {
    if (m.memory_actual_bytes != null) {
      return m.memory_estimate_bytes != null
        ? `${bytes(m.memory_actual_bytes)} / ${bytes(m.memory_estimate_bytes)}`
        : `${bytes(m.memory_actual_bytes)} · no estimate`;
    }
    if (m.memory_estimate_bytes != null) {
      // No reading of what it holds (yet): the Footprint Estimate alone. Its
      // warnings, with the Designed Offload rules, are the Launch Profile
      // editor's, so none is second-guessed here.
      return `est. ${bytes(m.memory_estimate_bytes)}`;
    }
    return "–";
  };

  const offInstances = ctx.subscribe("instances", (view) => { instances = view.instances; render(); });
  const offMetrics = ctx.subscribe("instance_metrics", (view) => {
    metrics = new Map((view.instances ?? []).map((r) => [r.instance_id, r]));
    render();
  });
  const offHost = ctx.subscribe("host", (h2) => { host = h2; render(); });
  return () => { offInstances(); offMetrics(); offHost(); };
}

function emptyRow() {
  return h("tr", {}, h("td", { colspan: 6, class: "muted" },
    "No Instance is holding a Device. Start one from Launch Profiles."));
}
