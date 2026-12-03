// Tiny DOM helpers. No framework: pages build elements with h() and
// replace their own subtree when data changes.

/**
 * h("div", { class: "card", onclick: fn }, child, "text", [more])
 * Attributes starting with "on" become event listeners; null/false
 * attributes and children are skipped.
 */
export function h(tag, attrs = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs ?? {})) {
    if (v == null || v === false) continue;
    if (k.startsWith("on") && typeof v === "function") el.addEventListener(k.slice(2), v);
    else if (k === "style" && typeof v === "object") Object.assign(el.style, v);
    else el.setAttribute(k, v === true ? "" : String(v));
  }
  append(el, children);
  return el;
}

function append(el, children) {
  for (const c of children) {
    if (c == null || c === false) continue;
    if (Array.isArray(c)) append(el, c);
    else el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
}

/** Replace all children of `el`. */
export function replace(el, ...children) {
  el.replaceChildren();
  append(el, children);
}

/** Load a stylesheet once (pages call this for css/pages/<page>.css). */
export function useStyles(href) {
  if (document.querySelector(`link[data-page-css="${href}"]`)) return;
  document.head.append(h("link", { rel: "stylesheet", href, "data-page-css": href }));
}
