//! Background task: scrape each active Instance and push the row set to the
//! `instance_metrics` topic (18). Ticker pattern as in `devices/monitor.rs`;
//! `set_state` dedupes, so an unchanged view never wakes the dashboard.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use tokio::time::MissedTickBehavior;

use super::{INSTANCE_METRICS_TOPIC, InstanceMetrics, MetricsView};
use crate::instances::INSTANCE_LABEL;
use crate::state::AppState;

/// How long to wait for one Engine's metrics endpoint.
const SCRAPE_TIMEOUT: Duration = Duration::from_millis(1500);

pub async fn run(state: AppState) {
    let mut tick = tokio::time::interval(state.config.metrics_poll_interval);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let http = reqwest::Client::new();
    let mut counters = Counters::new();
    let mut estimates = Estimates::new();
    loop {
        tick.tick().await;
        let view = collect(&state, &http, &mut counters, &mut estimates).await;
        // Keep each Instance's rolling throughput history in step with the
        // live row (ui-polish-07).
        for row in &view.instances {
            state.instances.record_metrics(
                &row.instance_id,
                row.encode_tokens_per_second,
                row.decode_tokens_per_second,
            );
        }
        state.monitoring.set(view.clone());
        state.events.set_state(INSTANCE_METRICS_TOPIC, &view);
    }
}

/// The last reading of each Instance's token counter, to turn the next one
/// into a rate (SPEC-B-7).
type Counters = HashMap<String, (f64, Instant)>;

/// Each Instance's Footprint Estimate per Device, made the first time it is
/// seen active (it is starting): later Profile edits don't move it, and the
/// Library isn't read again every tick (SPEC-B-12).
type Estimates = HashMap<String, Option<BTreeMap<String, u64>>>;

async fn collect(
    state: &AppState,
    http: &reqwest::Client,
    counters: &mut Counters,
    estimates: &mut Estimates,
) -> MetricsView {
    let active: Vec<String> = state
        .instances
        .view()
        .instances
        .iter()
        .filter(|i| i.state.is_active())
        .map(|i| i.id.clone())
        .collect();
    counters.retain(|id, _| active.contains(id));
    estimates.retain(|id, _| active.contains(id));
    let mut instances = Vec::new();
    for inst in state
        .instances
        .view()
        .instances
        .iter()
        .filter(|i| i.state.is_active())
    {
        let mut row = InstanceMetrics {
            instance_id: inst.id.clone(),
            launch_profile_id: inst.launch_profile_id.clone(),
            decode_tokens_per_second: None,
            encode_tokens_per_second: None,
            active_requests: None,
            memory_actual_bytes: None,
            memory_by_device: BTreeMap::new(),
            memory_estimate_bytes: None,
            memory_estimate_by_device: BTreeMap::new(),
        };
        // The Footprint Estimate (09), once per Instance. Blocking: it reads
        // the Library and the Model's header from disk (STD-3).
        // (Retried while there is none, e.g. the Library was busy.)
        if !matches!(estimates.get(&inst.id), Some(Some(_))) {
            let (estimator, id) = (state.estimates.clone(), inst.launch_profile_id.clone());
            let made = tokio::task::spawn_blocking(move || estimator.per_device(&id))
                .await
                .ok()
                .flatten();
            estimates.insert(inst.id.clone(), made);
        }
        if let Some(Some(by_device)) = estimates.get(&inst.id) {
            row.memory_estimate_bytes = Some(by_device.values().sum());
            row.memory_estimate_by_device = by_device.clone();
        }

        // What the Engine itself reports — only where its Manifest says it
        // does, at the endpoint and under the metric names it declares.
        if let Some(decl) = state
            .catalog
            .manifest(&inst.engine_id)
            .and_then(|m| m.launch.metrics.as_ref())
            && let Some(text) = scrape(
                http,
                inst.address.as_deref(),
                state.instances.engine_key(&inst.id).as_deref(),
                &decl.path,
            )
            .await
        {
            if let Some(name) = decl.encode_tokens_per_second.as_deref() {
                row.encode_tokens_per_second = prometheus_gauge(&text, name);
            }
            if let Some(name) = decl.tokens_per_second.as_deref() {
                row.decode_tokens_per_second = prometheus_gauge(&text, name);
            } else if let Some(name) = decl.generated_tokens_counter.as_deref()
                && let Some(now) = prometheus_gauge(&text, name)
            {
                // A rate needs two readings; a counter that went down
                // (the Engine restarted) starts over.
                let at = Instant::now();
                if let Some((before, then)) = counters.insert(inst.id.clone(), (now, at)) {
                    let secs = at.duration_since(then).as_secs_f64();
                    if now >= before && secs > 0.0 {
                        row.decode_tokens_per_second = Some((now - before) / secs);
                    }
                }
            }
            if let Some(name) = decl.active_requests.as_deref() {
                row.active_requests =
                    prometheus_gauge(&text, name).map(|v| v.max(0.0).round() as u64);
            }
        }

        // What the Instance really holds: its container's Host processes,
        // asked of the Device Probe. No container (yet) → nothing to say.
        let containers = state
            .container_runtime
            .containers_labelled(INSTANCE_LABEL, &inst.id)
            .await
            .unwrap_or_default();
        if !containers.is_empty() {
            let mut pids = Vec::new();
            for cid in containers {
                pids.extend(
                    state
                        .container_runtime
                        .container_pids(&cid)
                        .await
                        .unwrap_or_default(),
                );
            }
            let probe = state.device_probe.clone();
            let memory = tokio::task::spawn_blocking(move || probe.memory_used_by(&pids))
                .await
                .unwrap_or_default();
            row.memory_actual_bytes = memory.vram_total_bytes;
            row.memory_by_device = memory.vram_by_device;
        }

        instances.push(row);
    }
    MetricsView { instances }
}

