// Top bar: Host name, Gateway address (copy), network-access indicator, a
// crash notice when Instances crashed, and the always-visible Kill All
// button (11). A browser on another machine also gets Log out (19). When a
// newer Dalinar release is on offer, or an update is under way, a notice
// links to Settings, where the user approves it (23).

import { h, replace } from "./lib/dom.js";
import { api } from "./lib/api.js";
import { subscribe } from "./lib/events.js";
import { isActive } from "./instances/shared.js";

export function mountTopbar(el, ctx) {
  const host = h("span", { class: "host" }, "…");
  const addr = h("span", { class: "addr", title: "Gateway address" }, "…");
  const access = h("a", { class: "muted", id: "network-access", href: "#/gateway-access" }, "");
  const logout = ctx?.session && !ctx.session.host
    ? h("button", { class: "btn", type: "button", id: "logout", onclick: () => logOut() }, "Log out")
    : null;
  // Crashed / failed Instances, linking to the latest one's crash notice.
  const crashes = h("span", { id: "crash-indicator", "aria-live": "polite" });
  const update = h("span", { id: "self-update-notice", "aria-live": "polite" });
  const kill = h("button", {
    class: "btn danger",
    id: "kill-all",
    type: "button",
    disabled: true,
    title: "No Instance is running",
    onclick: () => killAll(),
  }, "Kill All");

  replace(el, host, addr, h("span", { class: "spacer" }), update, crashes, access, logout, kill);

  // Network access indicator, live (19).
  subscribe("access", (a) => {
    const keys = a.api_keys?.length ?? 0;
    access.textContent = a.network_access
      ? `\u{1F310} Network access on \u00B7 ${keys} API key${keys === 1 ? "" : "s"}`
      : "\u{1F512} This Host only";
    access.title = a.network_access
      ? "The web UI and the Gateway are reachable from the network over HTTPS"
      : "Only this Host can reach Dalinar";
  });

  async function logOut() {
    try { await api.delete("/api/session"); } catch (e) { console.error(e); }
    location.reload();
  }

  subscribe("host", (data) => { host.textContent = data.hostname; });

  // Self-update notice (23): only the service decides what is on offer.
  const UPDATE_NOTICE = {
    update_available: ["warn", (v) => `Dalinar ${v.available.version} available`],
    downloading: ["busy", (v) => `Downloading Dalinar ${v.available?.version ?? ""}`],
    verifying: ["busy", () => "Verifying the Dalinar update"],
    installing: ["busy", () => "Installing the Dalinar update"],
    installed: ["ready", () => "Dalinar updated, restarting"],
    failed: ["error", () => "Dalinar update failed"],
  };
  subscribe("self_update", (v) => {
    const notice = UPDATE_NOTICE[v.state];
    if (!notice || (v.state === "update_available" && !v.available)) { replace(update); return; }
    const [cls, text] = notice;
    replace(update, h("a", {
      class: `status ${cls}`, href: "#/settings", "data-state": v.state,
      title: v.error?.message ?? "Open Settings \u2192 Dalinar updates",
    }, h("span", { class: "dot" }), text(v)));
  });

  let active = [];
  subscribe("instances", (view) => {
    const list = view.instances ?? [];
    active = list.filter(isActive);
    kill.disabled = active.length === 0;
    kill.title = active.length
      ? `Stop every Instance now (${active.length}) and free all Devices, without waiting for a clean shutdown`
      : "No Instance is running";
    const ended = list.filter((i) => i.state === "crashed" || i.state === "failed");
    if (!ended.length) { replace(crashes); return; }
    const latest = ended[ended.length - 1];
    replace(crashes, h("a", {
      class: "status error", href: `#/instances/${latest.id}`, title: latest.error?.message ?? "",
    }, h("span", { class: "dot" }),
    ended.length === 1 ? `${latest.name} ${latest.state}` : `${ended.length} Instances crashed`));
  });

  async function killAll() {
    if (!active.length) return;
    const names = active.map((i) => i.name).join(", ");
    if (!window.confirm(`Kill All: stop ${names} now? Requests in progress are cut off.`)) return;
    kill.disabled = true;
    try { await api.post("/api/instances/kill-all"); }
    catch (e) { console.error(e); kill.disabled = false; window.alert(`Kill All failed: ${e.message}`); }
  }

  api.get("/api/service").then((info) => {
    const copy = h("button", {
      type: "button",
      "aria-label": "Copy Gateway address",
      title: "Copy",
      onclick: () => navigator.clipboard?.writeText(info.gateway_url),
    }, "\u29C9");
    replace(addr, info.gateway_url, copy);
    const brandVersion = document.getElementById("brand-version");
    if (brandVersion) brandVersion.textContent = `v${info.version}`;
  }).catch((e) => { replace(addr, "unavailable"); console.error(e); });
}
