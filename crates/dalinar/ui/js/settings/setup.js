// Settings → First-run wizard (22): run it again (Host Checks, fixes,
// optional steps). The wizard itself is js/pages/setup.js.

import { h, replace } from "../lib/dom.js";

export function mountSetupSettings(section, ctx) {
  const state = h("p", { class: "settings-note", id: "setup-settings-state" }, "Loading…");
  let alive = true;
  replace(section,
    h("h2", { id: "settings-setup-h" }, "First-run wizard"),
    h("p", {}, "Check this Host again (Podman, GPU driver, video/render groups, Devices, start at boot) ",
      "and fix what's missing, or revisit network access and the Hugging Face token."),
    state,
    h("div", {}, h("a", { class: "btn", href: "#/setup", id: "setup-settings-run" }, "Run the wizard again")));
  ctx.api.get("/api/setup").then((s) => {
    if (alive) replace(state, s.completed ? "Finished." : "Not finished yet.");
  }, (err) => { if (alive) replace(state, err.message); });
  return () => { alive = false; };
}
