// Launch Profiles: create a Profile (Engine, installed Build, Library Model,
// Devices in priority order (with a Split Mode for several), context length
// and the Engine's settings), start it as an
// Instance, and rename, duplicate or delete the saved ones. An autostart
// Profile starts with the service and is restarted after a crash (11).
//
// The settings controls are generated from the manifest's settings schema: the
// page knows the schema's vocabulary (`type`, `tier`, `role`, `min`, `max`,
// `step`, `unit`, `options`, `default`) and nothing about any particular
// Engine's flags, so a new Engine needs no UI code. `extra_args` is the one
// free-text field, for flags a manifest doesn't declare.
//
// The speculative-decoding dropdown and Drafter picker
// (`../profiles/speculative.js`) draw `POST /api/speculative-options`.
//
// `POST /api/setting-options` (38) says how each setting stands for the
// chosen Model: the value it takes from the Model (e.g. a family setting),
// whether it applies to that family (greyed out with the reason if not,
// and never saved), which enum options do, and whether the Engine decides
// it when left alone (`engine_decides`: the control offers "<Engine>
// decides", which sends nothing).
//
// Which Engines and Models are selectable is the Compatibility Resolver's
// answer (`POST /api/compatibility`, 08): what can't be chosen stays in the
// list, greyed out with the reason. `#/launch-profiles/new?engine=<id>` or
// `?model=<id>` (the Engines and Library pages' "Create Launch Profile")
// starts the editor from that Engine or Model.
//
// The choices come from the live `engines`, `library` and `host` topics; the
// saved Profiles from `launch_profiles`, their Instances from `instances`.
// The Footprint Estimate beside the form (`../profiles/footprint.js`) is
// asked again on every change to the draft.

import { h, replace, useStyles } from "../lib/dom.js";
import { banner } from "../models/shared.js";
import { libraryNote } from "../models/compatibility.js";
import { brokenMarker } from "../lib/deletion.js";
import { instanceStatus, isActive, deviceLabel } from "../instances/shared.js";
import { mountFootprint } from "../profiles/footprint.js";
import { devicePicker, splitModeField, splitPercentagesField, percentagesBody } from "../profiles/devices.js";
import { speculativeFields } from "../profiles/speculative.js";

