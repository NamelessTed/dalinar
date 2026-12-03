//! ui-polish-07: the Dashboard renders one chart per active Instance,
//! labeled by Launch Profile name, fed by the backlog endpoint plus live
//! `instance_metrics` ticks.
//!
//! Exercised against the real served JS (`ui/js/dashboard/graph.js`) via
//! Node — never against an imagined shape. A minimal DOM stub stands in for
//! the browser (no screenshots, ever).

use std::fs;
use std::path::Path;
use std::process::Command;

use dalinar_testkit::TestHarness;

fn node_available() -> bool {
    Command::new("node").arg("--version").output().is_ok()
}

/// The Node driver: imports the real graph.js with a stubbed DOM/instances
/// state, mounts one chart, prints the rendered card text.
fn write_driver(tmp: &Path) -> std::path::PathBuf {
    let driver = tmp.join("graph-driver.mjs");
    let graph = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/js/dashboard/graph.js");
    let graph_str = graph.to_str().unwrap();
    let script = r#"
import { readFile } from "node:fs/promises";
import { mountGraph } from "__GRAPH__";

class Node {
  constructor(tag) {
    this.tagName = String(tag).toUpperCase();
    this.attrs = {};
    this.children = [];
    this.text = "";
    this.style = {};
    this.listeners = {};
  }
  setAttribute(k, v) { this.attrs[k] = v; }
  addEventListener(k, fn) { this.listeners[k] = fn; }
  append(c) { this.children.push(c); }
  replaceChildren() { this.children = []; this.text = ""; }
  flat() {
    const kids = this.children.map((c) => {
      if (c instanceof Node) return c.flat();
      if (c != null && typeof c.flat === "function") return c.flat();
      return String(c);
    });
    const classAttr = this.attrs.class ? ` class=${this.attrs.class}` : "";
    return `<${this.tagName}${classAttr}>${this.text}${kids.join("")}</${this.tagName}>`;
  }
}
globalThis.Node = Node;
globalThis.document = {
  createElement: (t) => new Node(t),
  createTextNode: (t) => ({ flat: () => String(t) }),
  querySelector: () => null,
  head: new Node("head"),
};

const view = JSON.parse(await readFile(process.argv[2], "utf8"));
const retained = {
  instances: { instances: [{ id: "i1", name: "live-profile", state: "ready" }] },
  instance_metrics: view.metrics,
};
const ctx = {
  api: { get: async (path) => path.endsWith("/metrics-history") ? view.backlog : null },
  subscribe(topic, fn) {
    const r = retained[topic];
    if (r) fn(r);
    return () => {};
  },
};
const root = new Node("section");
mountGraph(root, ctx);
await new Promise((r) => setTimeout(r, 25));
const grid = root.children.find((c) => c.attrs && c.attrs.class === "graph-grid");
console.log(grid ? grid.flat() : "");
"#
    .replace("__GRAPH__", graph_str);
    fs::write(&driver, script).unwrap();
    driver
}

#[tokio::test]
async fn the_dashboard_graph_mounts_a_card_per_active_instance() {
    if !node_available() {
        eprintln!("node not found; skipping the graph check");
        return;
    }
    let svc = TestHarness::start().await;

    // The backlog the served route returns for a live Instance.
    let backlog = serde_json::json!({
        "instance_id": "i1",
        "samples": [
            {"t": 1000, "encode": 50.0, "decode": 200.0},
            {"t": 1005, "encode": 60.0, "decode": 220.0},
        ],
    });
    // A live tick layered on top (this is what the topic carries).
    let metrics = serde_json::json!({
        "instances": [
            {
                "instance_id": "i1",
                "launch_profile_id": "p1",
                "decode_tokens_per_second": 240.0,
                "encode_tokens_per_second": 70.0,
                "active_requests": 1,
                "memory_actual_bytes": 1,
                "memory_by_device": [],
                "memory_estimate_bytes": 1,
                "memory_estimate_by_device": [],
            },
        ],
    });

    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("graph-input.json");
    fs::write(
        &input,
        serde_json::to_string(&serde_json::json!({ "backlog": backlog, "metrics": metrics }))
            .unwrap(),
    )
    .unwrap();
    let driver = write_driver(tmp.path());
    let out = Command::new("node")
        .arg(&driver)
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node driver failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rendered = String::from_utf8_lossy(&out.stdout);

    assert!(
        rendered.contains("live-profile"),
        "graph card is labeled by Launch Profile name:\n{rendered}"
    );
    assert!(
        rendered.contains("graph-line enc") && rendered.contains("graph-line dec"),
        "both encode and decode lines render:\n{rendered}"
    );
    assert!(
        rendered.contains("enc/s") && rendered.contains("dec/s"),
        "current values are shown as text:\n{rendered}"
    );
    assert!(
        rendered.contains("med") && rendered.contains("enc/s") && rendered.contains("dec/s"),
        "median values are shown as text:\n{rendered}"
    );

    svc.stop().await;
}
