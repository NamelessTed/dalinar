// The Dashboard's Instances scope filter (ticket ui-polish/01): every live
// Instance plus at most the single most-recently-stopped Instance, globally
// across all Launch Profiles. Crashed/failed Instances never appear — they
// stay on the Instances page. Pure function over the "instances" topic
// payload, so it is unit-testable without a DOM.

import { isActive } from "../instances/shared.js";

export function dashboardInstances(list) {
  const instances = Array.isArray(list) ? list : list?.instances ?? [];
  const active = instances.filter((i) => isActive(i));
  const stopped = instances
    .filter((i) => i?.state === "stopped")
    .sort((a, b) => (b.ended_at ?? 0) - (a.ended_at ?? 0))
    .slice(0, 1);
  return [...active, ...stopped];
}
