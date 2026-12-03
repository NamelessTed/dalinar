// Instances: every Instance with its state, Devices and direct port, plus a
// detail panel for one (#/instances/<id>): stop, a one-click test prompt,
// and its log streaming live. A crashed, restarting or failed Instance shows
// why it ended (e.g. out of VRAM), what the restart policy does about it, and
// the Engine's last log lines. State comes from the `instances` topic, new
// log lines from `instance_log`; the log backlog from GET .../log.

import { h, replace, useStyles } from "../lib/dom.js";
import { banner } from "../models/shared.js";
import { instanceStatus, isActive, deviceLabel, since, crashNotice } from "../instances/shared.js";

const MAX_LOG_LINES = 5000;

export function mount(root, ctx) {
  useStyles("/css/pages/instances.css");
  const table = h("div", { id: "instance-list" }, h("p", { class: "muted" }, "Loading…"));
  const panel = h("section", { id: "instance-detail", "aria-live": "polite" });
  root.append(
    h("section", { "aria-labelledby": "instances-h" },
      h("h1", { id: "instances-h" }, "Instances"),
      h("p", { class: "muted intro" }, "Running Engines, each serving one Model. Start one from ",
        h("a", { href: "#/launch-profiles" }, "Launch Profiles"), "."),
      table),
    panel);

  let instances = null;
  let host = null;
  let selected = location.hash.split("/")[2] ?? null;
  let alive = true;

  // The selected Instance's log: kept by seq so the backlog and live lines merge.
  const log = { id: null, lines: [], lastSeq: 0, follow: true };
  const logEl = h("pre", { class: "log", id: "instance-log", tabindex: "0", "aria-label": "Instance log" });
  logEl.addEventListener("scroll", () => {
    log.follow = logEl.scrollTop + logEl.clientHeight >= logEl.scrollHeight - 4;
  });
  const promptInput = h("input", {
    class: "input", id: "test-prompt-input", type: "text", "aria-label": "Test prompt",
    placeholder: "Reply with one short friendly sentence.",
  });
  const promptResult = h("div", { id: "test-prompt-result", "aria-live": "polite" });
  const actionNotice = h("div", { id: "instance-notice" });

  function addLines(lines) {
    const fresh = lines.filter((l) => l.seq > log.lastSeq);
    if (!fresh.length) return;
    log.lastSeq = fresh[fresh.length - 1].seq;
    log.lines.push(...fresh);
    if (log.lines.length > MAX_LOG_LINES) log.lines.splice(0, log.lines.length - MAX_LOG_LINES);
    for (const l of fresh) {
      logEl.append(h("span", { class: l.source === "stderr" ? "line stderr" : "line", "data-seq": l.seq }, l.text, "\n"));
    }
    while (logEl.childElementCount > MAX_LOG_LINES) logEl.firstElementChild.remove();
    if (log.follow) logEl.scrollTop = logEl.scrollHeight;
  }

  function loadBacklog() {
    const id = log.id;
    if (!id) return;
    ctx.api.get(`/api/instances/${id}/log`).then((v) => { if (alive && log.id === id) addLines(v.lines); }, () => {});
  }

  function select(id) {
    if (log.id === id) return;
    log.id = id;
    log.lines = [];
    log.lastSeq = 0;
    log.follow = true;
    replace(logEl);
    replace(promptResult);
    replace(actionNotice);
    loadBacklog();
  }

  function render() {
    if (!instances) return;
    const list = instances.instances;
    if (!list.length) {
      replace(table, h("section", { class: "empty", id: "instances-empty" },
        h("h2", {}, "No Instances"), h("p", {}, "Start a Launch Profile to run a Model.")));
      replace(panel);
      return;
    }
    if (!list.some((i) => i.id === selected)) selected = list[list.length - 1].id;
    select(selected);
    replace(table, h("div", { class: "table-wrap" }, h("table", { class: "table", id: "instances-table" },
      h("thead", {}, h("tr", {},
        h("th", {}, "Launch Profile"), h("th", {}, "State"), h("th", {}, "Devices"),
        h("th", {}, "Direct port"), h("th", {}, "Started"), h("th", {}))),
      h("tbody", {}, list.map((i) => h("tr", {
        "data-instance-id": i.id, "data-state": i.state, class: i.id === selected ? "selected" : null,
      },
        h("td", {}, h("a", { href: `#/instances/${i.id}`, class: "model-name" }, i.name),
          h("div", { class: "model-sub" }, `${i.engine_id} · ${i.build_id} ${i.build_version}`)),
        h("td", {}, instanceStatus(i)),
        h("td", { class: "mono" }, i.devices.map((d) => deviceLabel(host, d)).join(", ")),
        h("td", {}, i.address ? h("span", { class: "addr", "data-port": i.port }, i.address) : h("span", { class: "muted" }, "–")),
        h("td", { class: "num" }, since(i.started_at)),
        h("td", { class: "right actions" },
          i.state === "ready" ? h("button", { class: "btn", type: "button", "data-action": "test", onclick: () => { selected = i.id; history.replaceState(null, "", `#/instances/${i.id}`); render(); runTest(i); } }, "Test") : null,
          isActive(i) ? h("button", { class: "btn", type: "button", "data-action": "stop", disabled: i.state === "stopping", onclick: () => stop(i) }, "Stop") : null,
          i.state === "stopped" ? h("button", { class: "btn", type: "button", "data-action": "start", title: "Start a new Instance from this Launch Profile", onclick: () => start(i) }, "Start") : null,
          !isActive(i) ? h("button", { class: "btn", type: "button", "data-action": "dismiss", title: "Remove this Instance permanently", onclick: () => dismiss(i) }, "Dismiss") : null)))))));
    renderPanel(list.find((i) => i.id === selected));
  }

  function renderPanel(i) {
    replace(panel,
      h("div", { class: "page-head" },
        h("h2", { id: "instance-detail-h" }, i.name), instanceStatus(i),
        i.address ? h("span", { class: "muted" }, "Direct port ", h("span", { class: "addr" }, i.address)) : null),
      actionNotice,
      crashNotice(i, { id: "instance-error" }),
      h("div", { class: "card test-prompt" },
        h("h3", {}, "Test prompt"),
        h("form", { class: "field", onsubmit: (ev) => { ev.preventDefault(); runTest(i); } },
          promptInput,
          h("button", { class: "btn primary", type: "submit", id: "test-prompt-send", disabled: i.state !== "ready",
            title: i.state === "ready" ? "Send a short chat completion to this Instance" : "The Instance must be ready" }, "Send")),
        promptResult),
      h("div", { class: "log-head" }, h("h3", {}, "Log"),
        h("span", { class: "muted" }, isActive(i) ? "live" : "ended")),
      logEl);
  }

  async function stop(i) {
    replace(actionNotice);
    try { await ctx.api.post(`/api/instances/${i.id}/stop`); }
    catch (err) { replace(actionNotice, banner(`Couldn't stop ${i.name}: ${err.message}`)); }
  }

  async function dismiss(i) {
    replace(actionNotice);
    try { await ctx.api.delete(`/api/instances/${i.id}`); }
    catch (err) { replace(actionNotice, banner(`Couldn't dismiss ${i.name}: ${err.message}`)); }
  }

  async function start(i) {
    replace(actionNotice);
    try { await ctx.api.post("/api/instances", { launch_profile_id: i.launch_profile_id }); }
    catch (err) { replace(actionNotice, banner(`Couldn't start ${i.name}: ${err.message}`)); }
  }

  async function runTest(i) {
    replace(promptResult, h("p", { class: "muted" }, "Waiting for the Engine…"));
    try {
      const body = promptInput.value.trim() ? { prompt: promptInput.value.trim() } : {};
      const r = await ctx.api.post(`/api/instances/${i.id}/test-prompt`, body);
      if (log.id !== i.id) return;
      replace(promptResult, r.ok
        ? h("div", { class: "reply", "data-ok": "true" },
          h("p", { class: "reply-text" }, r.reply),
          h("p", { class: "muted num" }, `${r.elapsed_ms} ms${r.completion_tokens != null ? ` · ${r.completion_tokens} tokens` : ""}`))
        : h("div", { class: "reply", "data-ok": "false", role: "alert" },
          h("p", {}, h("span", { class: "error-text" }, "\u2716 "), r.error.message)));
    } catch (err) {
      replace(promptResult, banner(err.message));
    }
  }

  const offs = [
    ctx.subscribe("host", (v) => { const first = !host; host = v; if (first) render(); }),
    ctx.subscribe("instance_log", (v) => { if (v.instance_id === log.id) addLines(v.lines); }),
    ctx.subscribe("instances", (v) => { instances = v; render(); }),
    // Lines sent while the stream reconnected are fetched again.
    ctx.onConnection((ok) => { if (ok) loadBacklog(); }),
  ];
  return () => { alive = false; offs.forEach((off) => off()); };
}
