// The Devices part of the Launch Profile editor (10): which Devices an
// Instance runs on, in priority order (the first is the Primary Device), the
// Split Mode when there is more than one, and per-Device split percentages
// in Advanced.
//
// The service decides what may be offered (`POST /api/device-options`):
// which Devices the Build can use, whether this Engine takes several, which
// Split Modes are valid for the chosen set and why the others are greyed
// out, and the default split by free VRAM. This module only draws that
// answer, so it knows no Engine and no Split Mode by name.

import { h } from "../lib/dom.js";
import { bytes } from "../lib/format.js";
import { deviceLabel } from "../instances/shared.js";

/** The ordered Device list with a checkbox (or, when the Engine runs on one
 * Device, a radio button) per Host Device, and ↑/↓ to reorder the chosen
 * ones. `chosen` is the ordered id list; `onChange(next)` gets a new one.
 * `multiDevice` (the Engine Catalog's flag) holds until the service's
 * answer arrives. */
export function devicePicker({ host, options, chosen, multiDevice = false, onChange }) {
  const multi = options?.multiple_devices?.supported ?? multiDevice;
  const reasonOf = (id) => options?.devices?.find((d) => d.device_id === id)?.reason ?? null;
  const toggle = (id, on) => {
    if (!multi) return onChange(on ? [id] : chosen);
    onChange(on ? [...chosen.filter((c) => c !== id), id] : chosen.filter((c) => c !== id));
  };
  const move = (id, by) => {
    const next = [...chosen];
    const at = next.indexOf(id);
    const to = at + by;
    if (at < 0 || to < 0 || to >= next.length) return;
    [next[at], next[to]] = [next[to], next[at]];
    onChange(next);
  };
  // Chosen Devices first, in priority order, then the rest in Host order.
  const rows = [
    ...chosen.map((id) => host.devices.find((d) => d.id === id)).filter(Boolean),
    ...host.devices.filter((d) => !chosen.includes(d.id)),
  ];
  const list = h("ol", { class: "device-pick", id: "profile-devices", "aria-label": "Devices in priority order" },
    rows.map((d) => {
      const at = chosen.indexOf(d.id);
      const why = reasonOf(d.id);
      const id = `profile-device-${d.id.replace(/[^A-Za-z0-9]/g, "-")}`;
      return h("li", { class: `device-row${at >= 0 ? " chosen" : ""}${why ? " unusable" : ""}`, "data-device-id": d.id },
        h("input", {
          type: multi ? "checkbox" : "radio", name: "profile-device", id, value: d.id,
          checked: at >= 0, disabled: !!why && at < 0,
          onchange: (ev) => toggle(d.id, ev.target.checked),
        }),
        h("label", { for: id, title: why ?? "" },
          h("span", { class: "device-name" }, deviceLabel(host, d.id)),
          d.kind === "integrated" ? h("span", { class: "muted" }, " · integrated") : null,
          h("span", { class: "muted num" }, ` · ${bytes(d.vram_free_bytes)} free`),
          why ? h("span", { class: "device-why" }, ` — ${why}`) : null),
        at >= 0 && chosen.length > 1
          ? h("span", { class: "device-order" },
            at === 0
              ? h("span", { class: "status ready primary-mark" }, h("span", { class: "dot" }), "Primary")
              : h("span", { class: "muted num" }, `#${at + 1}`),
            h("button", {
              class: "btn icon", type: "button", "data-action": "device-up", disabled: at === 0,
              "aria-label": `Move ${d.name} up`, title: "Higher priority", onclick: () => move(d.id, -1),
            }, "↑"),
            h("button", {
              class: "btn icon", type: "button", "data-action": "device-down", disabled: at === chosen.length - 1,
              "aria-label": `Move ${d.name} down`, title: "Lower priority", onclick: () => move(d.id, 1),
            }, "↓"))
          : null);
    }));
  const help = multi
    ? (chosen.length > 1
      ? "The first Device is the Primary Device. Use ↑ ↓ to change the order."
      : "Pick one Device, or several to split the Model across them.")
    : `One Device only: ${options?.multiple_devices?.reason ?? "this Engine runs on one Device"}.`;
  return h("div", { class: "form-field device-field" },
    h("span", { class: "field-label", id: "profile-devices-label" }, multi ? "Devices" : "Device"),
    list,
    h("div", { class: "help", id: "profile-devices-help" }, help));
}

