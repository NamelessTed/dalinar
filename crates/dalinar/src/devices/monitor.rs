//! Background task: re-read the Device Probe and push changes to the
//! `host` topic of the event bus.

use tokio::time::MissedTickBehavior;

use super::HOST_TOPIC;
use super::view::HostView;
use crate::state::AppState;

pub async fn run(state: AppState) {
    let mut tick = tokio::time::interval(state.config.device_poll_interval);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut failing = false;
    loop {
        tick.tick().await;
        let probe = state.device_probe.clone();
        match tokio::task::spawn_blocking(move || probe.snapshot()).await {
            Ok(Ok(snapshot)) => {
                failing = false;
                state
                    .events
                    .set_state(HOST_TOPIC, &HostView::from(&snapshot));
            }
            Ok(Err(e)) => {
                if !failing {
                    tracing::warn!("{e}");
                }
                failing = true;
            }
            Err(e) => tracing::error!("device probe task panicked: {e}"),
        }
    }
}
