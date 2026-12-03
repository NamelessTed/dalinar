# Dalinar visual style

The look is taken from the leatherbound edition of *The Way of Kings*: near-black blue-slate leather, gold-foil filigree borders, and metallic blue foil (the Shardblade and spine medallions). The idea is a dark, quiet surface; gold for structure and titles; blue (Stormlight) for things that are live or interactive.

## Palette (design tokens)

| Token | Hex | Source on the book | Use |
| --- | --- | --- | --- |
| `leather-950` | `#0d1115` | deepest leather shadow | app background |
| `leather-900` | `#141a20` | leather body | sidebar, top bar |
| `leather-800` | `#1c232b` | lit leather | cards and panels |
| `leather-700` | `#262f38` | spine bands | raised controls, inputs, hover |
| `leather-600` | `#34404b` | worn edges | dividers |
| `gold-300` | `#e8cf8a` | foil highlight | headings, active nav text |
| `gold-500` | `#c9a24a` | gold foil | borders, rules, icons, primary buttons |
| `gold-700` | `#8a6a2c` | foil in shadow | subtle borders, disabled gold |
| `storm-300` | `#7fb2ff` | blue foil highlight | links, focus ring glow |
| `storm-500` | `#2f6fe0` | blue foil | interactive accents, selected state, "ready" |
| `storm-700` | `#173d8c` | blue foil in shadow | selected backgrounds, progress tracks |
| `parchment` | `#e6e1d6` | — | body text |
| `parchment-muted` | `#9aa3ad` | — | secondary text |

## Status colors

Gold is reserved for structure, so warnings must not be amber. Warnings could otherwise be mistaken for decoration.

| State | Color | Hex |
| --- | --- | --- |
| Ready / healthy | Stormlight blue (with a faint glow) | `#2f6fe0` → glow `#7fb2ff` |
| Starting / restarting / downloading | storm-300, pulsing | `#7fb2ff` |
| Warning (e.g. Footprint Estimate) | ember | `#d9733a` |
| Crashed / failed / error | crimson | `#c8463d` |
| Stopped / unavailable / greyed out | parchment-muted at reduced opacity | `#9aa3ad` |
| Beta Support Level | a gold-outline badge reading "beta" | `#c9a24a` |

## Typography

- Headings: a classical serif with small-caps feel, echoing the spine stamping (e.g. Cinzel or Cormorant SC), in `gold-300`. Use them only for page and section titles.
- Body and UI: a clean sans (e.g. Inter) in `parchment`.
- Numbers (VRAM, tokens/sec, ports): tabular monospace (e.g. JetBrains Mono).

## Motifs (use sparingly)

- **Gold double rule**: panels and cards have a 1px `gold-700` border; focused or primary panels get a `gold-500` border with a 1px inner `storm-700` line, echoing the blue line inside the gold frame on the cover.
- **Arch**: the page header or empty states may use the cover's pointed-arch frame as a thin gold outline. Decoration only, never behind data.
- **Lattice**: the spine's gold filigree as a very low-opacity texture on the sidebar only.
- **Medallion**: circular badges (Device icons, the app icon) use a gold ring around a blue glyph, like the spine roundels.
- No gradients on data, no glow except Stormlight on live/ready states.

## Accessibility

- Body text on leather meets WCAG AA (`#e6e1d6` on `#141a20` ≈ 13:1).
- Status is never color-only: every state also has an icon and a label.
- The focus ring is `storm-300`, always visible on keyboard focus.

## Layout

- **Left sidebar** (leather-900): Dashboard, Instances, Launch Profiles, Models (Library / Discover / Downloads / Import), Engines, Gateway & Access, Settings.
- **Top bar**: Host name, Gateway address with a copy button, network-access indicator (lock icon), and a crimson-outlined **Kill All** button, always reachable.
- **Dashboard**: a row of Device cards (medallion icon, VRAM bar split per Instance, load/temperature/power), then a table of Instances (state, Devices, tokens/sec, memory actual vs. estimate, actions).
- **Launch Profile editor**: a two-column layout. On the left: the Engine/Build/Model choice, basic settings (context length, Devices with drag-to-order, speculative decoding, read pictures) and an Advanced section that expands when clicked. On the right: a sticky Footprint Estimate panel (VRAM bars per Device plus RAM, with warnings).
- **Settings → Appearance** shows the palette swatches for reference; the main pages never do.
- **Engines and Models**: card grids with Support Level badges; greyed-out options keep their reason visible on hover and in text.