/** The Split Mode select, only with more than one Device. Split Modes the
 * service marks unavailable are greyed out with their reasons. */
export function splitModeField({ options, splitMode, onChange }) {
  if (!options || options.split_modes.length === 0) return null;
  const current = splitMode ?? options.split_mode;
  const chosen = options.split_modes.find((m) => m.id === current);
  const greyed = options.split_modes.filter((m) => !m.available);
  return h("div", { class: "form-field" },
    h("label", { for: "profile-split-mode" }, "Split Mode"),
    h("select", {
      class: "input", id: "profile-split-mode", name: "split_mode",
      onchange: (ev) => onChange(ev.target.value),
    }, options.split_modes.map((m) => h("option", {
      value: m.id, selected: m.id === current, disabled: !m.available,
      title: m.available ? (m.description ?? "") : m.reasons.join("; "),
    }, m.available ? m.name + (m.support_level === "beta" ? " (beta)" : "")
      : `${m.name} — ${m.reasons.join("; ")}`))),
    h("div", { class: "help" },
      chosen?.description ?? "",
      greyed.length ? ` Not available here: ${greyed.map((m) => `${m.name} (${m.reasons.join("; ")})`).join(", ")}.` : ""));
}

/** Advanced: one percentage per chosen Device, for a Split Mode that splits
 * by proportions. Empty boxes = split by each Device's free VRAM.
 * `onChange(id, value)` reports one box as it is typed. */
export function splitPercentagesField({ host, options, chosen, splitMode, percentages, onChange }) {
  if (!options || chosen.length < 2) return null;
  const mode = options.split_modes.find((m) => m.id === (splitMode ?? options.split_mode));
  if (!mode?.uses_proportions) return null;
  const defaults = new Map(options.default_split_percentages.map((s) => [s.device_id, s.percent]));
  const filled = chosen.filter((id) => percentages[id] !== undefined && percentages[id] !== "");
  const sum = filled.reduce((n, id) => n + Number(percentages[id]), 0);
  const help = filled.length === 0
    ? `Leave empty to split by free VRAM (now ${chosen.map((id) => `${defaults.get(id) ?? "?"} %`).join(" / ")}).`
    : `Set every Device; they must add up to 100 % (now ${sum} %). Clear them all to split by free VRAM.`;
  return h("div", { class: "form-field split-percentages", id: "profile-split-percentages" },
    h("span", { class: "field-label" }, "Split proportions"),
    h("div", { class: "split-grid" }, chosen.map((id, i) => {
      const input = `profile-split-${id.replace(/[^A-Za-z0-9]/g, "-")}`;
      return h("div", { class: "with-unit", "data-device-id": id },
        h("label", { for: input, class: "split-device" }, `${i === 0 ? "Primary · " : ""}${deviceLabel(host, id)}`),
        h("input", {
          class: "input num", id: input, type: "number", min: 1, max: 100, step: 1,
          placeholder: String(defaults.get(id) ?? ""), value: percentages[id] ?? "",
          oninput: (ev) => onChange(id, ev.target.value),
        }),
        h("span", { class: "muted" }, "%"));
    })),
    h("div", { class: "help" }, help));
}

/** What the draft sends: `[]` (split by free VRAM) when no box is filled,
 * else one whole number per Device (an empty box as 0, which the service
 * refuses with its reason). */
export function percentagesBody(chosen, percentages) {
  if (chosen.length < 2) return [];
  const filled = chosen.filter((id) => percentages[id] !== undefined && percentages[id] !== "");
  if (!filled.length) return [];
  return chosen.map((id) => Math.trunc(Number(percentages[id] || 0)));
}
