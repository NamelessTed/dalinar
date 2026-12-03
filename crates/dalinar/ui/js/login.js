// The login form a browser on another machine sees (19). The Host itself
// never logs in. The password is sent once, over HTTPS; the service answers
// with an HttpOnly session cookie this script can't read.

import { h, replace, useStyles } from "./lib/dom.js";
import { api } from "./lib/api.js";

export function mountLogin(body) {
  useStyles("/css/login.css");
  document.title = "Log in · Dalinar";
  const input = h("input", {
    class: "input", id: "login-password", name: "password", type: "password",
    autocomplete: "current-password", required: true, autofocus: true,
    "aria-label": "Dalinar password",
  });
  const submit = h("button", { class: "btn primary", type: "submit", id: "login-submit" }, "Log in");
  const result = h("div", { id: "login-result", "aria-live": "polite" });
  const form = h("form", { class: "card login-card", onsubmit: (ev) => { ev.preventDefault(); send(); } },
    h("div", { class: "brand" }, "Dalinar"),
    h("p", {}, "This Dalinar is on another machine. Enter the Dalinar password set on its Host."),
    h("label", { class: "field" }, input, submit),
    result);
  replace(body, h("main", { class: "login" }, form));
  input.focus();

  function send() {
    submit.disabled = true;
    replace(result);
    api.post("/api/session", { password: input.value }).then(
      () => { input.value = ""; location.reload(); },
      (err) => {
        input.value = "";
        input.focus();
        replace(result, h("div", { class: "banner", role: "alert" },
          err.code === "wrong_password" ? "That isn't the Dalinar password." : err.message));
      },
    ).finally(() => { submit.disabled = false; });
  }
}
