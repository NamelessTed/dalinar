// Hash router: #/<page-id>. Pages are ES modules in js/pages/<page-id>.js
// exporting mount(root, ctx) which may return a cleanup function.

import { h, replace } from "./lib/dom.js";
import { NAV, DEFAULT_PAGE } from "./nav.js";

let cleanup = null;
let generation = 0;

export function currentPage() {
  const id = location.hash.replace(/^#\/?/, "").split("/")[0];
  return id || DEFAULT_PAGE;
}

export async function render(root, ctx) {
  const id = currentPage();
  const gen = ++generation;
  if (cleanup) {
    try { cleanup(); } catch (e) { console.error(e); }
    cleanup = null;
  }
  for (const a of document.querySelectorAll("#nav a")) {
    if (a.dataset.page === id) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  }
  const entry = NAV.find((n) => n.id === id);
  document.title = entry ? `${entry.title} · Dalinar` : "Dalinar";

  let mod;
  try {
    mod = await import(`./pages/${id}.js`);
  } catch {
    mod = null;
  }
  if (gen !== generation) return; // navigated again meanwhile
  replace(root);
  if (mod?.mount) {
    cleanup = mod.mount(root, ctx) ?? null;
  } else {
    replace(root, placeholder(entry?.title ?? id));
  }
}

function placeholder(title) {
  return h("section", { class: "empty" },
    h("h2", {}, title),
    h("p", {}, "This page is not built yet."));
}