export function mount(root, ctx) {
  useStyles("/css/pages/instances.css");
  const form = h("form", {
    class: "card profile-form", id: "profile-form", onsubmit: (ev) => { ev.preventDefault(); save(); },
    oninput: () => refreshEstimate(), onchange: () => refreshEstimate(),
  });
  const footprintEl = h("aside", { class: "card footprint", id: "footprint", "aria-labelledby": "footprint-h", "aria-live": "polite" });
  const notice = h("div", { id: "profile-notice", "aria-live": "polite" });
  const list = h("div", { id: "profile-list" }, h("p", { class: "muted" }, "Loading…"));
  const heading = h("h2", { id: "new-profile-h" }, "New Launch Profile");
  root.append(
    h("section", { "aria-labelledby": "profiles-h" },
      h("h1", { id: "profiles-h" }, "Launch Profiles"),
      h("p", { class: "muted intro" },
        "A Launch Profile is a saved Engine, Build, Model, Devices and settings. Starting one makes an Instance."),
      notice,
      list),
    h("section", { "aria-labelledby": "new-profile-h" }, heading,
      h("div", { class: "profile-editor" }, form, footprintEl)));
  const footprint = mountFootprint(footprintEl, ctx);

  const data = { engines: null, library: null, host: null, profiles: null, instances: null };
  const detail = new Map(); // engine id -> GET /api/engines/{id}
  const pick = {
    engine: "", build: "", model: "", devices: [], context: "", name: "",
    splitMode: null, // with several Devices: the chosen Split Mode (null = the service's default)
    percentages: {}, // Device id -> the Advanced split percentage typed; empty = by free VRAM
    options: null,   // the latest POST /api/device-options answer for engine/build/devices
    optionsKey: "",  // what `options` was asked for
    settings: {},   // setting id -> the value in the form; absent = the manifest's default
    method: "",     // the Speculative Method id; "" = Off (16)
    drafter: "",    // the Drafter's Library Model id
    spec: null,     // the latest POST /api/speculative-options answer
    specKey: "",    // what `spec` was asked for
    vision: null,   // the latest POST /api/vision-options answer (17)
    visionKey: "",  // what `vision` was asked for
    settingOptions: null,   // the latest POST /api/setting-options answer (38)
    settingOptionsKey: "",  // what `settingOptions` was asked for
    downloading: [], // Drafter download bodies queued from the picker
    extraArgs: "",  // the Advanced field's raw text
    autostart: false, // start with the service, restart after a crash (11)
    readPictures: false, // the "read pictures" toggle (17)
    editing: null,  // the id of the Profile being edited, or null for a new one
    advancedOpen: false,
    compat: null,    // POST /api/compatibility {engine_id} for the chosen Engine: its Models' status
    compatKey: "",   // what `compat` was asked for
    fromModel: null, // POST /api/compatibility {model_id} when started from a Model: the Engines' status
    fromModelKey: "",
  };
  // Started from an Engine or a Model (spec 75).
  const startFrom = new URLSearchParams(location.hash.split("?")[1] ?? "");
  if (startFrom.get("engine")) pick.engine = startFrom.get("engine");
  if (startFrom.get("model")) pick.model = startFrom.get("model");
  let engineName = "The Engine"; // for "<Engine> decides" (38)
  let libraryVersion = 0; // bumps on every `library` message, so compatibility is asked again
  let alive = true;

  const say = (kind, text) => replace(notice, kind === "error"
    ? banner(text)
    : h("div", { class: "banner ok-notice", role: "status" }, text));

  // --- form ---
  function renderForm() {
    if (!data.engines || !data.library || !data.host) {
      replace(form, h("p", { class: "muted" }, "Loading…"));
      return;
    }
    // Every Engine is listed; one that can't be chosen is greyed out with why.
    const allEngines = data.engines.engines;
    if (!allEngines.some((e) => e.available && e.builds.some((b) => b.installed))) {
      replace(form, h("p", { id: "profile-no-engine" }, "No Engine Build is installed yet. Install one on the ",
        h("a", { href: "#/engines" }, "Engines"), " page first."));
      return;
    }
    askFromModel();
    const engineReason = (e) => {
      if (!e.available) return "unavailable: its Engine Manifest is invalid";
      if (!e.builds.some((b) => b.installed)) return "no Build installed — install one on the Engines page";
      const told = pick.fromModel?.engines?.find((o) => o.id === e.id);
      if (told?.status === "incompatible" && !pick.editing) return told.reason ?? "can't run this Model";
      return null;
    };
    const engines = allEngines.filter((e) => !engineReason(e));
    if (!engines.some((e) => e.id === pick.engine)) {
      const fallback = allEngines.find((e) => e.id === pick.engine && e.available && e.builds.some((b) => b.installed));
      pick.engine = (engines[0] ?? fallback ?? allEngines.find((e) => e.available && e.builds.some((b) => b.installed))).id;
    }
    const engine = allEngines.find((e) => e.id === pick.engine);
    const builds = engine.builds;
    if (!builds.some((b) => b.id === pick.build && b.installed)) pick.build = builds.find((b) => b.installed).id;
    const build = builds.find((b) => b.id === pick.build);

    const models = data.library.families.flatMap((f) => f.models.map((m) => ({ ...m, family: f.name })));
    // The resolver's answer for this Engine: incompatible Models are
    // greyed out with its reason, uncertain ones say so and stay choosable.
    askCompat(engine.id);
    const compat = pick.compat?.engine?.id === engine.id ? pick.compat : null;
    const formats = engine.features?.model_formats ?? [];
    const modelStatus = (m) => {
      const o = compat?.models?.find((x) => x.kind === "library" && x.id === m.id);
      if (o) return o;
      return formats.includes(m.format)
        ? { status: "compatible" }
        : { status: "incompatible", reason: `${engine.name} can't read ${String(m.format).toUpperCase()}` };
    };
    const modelOk = (m) => modelStatus(m).status !== "incompatible";
    if (!models.some((m) => m.id === pick.model && modelOk(m))) pick.model = models.find(modelOk)?.id ?? "";

    const devices = data.host.devices;
    const deviceReason = (d) => {
      const told = pick.options?.build_id === build.id
        ? pick.options.devices.find((o) => o.device_id === d.id) : null;
      if (told) return told.reason;
      if (build.gpu_architectures.includes("any")) return null;
      return build.gpu_architectures.includes(d.architecture) ? null : `${build.name} doesn't run on ${d.architecture ?? "this GPU"}`;
    };
    pick.devices = pick.devices.filter((id) => devices.some((d) => d.id === id && !deviceReason(d)));
    if (!pick.devices.length) {
      // Never an integrated GPU unasked (40): it is ticked by the user.
      const first = devices.find((d) => !deviceReason(d) && d.kind !== "integrated");
      if (first) pick.devices = [first.id];
    }
    askOptions(engine.id, build.id);
    askSpeculative(engine.id, build.id, pick.model);
    askVision(engine.id, build.id, pick.model);
    askSettingOptions(engine.id, pick.model);
    engineName = engine.name;

    const schema = detail.get(engine.id)?.settings;
    // The context length is a setting like any other in the manifest, but it
    // always belongs to the basics and the Profile names it directly, so it
    // has its own field above and is never in the `settings` map.
    const ctxSetting = schema?.find((s) => s.role === "context_length");
    if (ctxSetting && pick.context === "") pick.context = String(ctxSetting.default);
    const model = models.find((m) => m.id === pick.model);
    const defaultName = model ? `${model.id}@${engine.name.toLowerCase().replace(/\s+/g, "-")}` : "";

    const select = (id, label, value, options, onchange) => field(id, label,
      h("select", { class: "input", id, name: id, onchange: (ev) => { onchange(ev.target.value); renderForm(); } },
        options.map((o) => h("option", { value: o.value, selected: o.value === value, disabled: o.disabled, title: o.title }, o.label))));

    const declared = (schema ?? []).filter((s) => s.role !== "context_length");
    const basics = declared.filter((s) => s.tier === "basic").map(settingField);
    const advanced = declared.filter((s) => s.tier !== "basic").map(settingField);
    const options = pick.options?.build_id === build.id && pick.options?.engine_id === engine.id ? pick.options : null;
    const split = splitPercentagesField({
      host: data.host, options, chosen: pick.devices, splitMode: pick.splitMode, percentages: pick.percentages,
      onChange: (id, value) => { pick.percentages = { ...pick.percentages, [id]: value }; },
    });
    if (split) advanced.unshift(split);

    heading.textContent = pick.editing ? "Edit Launch Profile" : "New Launch Profile";
    replace(form,
      h("div", { class: "form-grid" },
        select("profile-engine", "Engine", pick.engine,
          allEngines.map((e) => {
            const why = e.id === pick.engine ? null : engineReason(e);
            return { value: e.id, disabled: !!why, label: why ? `${e.name} — ${why}` : e.name, title: why ?? "" };
          }),
          (v) => { pick.engine = v; pick.context = ""; pick.settings = {}; pick.method = ""; pick.methodTouched = false; pick.drafter = ""; pick.visionKey = ""; loadDetail(v); }),
        select("profile-build", "Engine Build", pick.build,
          builds.map((b) => ({
            value: b.id, disabled: !b.installed,
            label: b.installed ? `${b.name} · ${b.version}` : `${b.name} (not installed)`,
            title: b.installed ? "" : "Install it on the Engines page",
          })),
          (v) => { pick.build = v; }),
        models.length
          ? select("profile-model", "Model", pick.model,
            models.map((m) => {
              const s = modelStatus(m);
              const label = s.status === "incompatible"
                ? `${m.name} — ${s.reason}`
                : s.status === "uncertain" ? `${m.name} (${m.family}) — uncertain: ${s.reason}` : `${m.name} (${m.family})`;
              return { value: m.id, disabled: s.status === "incompatible", label, title: s.reason ?? "" };
            }),
            (v) => { pick.model = v; pick.drafter = ""; pick.visionKey = ""; })
          : field("profile-model", "Model", h("p", { class: "muted", id: "profile-model" }, "The Library is empty. ",
            h("a", { href: "#/models-discover" }, "Download a Model"), " first.")),
        // Why nothing in the Library runs on this Engine (33), with a link
        // to Discover for the format it reads.
        compat?.library_note
          ? h("div", { class: "field", id: "profile-library-note" }, libraryNote(compat.library_note))
          : null,
        devices.length
          ? devicePicker({
            host: data.host, options, chosen: pick.devices, multiDevice: !!engine.features?.multi_device,
            onChange: (next) => { pick.devices = next; if (next.length < 2) pick.splitMode = null; renderForm(); },
          })
          : field("profile-devices", "Device", h("p", { class: "muted", id: "profile-devices" }, "No Devices found on this Host.")),
        pick.devices.length > 1
          ? splitModeField({ options, splitMode: pick.splitMode, onChange: (v) => { pick.splitMode = v; renderForm(); } })
          : null,
        field("profile-context", "Context length", h("div", { class: "with-unit" },
          h("input", {
            class: "input num", id: "profile-context", name: "context_length", type: "number", required: true,
            min: ctxSetting?.min, max: ctxSetting?.max, step: ctxSetting?.step ?? 1, value: pick.context,
            oninput: (ev) => { pick.context = ev.target.value; },
          }),
          h("span", { class: "muted" }, ctxSetting?.unit ?? "tokens")),
          ctxSetting ? `${ctxSetting.description} Recommended: ${ctxSetting.default}.` : null),
        field("profile-name", "Name", h("input", {
          class: "input", id: "profile-name", name: "name", type: "text", value: pick.name, placeholder: defaultName,
          oninput: (ev) => { pick.name = ev.target.value; },
        }), "Shown to front-ends as the model name. Leave empty for the default."),
        visionField(),
        autostartField(),
        ...speculative(engine.id, build.id),
        ...basics),
      advancedBlock(advanced, schema),
      h("div", { class: "form-actions" },
        h("button", { class: "btn primary", type: "submit", id: "profile-create", disabled: !pick.model || !pick.devices.length },
          pick.editing ? "Save changes" : "Save Launch Profile"),
        pick.editing
          ? h("button", { class: "btn", type: "button", id: "profile-cancel", onclick: stopEditing }, "Cancel")
          : null));
    refreshEstimate();
  }

  /** What the editor would save, or null while it can't be saved yet. */
  function draftBody() {
    if (!pick.engine || !pick.model || !pick.devices.length || pick.context === "") return null;
    const body = {
      engine_id: pick.engine, build_id: pick.build, model_id: pick.model, devices: [...pick.devices],
      context_length: Number(pick.context),
      settings: chosenForSave(detail.get(pick.engine)?.settings),
      extra_args: pick.extraArgs,
      split_percentages: percentagesBody(pick.devices, pick.percentages),
    };
    if (pick.devices.length > 1 && pick.splitMode) body.split_mode = pick.splitMode;
    if (pick.name.trim()) body.name = pick.name.trim();
    body.speculative_method = pick.method || null;
    body.read_pictures = pick.readPictures;
    const method = pick.spec?.methods?.find((m) => m.id === pick.method);
    body.drafter_model_id = method?.needs_drafter && pick.drafter ? pick.drafter : null;
    return body;
  }

  /** Ask the Compatibility Resolver how every Library Model stands against
   * this Engine (again when the Library changes). */
  function askCompat(engineId) {
    const key = `${engineId}#${libraryVersion}`;
    if (key === pick.compatKey) return;
    pick.compatKey = key;
    ctx.api.post("/api/compatibility", { engine_id: engineId }).then((o) => {
      if (!alive || pick.compatKey !== key) return;
      pick.compat = o;
      renderForm();
    }, () => { if (pick.compatKey === key) pick.compatKey = ""; });
  }

  /** Started from a Model: which Engines can run it. */
  function askFromModel() {
    const id = startFrom.get("model");
    if (!id) return;
    const key = `${id}#${libraryVersion}`;
    if (key === pick.fromModelKey) return;
    pick.fromModelKey = key;
    ctx.api.post("/api/compatibility", { model_id: id }).then((o) => {
      if (!alive || pick.fromModelKey !== key) return;
      pick.fromModel = o;
      renderForm();
    }, () => { if (pick.fromModelKey === key) pick.fromModelKey = ""; });
  }

  /** Ask the service which Speculative Methods and Drafters this Model can
   * use here (only when the choice or the Library changed). */
  function askSpeculative(engineId, buildId, modelId) {
    if (!modelId) return;
    const choice = { engine_id: engineId, build_id: buildId, model_id: modelId };
    const key = JSON.stringify(choice);
    if (key === pick.specKey) return;
    pick.specKey = key;
    ctx.api.post("/api/speculative-options", choice).then((o) => {
      if (!alive || pick.specKey !== key) return;
      pick.spec = o;
      // The Engine's recommended Method starts on, until the user picks one (Paiton: on by default).
      if (!pick.method && !pick.methodTouched && !pick.editing) {
        const rec = o.methods?.find((m) => m.recommended && m.available);
        if (rec) pick.method = rec.id;
      }
      renderForm();
    }, () => { if (pick.specKey === key) pick.specKey = ""; });
  }

  /** Ask how each setting stands for this Model and the choices so far
   * (38): again whenever the Engine, the Model or a choice changed. */
  function askSettingOptions(engineId, modelId) {
    const choice = { engine_id: engineId, model_id: modelId || null, settings: chosenForAsk(detail.get(engineId)?.settings) };
    const key = JSON.stringify(choice);
    if (key === pick.settingOptionsKey) return;
    pick.settingOptionsKey = key;
    ctx.api.post("/api/setting-options", choice).then((o) => {
      if (!alive || pick.settingOptionsKey !== key) return;
      pick.settingOptions = o;
      renderForm();
    }, () => { if (pick.settingOptionsKey === key) pick.settingOptionsKey = ""; });
  }

  /** This setting's standing for the chosen Model, once the service said. */
  function settingOptionFor(s) {
    const o = pick.settingOptions;
    if (!o || o.engine_id !== pick.engine || (o.model_id ?? "") !== (pick.model || "")) return null;
    return o.settings.find((x) => x.id === s.id) ?? null;
  }

  /** Ask the service whether this Model and Engine can read pictures
   * (only when the choice changed) (17). */
  function askVision(engineId, buildId, modelId) {
    if (!modelId) return;
    const choice = { engine_id: engineId, build_id: buildId, model_id: modelId };
    const key = JSON.stringify(choice);
    if (key === pick.visionKey) return;
    pick.visionKey = key;
    ctx.api.post("/api/vision-options", choice).then((o) => {
      if (!alive || pick.visionKey !== key) return;
      pick.vision = o;
      renderForm();
    }, () => { if (pick.visionKey === key) pick.visionKey = ""; });
  }

  /** "Read pictures" (17): always visible in the basics; greyed out with
   * the reason when the Model has no Vision Projector or the Engine has no
   * vision support. When on, the projector is passed to the Engine. */
  function visionField() {
    const v = pick.vision;
    const fresh = v?.engine_id === pick.engine && v?.model_id === pick.model;
    const on = pick.readPictures;
    const text = h("span", { class: "switch-text" }, on ? "On" : "Off");
    const box = h("input", {
      type: "checkbox", id: "profile-vision", name: "read_pictures", class: "switch",
      checked: on, disabled: !fresh || !v.enabled,
      title: fresh && !v.enabled ? v.reason : "",
      onchange: (ev) => { pick.readPictures = ev.target.checked; text.textContent = ev.target.checked ? "On" : "Off"; refreshEstimate(); },
    });
    return field("profile-vision", "Read pictures",
      h("label", { class: "switch-row", for: "profile-vision" }, box, text),
      fresh && !v.enabled
        ? v.reason
        : "Use the Model's Vision Projector so this Instance can read pictures. Needs a Model with a Vision Projector and an Engine that supports vision.");
  }

  function speculative(engineId, buildId) {
    const fresh = pick.spec?.engine_id === engineId && pick.spec?.model_id === pick.model;
    return speculativeFields({
      options: fresh ? pick.spec : null,
      method: pick.method, drafter: pick.drafter, downloading: pick.downloading,
      onMethod: (v) => { pick.method = v; pick.methodTouched = true; renderForm(); },
      onDrafter: (v) => { pick.drafter = v; refreshEstimate(); },
      onDownload: async (body) => {
        pick.downloading = [...pick.downloading, body];
        renderForm();
        try {
          await ctx.api.post("/api/downloads", body);
          say("ok", "The Drafter is downloading; it appears here when it's in the Library.");
        } catch (err) {
          pick.downloading = pick.downloading.filter((b) => b !== body);
          say("error", `Couldn't download the Drafter: ${err.message}`);
          renderForm();
        }
      },
    });
  }

  /** Ask the service what the Devices part may offer for this Engine Build
   * and choice of Devices (only when that choice changed). */
  function askOptions(engineId, buildId) {
    const choice = { engine_id: engineId, build_id: buildId, devices: [...pick.devices], split_mode: pick.splitMode };
    const key = JSON.stringify(choice);
    if (key === pick.optionsKey) return;
    pick.optionsKey = key;
    ctx.api.post("/api/device-options", choice).then((o) => {
      if (!alive || pick.optionsKey !== key) return;
      pick.options = o;
      // An Engine that runs on one Device keeps only the Primary Device.
      if (!o.multiple_devices.supported && pick.devices.length > 1) pick.devices = pick.devices.slice(0, 1);
      if (pick.splitMode && !o.split_modes.some((m) => m.id === pick.splitMode && m.available)) pick.splitMode = null;
      renderForm();
    }, () => { if (pick.optionsKey === key) pick.optionsKey = ""; });
  }

  /** The Footprint Estimate follows the draft as it is typed. */
  function refreshEstimate() {
    const body = draftBody();
    if (body && pick.editing) body.launch_profile_id = pick.editing;
    footprint?.update(body);
  }

  function field(id, label, control, help) {
    return h("div", { class: "form-field" },
      h("label", { for: id }, label), control,
      help ? h("div", { class: "help" }, help) : null);
  }

  /** Everything an Engine declares as advanced, behind one fold, with the
   * free-text extra arguments the manifest can't describe. */
  function advancedBlock(fields, schema) {
    const body = schema == null
      ? [h("p", { class: "muted" }, "This Engine's settings are still loading.")]
      : [fields.length ? h("div", { class: "form-grid" }, fields) : null, extraArgsField()];
    return h("details", {
      class: "advanced", id: "profile-advanced", open: pick.advancedOpen,
      ontoggle: (ev) => { pick.advancedOpen = ev.target.open; },
    },
      h("summary", {}, `Advanced settings${schema ? ` (${fields.length + 1})` : ""}`),
      h("div", { class: "advanced-body" }, body));
  }

  function autostartField() {
    const text = h("span", { class: "switch-text" }, pick.autostart ? "On" : "Off");
    return field("profile-autostart", "Autostart", h("label", { class: "switch-row", for: "profile-autostart" },
      h("input", {
        type: "checkbox", id: "profile-autostart", name: "autostart", class: "switch", checked: pick.autostart,
        onchange: (ev) => { pick.autostart = ev.target.checked; text.textContent = ev.target.checked ? "On" : "Off"; },
      }), text),
    "Start an Instance when Dalinar starts, and restart it automatically (a few times) if it crashes.");
  }

  function extraArgsField() {
    return field("profile-extra", "Extra arguments",
      h("textarea", {
        class: "input mono", id: "profile-extra", name: "extra_args", rows: 2, spellcheck: "false",
        placeholder: "--rope-scale 1.25 --override-tensor \"kv_b[0..3]\"",
        oninput: (ev) => { pick.extraArgs = ev.target.value; },
      }, pick.extraArgs),
      "Flags this Engine's manifest doesn't declare, passed to the Engine after everything above, so they win "
      + "over a value set here. Quote anything containing a space.");
  }

  // --- one control per declared setting, chosen by its declared type ---
  function settingField(s) {
    const id = `profile-setting-${cssSafe(s.id)}`;
    const answer = settingOptionFor(s);
    const helpEl = h("div", { class: "help" });
    // Doesn't apply to the Model Family this Profile runs (38): shown greyed
    // out with the reason, never saved, never sent.
    if (answer && !answer.applies) {
      helpEl.textContent = `${answer.reason ?? "Doesn't apply here."} ${s.description}`;
      return h("div", { class: "form-field inapplicable", "data-setting": s.id, "data-applies": "false" },
        h("label", { for: id }, s.name),
        h("input", { class: "input", id, name: s.id, type: "text", disabled: true, value: "Doesn't apply", title: answer.reason ?? "" }),
        helpEl);
    }
    const decides = s.engine_decides ? `${engineName} decides` : null;
    const paint = (value) => { helpEl.textContent = describe(s, value); };
    const set = (value) => {
      if (value == null || value === "") delete pick.settings[s.id];
      else pick.settings[s.id] = value;
      paint(value);
      // Other settings may depend on this one (38): ask again.
      if (s.type === "enum") renderForm();
    };
    let control;
    if (s.type === "toggle") {
      const on = truthy(current(s));
      const text = h("span", { class: "switch-text" }, on ? "On" : "Off");
      const box = h("input", {
        type: "checkbox", id, name: s.id, checked: on, class: "switch",
        onchange: (ev) => { set(ev.target.checked); text.textContent = ev.target.checked ? "On" : "Off"; },
      });
      control = h("label", { class: "switch-row", for: id }, box, text);
    } else if (s.type === "enum") {
      const value = String(current(s));
      const optionAnswer = (o) => answer?.options?.find((x) => x.value === o.value);
      const choices = s.options.map((o) => {
        const no = optionAnswer(o)?.applies === false;
        return h("option", {
          value: o.value, selected: o.value === value, disabled: no && o.value !== value,
          title: no ? optionAnswer(o).reason ?? "" : o.description ?? "",
        }, no ? `${o.label} — not for this Model Family` : o.label);
      });
      if (decides) choices.unshift(h("option", { value: "", selected: value === "" }, decides));
      control = h("select", {
        class: "input", id, name: s.id,
        onchange: (ev) => set(ev.target.value),
      }, choices);
    } else {
      // integer and float: a number field, with a slider when the manifest
      // gives both bounds so the range is visible and draggable.
      const step = s.step ?? (s.type === "float" ? "any" : 1);
      const num = h("input", {
        class: "input num", id, name: s.id, type: "number",
        min: s.min, max: s.max, step, value: current(s), placeholder: decides ?? "",
        oninput: (ev) => { set(ev.target.value); if (slider) slider.value = ev.target.value; },
      });
      const slider = s.min == null || s.max == null ? null : h("input", {
        class: "range", type: "range", min: s.min, max: s.max, step, value: current(s) === "" ? (answer?.default ?? s.default) : current(s),
        "aria-label": `${s.name} (slider)`,
        oninput: (ev) => { set(ev.target.value); num.value = ev.target.value; },
      });
      control = h("div", { class: "setting-number" }, slider,
        h("div", { class: "with-unit" }, num, s.unit ? h("span", { class: "muted" }, s.unit) : null));
    }
    paint(current(s));
    return h("div", { class: "form-field", "data-setting": s.id, "data-applies": "true" },
      h("label", { for: id }, s.name), control, helpEl);
  }

  /** The line under a control: what it does, what the Engine recommends, and
   * the bounds it accepts — the manifest's own words, units and defaults. */
  function describe(s, value) {
    const parts = [];
    if (s.description) parts.push(s.description);
    const chosen = s.type === "enum" ? s.options.find((o) => o.value === String(value)) : null;
    if (chosen?.description) parts.push(chosen.description);
    const at = (v) => `${formatValue(s, v)}${s.unit ? ` ${s.unit}` : ""}`;
    const answer = settingOptionFor(s);
    const recommended = answer?.default ?? s.default;
    // Always named, also on a fresh form (SPEC-A-11).
    if (s.engine_decides && (value === "" || value == null)) {
      parts.push(`${engineName} decides (the estimate assumes ${at(recommended)}).`);
    } else if (answer?.from_model) {
      parts.push(sameAsDefault(s, value)
        ? `Follows the Model: ${at(recommended)} (the current value).`
        : `The Model's: ${at(recommended)}.`);
    } else {
      parts.push(sameAsDefault(s, value)
        ? `Recommended: ${at(recommended)} (the current value).`
        : `Recommended: ${at(recommended)}.`);
    }
    if (s.min != null && s.max != null) parts.push(`Between ${at(s.min)} and ${at(s.max)}.`);
    return parts.join(" ");
  }

  /** The value in the form: the user's, else (an Engine-decided setting)
   * nothing, else the Model's or the manifest's default. */
  const current = (s) => {
    if (s.id in pick.settings) return pick.settings[s.id];
    if (s.engine_decides) return "";
    return settingOptionFor(s)?.default ?? s.default;
  };
  const baseline = (s) => settingOptionFor(s)?.default ?? s.default;
  const truthy = (v) => v === true || v === "true";
  const sameAsDefault = (s, value) => same(s, coerce(s, value), coerce(s, baseline(s)));

  /** The schema's type decides what goes over the wire. */
  function coerce(s, raw) {
    if (s.type === "toggle") return truthy(raw);
    if (s.type === "integer" || s.type === "float") {
      const n = Number(raw);
      return Number.isFinite(n) ? (s.type === "integer" ? Math.trunc(n) : n) : null;
    }
    return String(raw);
  }

  function same(s, a, b) {
    if (typeof a === "number" && typeof b === "number") return Math.abs(a - b) < 1e-9;
    return a === b;
  }

  function formatValue(s, v) {
    if (s.type === "toggle") return truthy(v) ? "on" : "off";
    if (s.type === "enum") return s.options.find((o) => o.value === String(v))?.label ?? String(v);
    return String(v);
  }

  /** What the editor would save (38): only what the user chose, so a setting
   * still at the Engine's recommended default (or the Model's own value) is
   * left out and a manifest update moves it. A value for a setting the Engine
   * decides is kept even when it equals the default: choosing it is what
   * sends it. A value for a setting that doesn't apply to the Model Family is
   * dropped. */
  function chosenForSave(schema) {
    return chosenValues(schema, /* drop what doesn't apply */ true);
  }

  /** Every value in the form, when asking the service how the choices so far
   * stand: even one that doesn't apply (the service needs it to answer) and
   * one still at the default (the question is about the form, not about what
   * to store). */
  function chosenForAsk(schema) {
    return chosenValues(schema, /* keep everything chosen */ false);
  }

  /** The shared body: whether inapplicable values are dropped is an
   * explicit parameter at every call, never a defaulted flag. */
  function chosenValues(schema, dropInapplicable) {
    const settings = {};
    for (const s of schema ?? []) {
      if (s.role === "context_length") continue;
      if (!(s.id in pick.settings)) continue;
      if (dropInapplicable && settingOptionFor(s)?.applies === false) continue;
      const value = coerce(s, pick.settings[s.id]);
      if (value == null) continue;
      if (dropInapplicable && settingOptionFor(s)?.options?.find((o) => o.value === value)?.applies === false) continue;
      if (s.engine_decides || !same(s, value, coerce(s, baseline(s)))) settings[s.id] = value;
    }
    return settings;
  }

  function loadDetail(id) {
    if (!id || detail.has(id)) return;
    detail.set(id, null);
    ctx.api.get(`/api/engines/${id}`).then((d) => { detail.set(id, d); if (alive) renderForm(); },
      () => detail.delete(id));
  }

  async function save() {
    const body = draftBody();
    // Autostart only matters to the saved profile, not the Footprint Estimate.
    if (body) body.autostart = pick.autostart;
    replace(notice);
    try {
      const editing = pick.editing;
      const p = editing
        ? await ctx.api.put(`/api/launch-profiles/${editing}`, body)
        : await ctx.api.post("/api/launch-profiles", body);
      const wasEditing = pick.editing;
      stopEditing();
      say("ok", `Saved Launch Profile ${p.name}.`);
      if (!wasEditing) renderForm();
    } catch (err) {
      // The Control API holds the rules, so this is the real validator: an
      // out-of-range value or a name already taken comes back as its message.
      say("error", `Couldn't save the Launch Profile: ${err.message}`);
    }
  }

  function startEditing(p) {
    pick.engine = p.engine_id; pick.build = p.build_id; pick.model = p.model_id;
    pick.devices = [...p.devices]; pick.context = String(p.context_length);
    pick.splitMode = p.split_mode ?? null;
    pick.percentages = Object.fromEntries((p.split_percentages ?? []).map((v, i) => [p.devices[i], String(v)]));
    pick.name = p.name; pick.extraArgs = p.extra_args ?? ""; pick.autostart = !!p.autostart;
    pick.settings = { ...(p.settings ?? {}) };
    pick.method = p.speculative_method ?? ""; pick.drafter = p.drafter_model_id ?? "";
    pick.readPictures = !!p.read_pictures;
    pick.editing = p.id;
    loadDetail(p.engine_id);
    renderForm();
    form.scrollIntoView({ block: "start", behavior: "smooth" });
  }

  /** Back to a blank new Profile, keeping the Engine/Build/Model choices. */
  function stopEditing() {
    pick.editing = null;
    pick.name = ""; pick.settings = {}; pick.extraArgs = ""; pick.autostart = false;
    pick.context = ""; pick.percentages = {}; pick.method = ""; pick.methodTouched = false; pick.drafter = "";
    pick.readPictures = false;
    renderForm();
  }

  // --- list ---
  function renderList() {
    if (!data.profiles) return;
    if (!data.profiles.profiles.length) {
      replace(list, h("section", { class: "empty", id: "profiles-empty" },
        h("h2", {}, "No Launch Profiles yet"), h("p", {}, "Create one below.")));
      return;
    }
    const instances = data.instances?.instances ?? [];
    replace(list, h("div", { class: "table-wrap" }, h("table", { class: "table", id: "profiles-table" },
      h("thead", {}, h("tr", {},
        h("th", {}, "Pin"), h("th", {}, "Launch Profile"), h("th", {}, "Engine"), h("th", {}, "Model"), h("th", {}, "Device"),
        h("th", { class: "right" }, "Context"), h("th", {}, "Autostart"), h("th", {}, "Instance"), h("th", {}))),
      h("tbody", {}, data.profiles.profiles.map((p) => {
        const inst = instances.find((i) => i.launch_profile_id === p.id);
        const running = inst && isActive(inst);
        return h("tr", {
          "data-profile-id": p.id,
          class: p.id === pick.editing ? "selected broken" : p.broken ? "broken" : null,
        },
          h("td", { class: "pin-cell" },
            h("button", {
              class: p.pinned ? "btn pinned" : "btn pin", type: "button", "data-action": "pin",
              title: p.pinned ? "Unpin this Profile" : "Pin this Profile above the unpinned ones",
              "aria-pressed": p.pinned ? "true" : "false",
              "aria-label": `Pin ${p.name}`,
              onclick: () => setPinned(p, !p.pinned),
            }, p.pinned ? "📌" : "☆"),
            h("button", {
              class: p.locked ? "btn locked" : "btn pin", type: "button", "data-action": "lock",
              title: p.locked ? "Unlock this Profile — it is locked" : "Lock this Profile so it can't be edited or deleted",
              "aria-pressed": p.locked ? "true" : "false",
              "aria-label": `Lock ${p.name}`,
              onclick: () => setLocked(p, !p.locked),
            }, p.locked ? "🔒" : "🔓")),
          h("td", {}, h("div", { class: "model-name" }, p.name, p.broken ? brokenMarker(p.missing) : null),
            p.extra_args ? h("div", { class: "model-sub mono" }, p.extra_args) : null),
          h("td", {}, `${p.engine_name ?? p.engine_id} · ${p.build_name ?? p.build_id}`),
          h("td", {}, p.model_name ?? p.model_id,
            p.speculative_method
              ? h("div", { class: "model-sub" }, `speculative: ${p.speculative_method}${p.drafter_model_id ? ` · ${p.drafter_name ?? p.drafter_model_id}` : ""}`)
              : null),
          h("td", { class: "mono" }, p.devices.map((d) => deviceLabel(data.host, d)).join(" + "),
            p.split_mode ? h("div", { class: "model-sub" }, `${p.split_mode} split`
              + (p.split_percentages?.length ? ` · ${p.split_percentages.join(" / ")} %` : " · by free VRAM")) : null),
          h("td", { class: "right num" }, p.context_length),
          h("td", {}, h("label", { class: "switch-row", title: "Start with Dalinar and restart after a crash" },
            h("input", {
              type: "checkbox", class: "switch", "data-action": "autostart", checked: !!p.autostart,
              "aria-label": `Autostart ${p.name}`, onchange: (ev) => setAutostart(p, ev.target.checked),
            }), h("span", { class: "switch-text" }, p.autostart ? "On" : "Off"))),
          h("td", {}, inst ? h("a", { href: `#/instances/${inst.id}` }, instanceStatus(inst)) : h("span", { class: "muted" }, "–")),
          h("td", { class: "right actions" },
            h("button", {
              class: "btn primary", type: "button", "data-action": "start", disabled: running || p.broken,
              title: p.broken
                ? "Broken: what it points at is missing. Bring it back, or Edit this Profile to point at something else."
                : running ? "Already running" : "Start an Instance of this Profile",
              onclick: () => start(p),
            }, "Start"),
            h("button", {
              class: "btn", type: "button", "data-action": "edit", disabled: p.locked,
              title: p.locked
                ? "Locked: unlock this Profile to edit it"
                : "Edit this Profile's settings",
              onclick: () => startEditing(p),
            }, "Edit"),
            h("button", {
              class: "btn", type: "button", "data-action": "duplicate",
              title: "Save a copy to change separately",
              onclick: () => duplicate(p),
            }, "Duplicate"),
            h("button", {
              class: "btn danger", type: "button", "data-action": "delete", disabled: running || p.locked,
              title: p.locked ? "Locked: unlock this Profile to delete it" : running ? "Stop the Instance first" : "Delete this Profile",
              onclick: () => remove(p),
            }, "Delete")));
      })))));
  }

  async function start(p) {
    replace(notice);
    try {
      const inst = await ctx.api.post("/api/instances", { launch_profile_id: p.id });
      location.hash = `#/instances/${inst.id}`;
    } catch (err) {
      say("error", `Couldn't start ${p.name}: ${err.message}`);
    }
  }

  async function setLocked(p, on) {
    replace(notice);
    try {
      await ctx.api.put(`/api/launch-profiles/${p.id}/locked`, { locked: on });
    } catch (err) {
      say("error", `Couldn't change lock for ${p.name}: ${err.message}`);
      renderList();
    }
  }

  async function setPinned(p, on) {
    replace(notice);
    try {
      await ctx.api.put(`/api/launch-profiles/${p.id}/pinned`, { pinned: on });
    } catch (err) {
      say("error", `Couldn't change pin for ${p.name}: ${err.message}`);
      renderList();
    }
  }

  async function setAutostart(p, on) {
    replace(notice);
    try {
      await ctx.api.put(`/api/launch-profiles/${p.id}/autostart`, { autostart: on });
    } catch (err) {
      say("error", `Couldn't change autostart for ${p.name}: ${err.message}`);
      renderList();
    }
  }

  async function duplicate(p) {
    replace(notice);
    try {
      const copy = await ctx.api.post(`/api/launch-profiles/${p.id}/duplicate`, {});
      say("ok", `Duplicated ${p.name} as ${copy.name}.`);
    } catch (err) {
      say("error", `Couldn't duplicate ${p.name}: ${err.message}`);
    }
  }

  async function remove(p) {
    if (!window.confirm(`Delete Launch Profile “${p.name}”? An Instance of it is stopped first.`)) return;
    replace(notice);
    try {
      await ctx.api.delete(`/api/launch-profiles/${p.id}`);
      if (pick.editing === p.id) stopEditing();
      say("ok", `Deleted Launch Profile ${p.name}.`);
    } catch (err) {
      say("error", `Couldn't delete ${p.name}: ${err.message}`);
    }
  }

  const offs = [
    ctx.subscribe("engines", (v) => { data.engines = v; for (const e of v.engines) if (e.available) loadDetail(e.id); renderForm(); }),
    // A Drafter that finished downloading changes the picker: ask again.
    ctx.subscribe("library", (v) => { data.library = v; libraryVersion += 1; pick.specKey = ""; pick.visionKey = ""; pick.downloading = []; renderForm(); }),
    ctx.subscribe("host", (v) => {
      const changed = JSON.stringify(v.devices.map((d) => [d.id, d.name, d.architecture])) !==
        JSON.stringify(data.host?.devices.map((d) => [d.id, d.name, d.architecture]));
      data.host = v;
      if (changed) { renderForm(); renderList(); } // VRAM drift alone needn't redraw the form
    }),
    ctx.subscribe("launch_profiles", (v) => { data.profiles = v; renderList(); }),
    ctx.subscribe("instances", (v) => { data.instances = v; renderList(); }),
  ];
  renderForm();
  return () => { alive = false; footprint.destroy(); offs.forEach((off) => off()); };
}

/** Setting ids are free text in a manifest; keep them usable as element ids. */
function cssSafe(id) {
  return String(id).replace(/[^A-Za-z0-9_-]/g, "-");
}
