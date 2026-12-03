// Settings → Hugging Face: the token gated Models need. It is stored on the
// Host (readable only by the Dalinar service's user) and sent only to Hugging
// Face with downloads. The service never shows it again; this card only
// knows whether one is saved.

import { h, replace } from "../lib/dom.js";

const PATH = "/api/settings/huggingface-token";

export function mountHuggingFaceSettings(section, ctx) {
  const current = h("p", { class: "settings-note", id: "hf-token-current" }, "Loading…");
  const input = h("input", {
    class: "input num", id: "hf-token-input", name: "hf_token", type: "password",
    autocomplete: "off", spellcheck: "false", placeholder: "hf_…", "aria-label": "Hugging Face token",
  });
  const save = h("button", { class: "btn primary", type: "submit", id: "hf-token-save" }, "Save");
  const remove = h("button", { class: "btn", type: "button", id: "hf-token-remove", hidden: true, onclick: () => clear() }, "Remove");
  const result = h("div", { id: "hf-token-result", "aria-live": "polite" });
  let alive = true;

  replace(section,
    h("h2", { id: "settings-hf-h" }, "Hugging Face token"),
    h("p", {}, "Gated Models (those whose licence you must accept on Hugging Face) can only be downloaded ",
      "with a token from an account that accepted the licence. Create a read token at ",
      h("a", { href: "https://huggingface.co/settings/tokens", target: "_blank", rel: "noopener noreferrer" },
        "huggingface.co/settings/tokens"), "."),
    h("p", { class: "settings-note" }, "The token stays on this Host, readable only by the Dalinar service, and is ",
      "sent only to Hugging Face when downloading. It is never shown again after you save it."),
    current,
    h("form", { class: "field", onsubmit: (ev) => { ev.preventDefault(); submit(); } }, input, save, remove),
    result);

  function show(set) {
    replace(current, set ? "A token is saved. Enter a new one to replace it." : "No token saved.");
    remove.hidden = !set;
  }

  function submit() {
    const token = input.value.trim();
    if (!token) return;
    save.disabled = true;
    replace(result);
    ctx.api.put(PATH, { token }).then(
      (s) => {
        input.value = "";
        show(s.set);
        replace(result, h("p", { class: "settings-ok" }, "Saved. Resume any gated download that failed."));
      },
      (err) => replace(result, h("div", { class: "banner", role: "alert" }, err.message)),
    ).finally(() => { save.disabled = false; });
  }

  function clear() {
    remove.disabled = true;
    replace(result);
    ctx.api.delete(PATH).then(
      (s) => { show(s.set); replace(result, h("p", { class: "settings-ok" }, "Token removed.")); },
      (err) => replace(result, h("div", { class: "banner", role: "alert" }, err.message)),
    ).finally(() => { remove.disabled = false; });
  }

  ctx.api.get(PATH).then((s) => { if (alive) show(s.set); },
    (err) => { if (alive) replace(current, `Couldn't read the token setting: ${err.message}`); });
  return () => { alive = false; };
}
