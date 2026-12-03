// Boot: sidebar, top bar, router. Shared shell only; pages live in js/pages/.
// A browser on another machine logs in first (19); the Host never does.

import { h, replace } from "./lib/dom.js";
import { api, setCsrfToken } from "./lib/api.js";
import { subscribe, onConnection } from "./lib/events.js";
import { NAV } from "./nav.js";
import { currentPage, render } from "./router.js";
import { mountTopbar } from "./topbar.js";
import { mountLogin } from "./login.js";

/** Passed to every page's mount(root, ctx). */
const ctx = { api, subscribe, onConnection, session: null };

function mountNav(el) {
  replace(el, NAV.map((n) =>
    h("a", { href: `#/${n.id}`, "data-page": n.id, class: n.sub ? "sub" : null }, n.title)));
}

function startApp(session) {
  // `session.host`: this browser runs on the Host itself.
  ctx.session = session;
  setCsrfToken(session.csrf_token);
  mountNav(document.getElementById("nav"));
  mountTopbar(document.getElementById("topbar"), ctx);
  const page = document.getElementById("page");
  window.addEventListener("hashchange", () => render(page, ctx));
  // First launch: the first-run wizard (22) until it's finished.
  // Changing the hash renders through the hashchange listener.
  api.get("/api/setup").then((s) => !s.completed && currentPage() !== "setup", () => false)
    .then((wizard) => { if (wizard) location.hash = "#/setup"; else render(page, ctx); });
  // A browser on the network whose stream dropped may have lost its session
  // (service restarted, password changed): if so, show the login form.
  if (!session.host) {
    onConnection((up) => {
      if (up) return;
      api.get("/api/session").then((s) => { if (!s.logged_in) location.reload(); }, () => {});
    });
  }
}

// Any request answered `login_required` means the session is gone.
window.addEventListener("dalinar:login-required", () => location.reload());

api.get("/api/session").then(
  (session) => (session.logged_in ? startApp(session) : mountLogin(document.body)),
  (err) => {
    replace(document.getElementById("page"),
      h("div", { class: "banner", role: "alert" }, `Can't reach the Dalinar service: ${err.message}`));
  },
);
