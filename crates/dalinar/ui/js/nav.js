// Sidebar navigation (docs/design/visual-style.md, Layout). Fixed by the
// design; each entry's page lives in js/pages/<id>.js. Entries whose page
// file does not exist yet show a placeholder, so a ticket adds a page by
// adding its file, without editing this list.

export const NAV = [
  { id: "dashboard", title: "Dashboard" },
  { id: "instances", title: "Instances" },
  { id: "launch-profiles", title: "Launch Profiles" },
  { id: "models-library", title: "Models" },
  { id: "models-library", title: "Library", sub: true },
  { id: "models-discover", title: "Discover", sub: true },
  { id: "models-downloads", title: "Downloads", sub: true },
  { id: "models-import", title: "Import", sub: true },
  { id: "engines", title: "Engines" },
  { id: "gateway-access", title: "Gateway & Access" },
  { id: "settings", title: "Settings" },
];

export const DEFAULT_PAGE = "dashboard";
