// First-run wizard (22): #/setup. Runs on first launch (app.js sends every
// page here until it's finished) and again from Settings.
//
// Steps: Model Library folder (required) → Host Checks and their fixes (one
// system authentication prompt, polkit's own; Dalinar never asks for or sees
// a system password) → Devices → network access (optional) → Hugging Face
// token (optional) → finish. Optional steps can be skipped and done later in
// Settings / Gateway & Access. Only the network step asks for a password,
// and only the Dalinar password that network access needs.

import { h, replace, useStyles } from "../lib/dom.js";
import { bytes } from "../lib/format.js";

const STEPS = [
  { id: "library", title: "Model Library" },
  { id: "checks", title: "Host checks" },
  { id: "devices", title: "Devices" },
  { id: "network", title: "Network access", optional: true },
  { id: "huggingface", title: "Hugging Face token", optional: true },
  { id: "finish", title: "Finish" },
];

const STATUS = {
  pass: { cls: "ready", text: "Pass" },
  warn: { cls: "warn", text: "Warning" },
  fail: { cls: "error", text: "Fail" },
};

export function mount(root, ctx) {
  useStyles("/css/pages/setup.css");
  let step = 0;
  let setup = null;   // GET /api/setup
  let checks = null;  // GET /api/setup/checks
  let alive = true;

  const stepper = h("ol", { class: "setup-steps", id: "setup-steps" });
  const body = h("section", { class: "card setup-body", id: "setup-body" });
  root.append(h("div", { class: "setup-page" },
    h("h1", {}, "Set up Dalinar"),
    h("p", { class: "setup-note" }, "A few steps to prepare this Host. Only the Model Library folder is required; ",
      "everything else can be skipped and done later in Settings."),
    stepper, body));

  function reloadSetup() {
    return ctx.api.get("/api/setup").then((s) => { setup = s; return s; });
  }

  function go(i) {
    step = Math.max(0, Math.min(STEPS.length - 1, i));
    render();
  }

  function render() {
    if (!alive) return;
    replace(stepper, STEPS.map((s, i) => h("li", {
      class: i === step ? "current" : i < step ? "done" : null,
      "data-step": s.id,
      "aria-current": i === step ? "step" : null,
    }, h("span", { class: "num" }, String(i + 1)), " ", s.title, s.optional ? h("span", { class: "setup-optional" }, " (optional)") : null)));
    const s = STEPS[step];
    body.dataset.step = s.id;
    ({ library, checks: hostChecks, devices, network, huggingface, finish })[s.id]();
  }

  function nav({ back = true, next = null, skip = false, nextLabel = "Next", nextDisabled = false } = {}) {
    return h("div", { class: "setup-nav" },
      back && step > 0 ? h("button", { class: "btn", type: "button", id: "setup-back", onclick: () => go(step - 1) }, "Back") : null,
      h("span", { class: "setup-spacer" }),
      skip ? h("button", { class: "btn", type: "button", id: "setup-skip", onclick: () => go(step + 1) }, "Skip for now") : null,
      next ? h("button", { class: "btn primary", type: "button", id: "setup-next", disabled: nextDisabled, onclick: next }, nextLabel) : null);
  }

  function errorBanner(err) {
    return h("div", { class: "banner", role: "alert" }, err.message);
  }

  // ---- 1. Model Library (required) ----------------------------------------
  function library() {
    const input = h("input", {
      class: "input num", id: "setup-library-input", type: "text", spellcheck: "false",
      "aria-label": "Model Library folder", value: setup?.library.root ?? "",
    });
    const result = h("div", { "aria-live": "polite", id: "setup-library-result" });
    const chosen = setup?.library.chosen;
    replace(body,
      h("h2", {}, "Where should Models go?"),
      h("p", {}, "Every Model Dalinar downloads or imports is stored in this folder, one sub-folder per Model Family. ",
        "Pick a drive with room: Models are often tens of gigabytes. You can change it later in Settings."),
      h("form", { class: "field", onsubmit: (ev) => { ev.preventDefault(); save(); } },
        input, h("button", { class: "btn primary", type: "submit", id: "setup-library-save" }, chosen ? "Save and continue" : "Use this folder")),
      chosen ? h("p", { class: "setup-ok" }, "Chosen: ", h("span", { class: "num" }, setup.library.root)) : null,
      result,
      nav({ next: () => go(step + 1), nextDisabled: !chosen, nextLabel: "Next" }));

    function save() {
      const path = input.value.trim();
      if (!path) return;
      replace(result);
      ctx.api.put("/api/library/root", { path })
        .then(() => reloadSetup())
        .then(() => go(step + 1), (err) => replace(result, errorBanner(err)));
    }
  }

  // ---- 2. Host Checks and fixes -------------------------------------------
  function hostChecks() {
    replace(body, h("h2", {}, "Checking this Host…"), h("p", { class: "setup-note" }, "Podman, the GPU driver and your groups."));
    ctx.api.get("/api/setup/checks").then((c) => { checks = c; if (STEPS[step].id === "checks") renderChecks(); },
      (err) => replace(body, h("h2", {}, "Host checks"), errorBanner(err), nav({ next: () => go(step + 1) })));
  }

  function renderChecks(note = null) {
    const c = checks;
    const fixes = c.fixes;
    const result = h("div", { "aria-live": "polite", id: "setup-fix-result" }, note);
    const privileged = fixes.filter((f) => f.privileged);
    const fixBtn = fixes.length
      ? h("button", { class: "btn primary", type: "button", id: "setup-fix", disabled: !ctx.session?.host,
        onclick: () => applyFixes(fixBtn, result) },
        privileged.length ? "Fix these (one system password prompt)" : "Fix these")
      : null;
    replace(body,
      h("h2", {}, "Host checks"),
      h("p", { class: "setup-rocm", id: "setup-rocm-note" }, c.rocm_note),
      h("ul", { class: "setup-checks", id: "setup-checks" }, c.checks.map((k) => {
        const st = STATUS[k.status];
        return h("li", { "data-check": k.id, "data-status": k.status },
          h("span", { class: `status ${st.cls}` }, h("span", { class: "dot" }), st.text),
          h("div", {}, h("strong", {}, k.label), h("p", { class: "setup-check-msg" }, k.message)));
      })),
      fixes.length
        ? h("div", { class: "setup-fixes", id: "setup-fixes" },
          h("h3", {}, "Fixes"),
          h("ul", {}, fixes.map((f) => h("li", { "data-fix": f.id },
            f.label, f.privileged ? h("span", { class: "badge muted" }, "needs system password") : null,
            h("div", { class: "setup-command" }, h("code", {}, f.command))))),
          privileged.length
            ? h("p", { class: "setup-note" }, "Your system will ask for an administrator password once, in its own window ",
              "(polkit). Dalinar never sees it. Or run the commands above in a terminal yourself.")
            : null,
          !ctx.session?.host
            ? h("p", { class: "setup-note warn-text" }, "Fixes can only be applied from the Host itself; run the commands there.")
            : null,
          fixBtn)
        : h("p", { class: "setup-ok" }, "Nothing to fix."),
      result,
      nav({ next: () => go(step + 1), nextLabel: "Next" }));
  }

  function applyFixes(btn, result) {
    btn.disabled = true;
    replace(result, h("p", { class: "setup-note" }, "Waiting for the system authentication prompt…"));
    const labels = Object.fromEntries(checks.fixes.map((f) => [f.id, f.label]));
    ctx.api.post("/api/setup/fixes", {}).then((r) => {
      checks = r.checks;
      renderChecks(h("p", { class: "setup-ok", id: "setup-fix-done" },
        `Done: ${r.applied.map((id) => labels[id] ?? id).join("; ")}.`,
        r.restart_needed ? " Restart the computer so Dalinar's containers get the new groups." : ""));
    }, (err) => {
      btn.disabled = false;
      replace(result, errorBanner(err));
    });
  }

  // ---- 3. Devices ------------------------------------------------------------
  function devices() {
    const show = (c) => {
      const d = c.checks.find((k) => k.id === "devices");
      const list = d?.devices ?? [];
      replace(body,
        h("h2", {}, "Devices"),
        h("p", {}, d?.message ?? ""),
        list.length
          ? h("table", { class: "table", id: "setup-devices" },
            h("thead", {}, h("tr", {}, h("th", {}, "Device"), h("th", {}, "Kind"), h("th", {}, "Architecture"), h("th", { class: "right" }, "VRAM"))),
            h("tbody", {}, list.map((x) => h("tr", { "data-device-id": x.id },
              h("td", {}, x.name), h("td", {}, x.kind), h("td", { class: "num" }, x.architecture ?? "unknown"),
              h("td", { class: "right num" }, bytes(x.vram_total_bytes))))))
          : h("p", { class: "warn-text" }, "Dalinar sees no GPU. Check the amdgpu driver (Host checks)."),
        nav({ next: () => go(step + 1) }));
    };
    if (checks) show(checks);
    else ctx.api.get("/api/setup/checks").then((c) => { checks = c; show(c); }, (err) => replace(body, errorBanner(err), nav({ next: () => go(step + 1) })));
  }

  // ---- 4. Network access (optional) ---------------------------------------
  function network() {
    const result = h("div", { "aria-live": "polite", id: "setup-network-result" });
    if (setup?.network_access) {
      replace(body, h("h2", {}, "Network access"),
        h("p", { class: "setup-ok" }, "Network access is on. Manage it, and API keys, in Gateway & Access."),
        nav({ next: () => go(step + 1) }));
      return;
    }
    const form = h("form", { class: "setup-network-form", id: "setup-network-form", hidden: true,
      onsubmit: (ev) => { ev.preventDefault(); enable(); } });
    const pw = h("input", { class: "input", type: "password", id: "setup-password", autocomplete: "new-password", placeholder: "Dalinar password", "aria-label": "Dalinar password" });
    const pw2 = h("input", { class: "input", type: "password", id: "setup-password-repeat", autocomplete: "new-password", placeholder: "Repeat it", "aria-label": "Repeat the Dalinar password" });
    if (setup?.password_set) {
      form.append(h("p", { class: "setup-note" }, "A Dalinar password is already set."));
    } else {
      form.append(h("p", {}, "Browsers on the network log in with a Dalinar password. Choose one:"), pw, pw2);
    }
    form.append(h("button", { class: "btn primary", type: "submit", id: "setup-network-enable" }, "Switch network access on"));
    replace(body,
      h("h2", {}, "Use Dalinar from other machines?"),
      h("p", {}, "Off, only this Host can reach Dalinar, and nothing ever asks for a password. ",
        "On, the web UI and the Gateway are served to your network over HTTPS: browsers log in with a Dalinar password, ",
        "front-ends need an API key. Useful for a headless AI PC."),
      h("button", { class: "btn", type: "button", id: "setup-network-show", onclick: (ev) => { form.hidden = false; ev.target.hidden = true; } }, "Enable network access…"),
      form, result,
      nav({ next: null, skip: true }));

    function enable() {
      replace(result);
      const first = setup?.password_set ? Promise.resolve() : (() => {
        if (pw.value.length === 0) return Promise.reject(new Error("Choose a password."));
        if (pw.value !== pw2.value) return Promise.reject(new Error("The two passwords differ."));
        return ctx.api.put("/api/access/password", { password: pw.value });
      })();
      first.then(() => ctx.api.put("/api/access/network", { enabled: true }))
        .then(() => reloadSetup())
        .then(() => go(step + 1), (err) => replace(result, errorBanner(err)));
    }
  }

  // ---- 5. Hugging Face token (optional) ------------------------------------
  function huggingface() {
    const result = h("div", { "aria-live": "polite", id: "setup-hf-result" });
    const input = h("input", { class: "input num", type: "password", id: "setup-hf-input", autocomplete: "off",
      spellcheck: "false", placeholder: "hf_…", "aria-label": "Hugging Face token" });
    replace(body,
      h("h2", {}, "Hugging Face token"),
      h("p", {}, "Only gated Models (whose licence you accept on Hugging Face) need one. Create a read token at ",
        h("a", { href: "https://huggingface.co/settings/tokens", target: "_blank", rel: "noopener noreferrer" }, "huggingface.co/settings/tokens"),
        ". It stays on this Host and is sent only to Hugging Face."),
      setup?.huggingface_token_set ? h("p", { class: "setup-ok" }, "A token is saved. Enter a new one to replace it.") : null,
      h("form", { class: "field", onsubmit: (ev) => { ev.preventDefault(); save(); } },
        input, h("button", { class: "btn primary", type: "submit", id: "setup-hf-save" }, "Save")),
      result,
      nav({ next: null, skip: true }));

    function save() {
      const token = input.value.trim();
      if (!token) return;
      replace(result);
      ctx.api.put("/api/settings/huggingface-token", { token })
        .then(() => reloadSetup())
        .then(() => go(step + 1), (err) => replace(result, errorBanner(err)));
    }
  }

  // ---- 6. Finish -------------------------------------------------------------
  function finish() {
    const result = h("div", { "aria-live": "polite", id: "setup-finish-result" });
    const notOk = (checks?.checks ?? []).filter((c) => c.status !== "pass");
    replace(body,
      h("h2", {}, "Ready"),
      h("ul", { class: "setup-summary", id: "setup-summary" },
        h("li", {}, "Model Library: ", h("span", { class: "num" }, setup?.library.root ?? "")),
        h("li", {}, notOk.length ? `${notOk.length} Host check${notOk.length === 1 ? "" : "s"} not passing (see Host checks).` : "Every Host check passes."),
        h("li", {}, setup?.network_access ? "Network access on." : "This Host only (no password needed)."),
        h("li", {}, setup?.huggingface_token_set ? "Hugging Face token saved." : "No Hugging Face token (add one in Settings when a gated Model needs it).")),
      result,
      nav({ next: done, nextLabel: "Finish" }));

    function done() {
      ctx.api.post("/api/setup/complete", {}).then(() => { location.hash = "#/dashboard"; },
        (err) => {
          replace(result, errorBanner(err));
          if (err.code === "library_not_chosen") go(0);
        });
    }
  }

  reloadSetup().then(() => render(), (err) => replace(body, errorBanner(err)));
  return () => { alive = false; };
}
