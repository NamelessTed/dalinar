// Pieces shared by the Instances and Launch Profiles pages.

import { h } from "../lib/dom.js";

const STATES = {
  starting: ["busy", "Starting"],
  ready: ["ready", "Ready"],
  stopping: ["busy", "Stopping"],
  stopped: ["off", "Stopped"],
  crashed: ["error", "Crashed"],
  restarting: ["warn", "Restarting"],
  failed: ["error", "Failed"],
};

/** States that carry a crash in `error` (the latest one). */
export function hasCrash(inst) {
  return ["crashed", "restarting", "failed"].includes(inst.state) && !!inst.error;
}

/** An Instance state as a status label (dot + text, never color-only). */
export function instanceStatus(inst) {
  const [kind, label] = STATES[inst.state] ?? ["off", inst.state];
  const reason = hasCrash(inst) ? REASONS[inst.error.code] : null;
  return h("span", {
    class: `status ${kind}`, "data-state": inst.state, title: inst.error?.message ?? "",
  }, h("span", { class: "dot" }), reason ? `${label} · ${reason}` : label);
}

const REASONS = {
  out_of_memory: "out of memory",
  out_of_vram: "out of VRAM",
  exited: "exited",
  health_check_timeout: "never became ready",
  container_start_failed: "didn't start",
  container_lost: "lost",
};

/** True while the Instance holds (or is about to take back) its Devices;
 * same rule as the service's `InstanceState::is_active`. */
export function isActive(inst) {
  return ["starting", "ready", "stopping", "restarting"].includes(inst.state);
}

/** The crash notice: the reason, what the restart policy did about it, and
 * the Engine's last log lines. Empty unless the Instance crashed. */
export function crashNotice(inst, attrs = {}) {
  if (!hasCrash(inst)) return null;
  const policy = {
    crashed: "It isn't restarted automatically: its Launch Profile isn't autostart. Start it again when ready.",
    restarting: `Restarting automatically (attempt ${inst.restarts} of ${inst.max_restarts})`
      + (inst.restart_delay_ms != null ? ` in ${seconds(inst.restart_delay_ms)}.` : "."),
    failed: `Gave up after ${inst.restarts} automatic restart${inst.restarts === 1 ? "" : "s"}; it crashed every time. `
      + "Fix the cause, then start it again.",
  }[inst.state];
  const tail = inst.error.log_tail?.length ? h("pre", { class: "log tail" }, inst.error.log_tail.join("\n")) : null;
  // The last line is the one that matters: open the tail scrolled to it.
  if (tail) setTimeout(() => { tail.scrollTop = tail.scrollHeight; });
  return h("div", {
    class: `crash-report ${inst.state}`, role: "alert", "data-state": inst.state,
    "data-reason": inst.error.code, ...attrs,
  },
    h("p", {}, h("span", { class: inst.state === "restarting" ? "warn-text" : "error-text" },
      inst.state === "restarting" ? "\u26A0 " : "\u2716 "), inst.error.message),
    h("p", { class: "muted policy" }, policy),
    tail
      ? h("details", { class: "crash-log", open: true },
        h("summary", {}, `Last ${inst.error.log_tail.length} log line${inst.error.log_tail.length === 1 ? "" : "s"}`),
        tail)
      : h("p", { class: "muted" }, "The Engine logged nothing before it ended."));
}

function seconds(ms) {
  return ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(ms % 1000 ? 1 : 0)} s`;
}

/** "AMD Radeon RX 9060 XT · 0" for a Device id, from the `host` topic. */
export function deviceLabel(host, id) {
  const d = host?.devices?.find((x) => x.id === id);
  return d ? `${d.name.replace(/^AMD /, "")} · ${d.index}` : id;
}

export function since(unixSeconds) {
  if (!unixSeconds) return "–";
  return new Date(unixSeconds * 1000).toLocaleTimeString();
}
