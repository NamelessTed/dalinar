// Gateway & Access (19): the Gateway's addresses, the network access switch
// (which needs the Dalinar password first), the certificate network access
// is served with, and the API keys front-ends on the network use.
// Everything live comes from the `access` topic; actions go to /api/access.
// The Host's firewall (39): while network access is on, the `firewall` Host
// Check (GET /api/setup/checks) says whether it may block the port and
// offers to open it (POST /api/setup/fixes, one system prompt on the Host);
// switched off, it offers to remove Dalinar's rule again.

import { h, replace, useStyles } from "../lib/dom.js";

const KEYS = "/api/access/api-keys";

export function mount(root, ctx) {
  useStyles("/css/pages/gateway-access.css");
  const gateway = h("section", { class: "card", id: "access-gateway" });
  const network = h("section", { class: "card", id: "access-network" });
  const firewall = h("section", { class: "card", id: "access-firewall", hidden: true });
  const password = h("section", { class: "card", id: "access-password" });
  const keys = h("section", { class: "card", id: "access-keys" });
  root.append(h("div", { class: "access-page" }, h("h1", {}, "Gateway & Access"), gateway, network, firewall, password, keys));

  // The key just created: shown here once, never again.
  let created = null;
  let latest = null;
  let alive = true;
  // The network switch the firewall card was last read for.
  let firewallFor = null;
  // What the last firewall fix did, shown until the next one.
  let firewallNote = null;

  ctx.api.get("/api/service").then((info) => {
    if (!alive) return;
    replace(gateway,
      h("h2", {}, "Gateway"),
      h("p", {}, "One OpenAI-compatible address for every running Instance. Each Launch Profile's name is a model."),
      h("div", { class: "access-urls" }, addressLine(info.gateway_url, "gateway-url-local")),
      h("p", { class: "access-note" }, ctx.session?.host
        ? "Front-ends on this Host use it without a key."
        : "Front-ends on the network need an API key (below)."));
  }, (err) => replace(gateway, h("div", { class: "banner", role: "alert" }, err.message)));

  const off = ctx.subscribe("access", (a) => { latest = a; render(a); });

  function render(a) {
    renderNetwork(a);
    if (firewallFor !== a.network_access) {
      firewallFor = a.network_access;
      firewallNote = null;
      refreshFirewall();
    }
    renderPassword(a);
    renderKeys(a);
  }

  function renderNetwork(a) {
    const result = h("div", { "aria-live": "polite", id: "access-network-result" });
    const toggle = h("button", {
      class: a.network_access ? "btn danger" : "btn primary",
      type: "button",
      id: "access-network-toggle",
      disabled: !a.password_set && !a.network_access,
      title: a.password_set ? null : "Set the Dalinar password first",
      onclick: () => setNetwork(!a.network_access, toggle, result),
    }, a.network_access ? "Switch network access off" : "Switch network access on");
    const state = a.network_access
      ? h("span", { class: "status warn", id: "access-network-state" }, h("span", { class: "dot" }), "Network access on")
      : h("span", { class: "status off", id: "access-network-state" }, h("span", { class: "dot" }), "This Host only");
    replace(network,
      h("h2", {}, "Network access"),
      h("p", {}, "Off, only this Host can reach Dalinar. On, the web UI and the Gateway are served to the network ",
        "over HTTPS: browsers log in with the Dalinar password, front-ends need an API key. ",
        "This Host never needs either."),
      h("div", { class: "access-switch" }, state, toggle),
      !a.password_set && !a.network_access
        ? h("p", { class: "access-note" }, "Set the Dalinar password below before switching network access on.")
        : null,
      a.network_access && a.network_urls?.length
        ? h("div", { class: "access-urls", id: "access-network-urls" },
          h("p", {}, "On the other device, open this address (Gateway: add ", h("code", {}, "/v1"), "):"),
          a.network_urls.map((u) => addressLine(u)),
          h("p", { class: "access-note" }, "Type it with ", h("code", {}, "https://"), " and the port. ",
            "Plain http:// to the same port is sent on to it."))
        : null,
      a.certificate
        ? h("div", { class: "access-urls", id: "access-certificate" },
          h("p", { class: "access-note" }, "The first time, the browser warns that the connection isn't private ",
            "(\u201cYour connection is not private\u201d, \u201cPotential Security Risk Ahead\u201d). ",
            "That's expected: Dalinar made the certificate itself, so no authority vouches for it. ",
            "Open the certificate details in that warning and check that its SHA-256 fingerprint is exactly ",
            "the one below; only then continue (Advanced \u2192 Proceed / Accept the Risk). ",
            "Front-ends can ", h("a", { href: "/api/access/certificate", download: "dalinar.pem" }, "download the certificate"),
            " and trust it instead."),
          h("div", { class: "access-fingerprint", id: "access-fingerprint" }, "SHA-256 ", a.certificate.sha256_fingerprint))
        : null,
      h("p", { class: "access-note" }, `Listening on ${a.listen}.`),
      result);
  }

  function setNetwork(enabled, button, result) {
    if (!enabled && !ctx.session?.host &&
      !window.confirm("Switch network access off? This browser is on the network and will be disconnected.")) return;
    button.disabled = true;
    ctx.api.put("/api/access/network", { enabled }).then(
      () => replace(result),
      (err) => replace(result, h("div", { class: "banner", role: "alert" }, err.message)),
    ).finally(() => { button.disabled = false; });
  }

  // ---- the Host's firewall (39) --------------------------------------------

  function refreshFirewall() {
    ctx.api.get("/api/setup/checks").then((checks) => {
      if (!alive) return;
      renderFirewall(checks);
    }, (err) => {
      if (!alive) return;
      firewall.hidden = !latest?.network_access;
      replace(firewall, h("h2", {}, "Firewall"), h("div", { class: "banner", role: "alert" }, err.message));
    });
  }

  function renderFirewall(checks) {
    const check = checks.checks.find((c) => c.id === "firewall");
    const on = !!latest?.network_access;
    const offered = (check?.fixes ?? []).map((id) => checks.fixes.find((f) => f.id === id)).filter(Boolean);
    // Off, the card only appears to offer removing Dalinar's rule.
    firewall.hidden = !check || (!on && !offered.length && !firewallNote);
    if (firewall.hidden) return;
    const status = check.status === "pass"
      ? h("span", { class: "status ready", id: "access-firewall-state" }, h("span", { class: "dot" }), on ? "Port open" : "No rule left")
      : h("span", { class: "status warn", id: "access-firewall-state" }, h("span", { class: "dot" }), "Check the firewall");
    const result = h("div", { "aria-live": "polite", id: "access-firewall-result" }, firewallNote);
    replace(firewall,
      h("h2", {}, "Firewall"),
      h("div", { class: "access-switch" }, status),
      h("p", { id: "access-firewall-message", "data-code": check.code ?? "" }, check.message),
      offered.map((f) => fixBlock(f, result)),
      result);
  }

  function fixBlock(fix, result) {
    const host = !!ctx.session?.host;
    const button = h("button", {
      class: fix.id === "close_firewall_port" ? "btn" : "btn primary", type: "button",
      id: `access-firewall-${fix.id.replaceAll("_", "-")}`, "data-fix": fix.id, disabled: !host,
      title: host ? null : "Only from the Host: the system asks for authentication on its screen",
      onclick: () => applyFix(fix, button, result),
    }, fix.label);
    return h("div", { class: "access-urls", "data-fix-block": fix.id },
      h("div", {}, button),
      h("p", { class: "access-note" }, host
        ? "Your system asks for an administrator password once (polkit); Dalinar never sees it. Or run this yourself in a terminal on the Host:"
        : "Fixes ask for authentication on the Host's own screen. Apply it there, or run this in a terminal on the Host:"),
      h("pre", { class: "access-command", id: `access-firewall-command-${fix.id.replaceAll("_", "-")}` }, fix.command));
  }

  function applyFix(fix, button, result) {
    button.disabled = true;
    replace(result, h("p", { class: "access-note" }, "Waiting for the system authentication prompt on this Host\u2026"));
    ctx.api.post("/api/setup/fixes", { fixes: [fix.id] }).then((r) => {
      firewallNote = h("p", { class: "access-ok", id: "access-firewall-done" },
        fix.id === "close_firewall_port" ? "Dalinar's firewall rule was removed." : "The firewall now lets the port in from the local network.");
      if (alive) renderFirewall(r.checks);
    }, (err) => {
      button.disabled = false;
      replace(result, h("div", { class: "banner", role: "alert" }, err.message));
    });
  }

  function renderPassword(a) {
    const fields = [];
    const current = !ctx.session?.host && a.password_set
      ? h("input", { class: "input", type: "password", id: "access-current-password", autocomplete: "current-password",
        placeholder: "Current password", "aria-label": "Current Dalinar password", required: true })
      : null;
    const next = h("input", { class: "input", type: "password", id: "access-new-password", autocomplete: "new-password",
      placeholder: "New password (at least 8 characters)", "aria-label": "New Dalinar password", minlength: 8, required: true });
    const again = h("input", { class: "input", type: "password", id: "access-new-password-again", autocomplete: "new-password",
      placeholder: "New password again", "aria-label": "New Dalinar password again", required: true });
    if (current) fields.push(current);
    fields.push(next, again);
    const save = h("button", { class: "btn primary", type: "submit", id: "access-password-save" },
      a.password_set ? "Change password" : "Set password");
    const result = h("div", { "aria-live": "polite", id: "access-password-result" });
    replace(password,
      h("h2", {}, "Dalinar password"),
      h("p", {}, a.password_set
        ? "Browsers on the network log in with this password. Changing it logs every one of them out."
        : "Browsers on the network will log in with this password. Network access can't be switched on without it."),
      h("form", { class: "access-urls", onsubmit: (ev) => { ev.preventDefault(); submit(); } },
        fields.map((f) => h("div", { class: "field" }, f)), h("div", {}, save)),
      result);

    function submit() {
      if (next.value !== again.value) {
        replace(result, h("div", { class: "banner", role: "alert" }, "The two new passwords differ."));
        return;
      }
      save.disabled = true;
      ctx.api.put("/api/access/password", { password: next.value, current_password: current?.value }).then(
        () => {
          for (const f of fields) f.value = "";
          replace(result, h("p", { class: "access-ok" }, "Password saved."));
          // A browser on the network was logged out with everyone else.
          if (!ctx.session?.host) location.reload();
        },
        (err) => replace(result, h("div", { class: "banner", role: "alert" }, err.message)),
      ).finally(() => { save.disabled = false; });
    }
  }

  function renderKeys(a) {
    const name = h("input", { class: "input", id: "api-key-name", placeholder: "Front-end name, e.g. Open WebUI on the laptop",
      "aria-label": "API key name", maxlength: 64, required: true });
    const add = h("button", { class: "btn primary", type: "submit", id: "api-key-create" }, "Create key");
    const result = h("div", { "aria-live": "polite", id: "api-key-result" });
    const list = a.api_keys ?? [];
    replace(keys,
      h("h2", {}, "API keys"),
      h("p", {}, "One key per front-end on the network. Each opens every running model on the Gateway; ",
        "revoke one to cut that front-end off at once. Front-ends send it as ", h("code", {}, "Authorization: Bearer <key>"), "."),
      created ? newKey(created) : null,
      h("form", { class: "field", onsubmit: (ev) => { ev.preventDefault(); create(); } }, name, add),
      result,
      list.length
        ? h("table", { class: "table", id: "api-key-list" },
          h("thead", {}, h("tr", {}, h("th", {}, "Name"), h("th", {}, "Key"), h("th", {}, "Created"), h("th", {}))),
          h("tbody", {}, list.map((k) => h("tr", { "data-api-key-id": k.id },
            h("td", {}, k.name),
            h("td", { class: "num" }, k.prefix),
            h("td", { class: "num" }, new Date(k.created_at * 1000).toLocaleString()),
            h("td", { class: "right" }, h("button", {
              class: "btn danger", type: "button", onclick: (ev) => revoke(k, ev.currentTarget, result),
            }, "Revoke"))))))
        : h("p", { class: "access-note", id: "api-key-none" }, "No API keys yet."));

    function create() {
      const n = name.value.trim();
      if (!n) return;
      add.disabled = true;
      ctx.api.post(KEYS, { name: n }).then(
        (k) => { created = k; name.value = ""; if (latest) render(latest); },
        (err) => replace(result, h("div", { class: "banner", role: "alert" }, err.message)),
      ).finally(() => { add.disabled = false; });
    }
  }

  function newKey(k) {
    return h("div", { class: "new-key", id: "api-key-new", role: "status" },
      h("strong", {}, `Key for ${k.name}: copy it now. It won't be shown again.`),
      h("code", { id: "api-key-new-value" }, k.key),
      h("div", { class: "access-switch" },
        h("button", { class: "btn", type: "button", onclick: () => navigator.clipboard?.writeText(k.key) }, "Copy"),
        h("button", { class: "btn", type: "button", onclick: () => { created = null; if (latest) render(latest); } }, "Done")));
  }

  function revoke(k, button, result) {
    if (!window.confirm(`Revoke the API key "${k.name}"? That front-end loses access immediately.`)) return;
    button.disabled = true;
    ctx.api.delete(`${KEYS}/${encodeURIComponent(k.id)}`).then(
      () => { if (created?.id === k.id) created = null; },
      (err) => { button.disabled = false; replace(result, h("div", { class: "banner", role: "alert" }, err.message)); },
    );
  }

  return () => { alive = false; created = null; off(); };
}

function addressLine(url, id) {
  return h("span", { class: "addr", id: id ?? null }, url,
    h("button", { type: "button", "aria-label": `Copy ${url}`, title: "Copy",
      onclick: () => navigator.clipboard?.writeText(url) }, "\u29C9"));
}
