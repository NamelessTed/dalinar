// Settings → Downloads (34): how many downloads run at once, and an
// optional limit on their combined speed. The CLI flag / DALINAR_MAX_DOWNLOADS
// environment variable win over "Downloads at once" when set; the card
// then shows that value and disables its own control.

import { h, replace } from "../lib/dom.js";

const OVERRIDE_LABEL = {
  cli: "the --max-downloads flag",
  env: "the DALINAR_MAX_DOWNLOADS environment variable",
};

export function mountDownloadsSettings(section, ctx) {
  const countInput = h("input", {
    class: "input num", id: "downloads-max-concurrent", name: "max_concurrent",
    type: "number", min: "1", max: "8", step: "1", "aria-label": "Downloads at once",
  });
  const overrideNote = h("p", { class: "settings-note", id: "downloads-max-concurrent-override" });
  const bandwidthInput = h("input", {
    class: "input num", id: "downloads-bandwidth-limit", name: "bandwidth_limit_mbps",
    type: "number", min: "0", step: "any", placeholder: "unlimited",
    "aria-label": "Bandwidth limit in MB/s, empty for unlimited",
  });
  const save = h("button", { class: "btn primary", type: "submit", id: "downloads-settings-save" }, "Save");
  const result = h("div", { id: "downloads-settings-result", "aria-live": "polite" });
  let edited = false;
  countInput.addEventListener("input", () => { edited = true; });
  bandwidthInput.addEventListener("input", () => { edited = true; });

  replace(section,
    h("h2", { id: "settings-downloads-h" }, "Downloads"),
    h("p", {}, "How many Model downloads run at once, and an optional limit on their combined speed. ",
      "Lowering \"Downloads at once\" lets running downloads finish; raising it starts queued ones at once."),
    h("form", { class: "field", onsubmit: (ev) => { ev.preventDefault(); submit(); } },
      h("label", { for: "downloads-max-concurrent" }, "Downloads at once"),
      countInput,
      overrideNote,
      h("label", { for: "downloads-bandwidth-limit" }, "Bandwidth limit (MB/s, empty = unlimited)"),
      bandwidthInput,
      save),
    result);

  function submit() {
    const body = { max_concurrent: Number.parseInt(countInput.value, 10) };
    const raw = bandwidthInput.value.trim();
    body.bandwidth_limit_mbps = raw === "" ? null : Number.parseFloat(raw);
    save.disabled = true;
    replace(result);
    ctx.api.put("/api/downloads/settings", body).then(
      (settings) => {
        edited = false;
        apply(settings);
        replace(result, h("p", { class: "settings-ok" }, "Saved."));
      },
      (err) => replace(result, h("div", { class: "banner", role: "alert" }, err.message)),
    ).finally(() => { save.disabled = false; });
  }

  function apply(settings) {
    if (!edited) {
      countInput.value = settings.max_concurrent;
      bandwidthInput.value = settings.bandwidth_limit_mbps ?? "";
    }
    const overridden = Boolean(settings.max_concurrent_override);
    countInput.disabled = overridden;
    countInput.title = overridden
      ? `Set by ${OVERRIDE_LABEL[settings.max_concurrent_override] ?? settings.max_concurrent_override}`
      : "";
    replace(overrideNote, overridden
      ? `Set by ${OVERRIDE_LABEL[settings.max_concurrent_override] ?? settings.max_concurrent_override}; \
         change it there to change "Downloads at once" here.`
      : null);
  }

  ctx.api.get("/api/downloads/settings").then(apply);
  return ctx.subscribe("download_settings", apply);
}
