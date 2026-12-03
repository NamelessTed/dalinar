// Dashboard: Device cards (+ Host RAM) and the live Instances table. Each
// section is its own module in js/dashboard/, driven entirely by pushed
// topics — nothing here is polled.

import { h, useStyles } from "../lib/dom.js";
import { mountDevices } from "../dashboard/devices.js";
import { mountInstances } from "../dashboard/instances.js";
import { mountGraph } from "../dashboard/graph.js";

export function mount(root, ctx) {
  useStyles("/css/pages/dashboard.css");
  const devices = h("section", { "aria-labelledby": "devices-h" });
  const instances = h("section", { "aria-labelledby": "dash-instances-h" });
  const throughput = h("section", { "aria-labelledby": "dash-throughput-h" });
  root.append(devices, instances, throughput);
  const cleanups = [mountDevices(devices, ctx), mountInstances(instances, ctx), mountGraph(throughput, ctx)];
  return () => cleanups.forEach((c) => c?.());
}