/// The Engine's metrics text, or `None` if it is unreachable, not ready or
/// not answering — an Instance that is only starting has no port yet.
async fn scrape(
    http: &reqwest::Client,
    address: Option<&str>,
    key: Option<&str>,
    path: &str,
) -> Option<String> {
    let address = address?;
    let mut req = http.get(format!("{address}{path}")).timeout(SCRAPE_TIMEOUT);
    if let Some(k) = key {
        req = req.bearer_auth(k);
    }
    let resp = req.send().await.ok()?.error_for_status().ok()?;
    resp.text().await.ok()
}

/// One gauge from Prometheus text exposition: the first bare
/// `name value` or `name{labels…} value` line.
pub(crate) fn prometheus_gauge(text: &str, name: &str) -> Option<f64> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let Some(series) = fields.next() else {
            continue;
        };
        if series.split('{').next() != Some(name) {
            continue;
        }
        if let Some(value) = fields.next().and_then(|v| v.parse::<f64>().ok()) {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::prometheus_gauge;

    const SAMPLE: &str = "\
# HELP llamacpp:predicted_tokens_seconds Predicted tokens per second
# TYPE llamacpp:predicted_tokens_seconds gauge
llamacpp:predicted_tokens_seconds 41.2
llamacpp:requests_processing{model=\"tiny@fake\"} 2
llamacpp:n_tokens_max 0
";

    #[test]
    fn reads_a_bare_gauge() {
        assert_eq!(
            prometheus_gauge(SAMPLE, "llamacpp:predicted_tokens_seconds"),
            Some(41.2)
        );
    }

    #[test]
    fn reads_a_gauge_with_labels() {
        assert_eq!(
            prometheus_gauge(SAMPLE, "llamacpp:requests_processing"),
            Some(2.0)
        );
    }

    #[test]
    fn an_absent_gauge_or_a_prefixed_name_is_none_not_zero() {
        assert_eq!(prometheus_gauge(SAMPLE, "llamacpp:requests_deferred"), None);
        assert_eq!(prometheus_gauge(SAMPLE, "llamacpp:n_tokens"), None);
    }
}
