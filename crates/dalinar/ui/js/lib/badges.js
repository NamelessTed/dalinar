// Support Level badges, shared by every page that pairs an Engine and a
// Model (STD-11: one builder). The plain gold badge is reserved for "beta"
// (visual-style.md); "supported" is a muted one.

import { h } from "./dom.js";

export function supportBadge(level) {
  if (level === "beta") return h("span", { class: "badge", title: "Support Level: beta. Less tested on AMD." }, "beta");
  if (level === "supported") return h("span", { class: "badge muted", title: "Support Level: supported" }, "supported");
  return null;
}
