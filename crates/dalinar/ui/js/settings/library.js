// Settings → Model Library: choose the folder every Model is stored under
// (organized by Model Family). Models under the old folder stay there.

import { h, replace } from "../lib/dom.js";
import { bytes } from "../lib/format.js";

export function mountLibrarySettings(section, ctx) {
  const current = h("p", { class: "settings-note", id: "library-root-current" }, "Loading…");
  const input = h("input", {
    class: "input num", id: "library-root-input", name: "library_root", type: "text",
    placeholder: "/path/to/models", "aria-label": "Model Library folder", spellcheck: "false",
  });
  const save = h("button", { class: "btn primary", type: "submit", id: "library-root-save" }, "Save");
  const result = h("div", { id: "library-root-result", "aria-live": "polite" });
  let edited = false;
  input.addEventListener("input", () => { edited = true; });

  replace(section,
    h("h2", { id: "settings-library-h" }, "Model Library"),
    h("p", {}, "The folder Dalinar stores every Model in, one sub-folder per Model Family. ",
      "Choosing a new folder doesn't move Models already downloaded; they stay in the old one."),
    current,
    h("form", { class: "field", onsubmit: (ev) => { ev.preventDefault(); submit(); } }, input, save),
    result);

  function submit() {
    const path = input.value.trim();
    if (!path) return;
    save.disabled = true;
    replace(result);
    ctx.api.put("/api/library/root", { path }).then(
      (lib) => {
        edited = false;
        replace(result, h("p", { class: "settings-ok" }, `Saved. New Models go to ${lib.root}.`));
      },
      (err) => replace(result, h("div", { class: "banner", role: "alert" }, err.message)),
    ).finally(() => { save.disabled = false; });
  }

  return ctx.subscribe("library", (lib) => {
    replace(current, "Now: ", h("span", { class: "num" }, lib.root), " · ",
      `${lib.model_count} ${lib.model_count === 1 ? "Model" : "Models"}, `,
      h("span", { class: "num" }, bytes(lib.disk_usage_bytes)));
    if (!edited) input.value = lib.root;
  });
}
