// Settings → Dalinar updates (23): the running version, the private release
// location, a newer signed release when there is one, and — when a
// generation is cached — a way to roll back to it. Nothing is downloaded
// or installed until the user presses a button; the system then asks for
// the administrator password (polkit).

import { h, replace } from "../lib/dom.js";
import { bytes, percent } from "../lib/format.js";

const LABELS = {
  not_configured: ["off", "Not set up"],
  misconfigured: ["error", "Configuration problem"],
  idle: ["off", "Not checked yet"],
  checking: ["busy", "Checking…"],
  up_to_date: ["ready", "Up to date"],
  check_failed: ["warn", "Check failed"],
  update_available: ["warn", "Update available"],
  downloading: ["busy", "Downloading…"],
  verifying: ["busy", "Verifying signature…"],
  installing: ["busy", "Installing…"],
  installed: ["ready", "Installed, restarting"],
  failed: ["error", "Update failed"],
};

export function mountSelfUpdateSettings(section, ctx) {
  const body = h("div", { id: "self-update" });
  replace(section,
    h("h2", { id: "settings-self-update-h" }, "Dalinar updates"),
    h("p", {}, "Dalinar looks for newer releases at your private release location and installs them ",
      "with pacman only after you approve. Only packages signed with your release key are offered."),
    body);
  let busy = false;
  const off = ctx.subscribe("self_update", (v) => render(v));
  return () => off();

  function render(v) {
    const [cls, label] = LABELS[v.state] ?? ["off", v.state];
    const rows = [
      h("p", {},
        h("span", { class: `status ${cls}`, id: "self-update-state", "data-state": v.state },
          h("span", { class: "dot" }), label),
        " ", h("span", { class: "settings-note" }, "This is Dalinar ",
          h("span", { class: "num", id: "self-update-current" }, v.current_version), ".")),
    ];
    if (v.updated_from) {
      rows.push(h("p", { class: "settings-ok" }, `Updated from ${v.updated_from}.`));
    }
    if (v.location) {
      rows.push(h("p", { class: "settings-note" }, "Release location: ", h("span", { class: "addr" }, v.location)));
    } else if (v.state === "not_configured") {
      rows.push(h("p", { class: "settings-note" }, "Set the location and the release key in ",
        h("span", { class: "addr" }, "/etc/dalinar/self-update.toml"),
        " (see /usr/share/doc/dalinar/self-update.toml.example), then restart Dalinar."));
    }
    if (v.available) {
      const update = h("button", {
        class: "btn primary", type: "button", id: "self-update-install",
        disabled: busy || ["downloading", "verifying", "installing", "installed"].includes(v.state),
        onclick: () => act(() => ctx.api.post("/api/self-update/install", { version: v.available.version })),
      }, `Update to ${v.available.version}`);
      rows.push(h("div", { class: "field" },
        h("span", {}, "Dalinar ", h("span", { class: "num" }, v.available.version), " is available."), update));
    }
    if (v.rollback_version) {
      const rollback = h("button", {
        class: "btn", type: "button", id: "self-update-rollback",
        disabled: busy || ["downloading", "verifying", "installing", "installed"].includes(v.state),
        title: `Revert to ${v.rollback_version}`,
        onclick: () => act(() => ctx.api.post("/api/self-update/rollback", {})),
      }, `Roll back to ${v.rollback_version}`);
      rows.push(h("div", { class: "field" },
        h("span", {}, "Previous version ", h("span", { class: "num" }, v.rollback_version), " is cached."), rollback));
    }
    if (v.progress) {
      const total = v.progress.total_bytes;
      const got = v.progress.received_bytes;
      rows.push(h("div", { class: "bar", title: total ? `${Math.round(percent(got, total))}%` : "" },
        h("i", { style: `width:${percent(got, total ?? 0)}%` })));
      rows.push(h("p", { class: "settings-note num" }, total ? `${bytes(got)} of ${bytes(total)}` : bytes(got)));
    }
    if (v.output?.length) {
      rows.push(h("pre", { class: "settings-note num", id: "self-update-output" }, v.output.slice(-12).join("\n")));
    }
    if (v.error) {
      rows.push(h("div", { class: "banner", role: "alert", "data-code": v.error.code }, v.error.message));
    }
    if (v.location) {
      rows.push(h("div", { class: "field" }, h("button", {
        class: "btn", type: "button", id: "self-update-check",
        disabled: busy || ["checking", "downloading", "verifying", "installing", "installed"].includes(v.state),
        onclick: () => act(() => ctx.api.post("/api/self-update/check")),
      }, "Check now"),
      v.checked_at ? h("span", { class: "settings-note" },
        `Last checked ${new Date(v.checked_at * 1000).toLocaleString()}`) : null));
    }
    replace(body, ...rows);
  }

  function act(call) {
    busy = true;
    call().catch((e) => window.alert(e.message)).finally(() => { busy = false; });
  }
}
