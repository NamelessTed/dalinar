// Settings: one card per section, each its own module in js/settings/.
// Later tickets add a section by adding a file and one line here.

import { h, useStyles } from "../lib/dom.js";
import { mountDownloadsSettings } from "../settings/downloads.js";
import { mountHuggingFaceSettings } from "../settings/huggingface.js";
import { mountLibrarySettings } from "../settings/library.js";
import { mountSelfUpdateSettings } from "../settings/self-update.js";
import { mountSetupSettings } from "../settings/setup.js";

export function mount(root, ctx) {
  useStyles("/css/pages/settings.css");
  root.append(h("h1", {}, "Settings"));
  const sections = [
    mountLibrarySettings,
    mountDownloadsSettings,
    mountHuggingFaceSettings,
    mountSelfUpdateSettings,
    mountSetupSettings,
  ].map((m) => {
    const el = h("section", { class: "card settings-section" });
    root.append(el);
    return m(el, ctx);
  });
  return () => sections.forEach((c) => c?.());
}
