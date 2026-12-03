//! Event bus feeding the streaming channel (`GET /api/events`, SSE).
//!
//! Modules publish JSON payloads under a topic. A *state* topic keeps its
//! latest value, which every new subscriber receives first (so the UI never
//! has to poll for an initial value). A plain event is fire-and-forget.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use futures_util::{Stream, StreamExt, stream};
use serde::Serialize;
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;

/// Topic carrying the notice that a lagging subscriber missed one-off
/// events (see [`EventBus::stream`]).
pub const EVENT_LOSS_TOPIC: &str = "event_loss";

#[derive(Debug, Clone)]
pub struct Event {
    pub topic: String,
    /// JSON-encoded payload.
    pub data: String,
    /// Monotonically increasing across every event this bus has ever
    /// produced (state and one-off alike), so a client can detect when a
    /// resent retained value is older or newer than one it already applied.
    pub generation: u64,
}

#[derive(Clone)]
pub struct EventBus {
    inner: Arc<Inner>,
}

struct Inner {
    tx: broadcast::Sender<Arc<Event>>,
    retained: RwLock<BTreeMap<String, Arc<Event>>>,
    next_generation: AtomicU64,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self {
            inner: Arc::new(Inner {
                tx,
                retained: RwLock::new(BTreeMap::new()),
                next_generation: AtomicU64::new(0),
            }),
        }
    }

    /// Next value in the bus-wide monotonic generation sequence.
    fn next_generation(&self) -> u64 {
        self.inner.next_generation.fetch_add(1, Ordering::Relaxed)
    }

    /// Publish the new value of a state topic. Unchanged values are not
    /// re-sent. Returns whether anything was published.
    pub fn set_state<T: Serialize>(&self, topic: &str, value: &T) -> bool {
        let data = serde_json::to_string(value).expect("event payload serializes");
        let mut retained = self.inner.retained.write().unwrap();
        if retained.get(topic).is_some_and(|e| e.data == data) {
            return false;
        }
        let event = Arc::new(Event {
            topic: topic.to_owned(),
            data,
            generation: self.next_generation(),
        });
        retained.insert(topic.to_owned(), event.clone());
        let _ = self.inner.tx.send(event);
        true
    }

    /// Publish a one-off event (not replayed to later subscribers).
    pub fn publish<T: Serialize>(&self, topic: &str, value: &T) {
        let data = serde_json::to_string(value).expect("event payload serializes");
        let _ = self.inner.tx.send(Arc::new(Event {
            topic: topic.to_owned(),
            data,
            generation: self.next_generation(),
        }));
    }

    /// Current retained states plus a receiver for everything after them.
    pub fn subscribe(&self) -> (Vec<Arc<Event>>, broadcast::Receiver<Arc<Event>>) {
        // Holding the read lock while subscribing means no state change can
        // slip between the snapshot and the receiver.
        let retained = self.inner.retained.read().unwrap();
        let rx = self.inner.tx.subscribe();
        (retained.values().cloned().collect(), rx)
    }

    /// Current retained states, used to heal a subscriber that lagged.
    fn retained(&self) -> Vec<Arc<Event>> {
        self.inner
            .retained
            .read()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }

    /// Everything a streaming client needs: the retained states, then live
    /// events. A client that falls more than the channel's capacity behind
    /// gets the current retained states again instead of the events it
    /// missed. Skipping alone isn't safe: a state topic that has stopped
    /// changing (a finished download) would never be re-sent, and the client
    /// would wait on a stale value forever. Missed one-off events are
    /// genuinely lost (the broadcast channel already dropped them), but the
    /// client is told so explicitly via an [`EVENT_LOSS_TOPIC`] notice ahead
    /// of the resent retained state, rather than left to guess.
    pub fn stream(&self) -> impl Stream<Item = Arc<Event>> + Send + 'static + use<> {
        let (retained, rx) = self.subscribe();
        let bus = self.clone();
        let live = BroadcastStream::new(rx).flat_map(move |r| match r {
            Ok(e) => stream::iter(vec![e]),
            Err(BroadcastStreamRecvError::Lagged(missed)) => {
                tracing::debug!("event stream lagged by {missed}; re-sending retained state");
                let loss = Arc::new(Event {
                    topic: EVENT_LOSS_TOPIC.to_owned(),
                    data: serde_json::to_string(&serde_json::json!({ "missed": missed }))
                        .expect("event-loss payload serializes"),
                    generation: bus.next_generation(),
                });
                let mut resend = vec![loss];
                resend.extend(bus.retained());
                stream::iter(resend)
            }
        });
        stream::iter(retained).chain(live)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn generations_are_monotonic_across_state_and_one_off_events() {
        let bus = EventBus::new();
        let mut s = Box::pin(bus.stream());
        bus.set_state("downloads", &"queued");
        bus.publish("noise", &1);
        bus.set_state("downloads", &"completed");

        let mut last = None;
        for _ in 0..3 {
            let e = tokio::time::timeout(std::time::Duration::from_millis(200), s.next())
                .await
                .expect("event")
                .expect("stream item");
            if let Some(prev) = last {
                assert!(
                    e.generation > prev,
                    "generation must strictly increase: {prev} -> {}",
                    e.generation
                );
            }
            last = Some(e.generation);
        }
    }

    #[tokio::test]
    async fn a_lagging_stream_is_told_it_missed_one_off_events() {
        let bus = EventBus::new();
        let mut s = Box::pin(bus.stream());
        // Overrun the channel with one-off events only (no state topic),
        // so the lagging subscriber's only signal is the loss notice.
        for i in 0..1100 {
            bus.publish("noise", &i);
        }
        let mut loss = None;
        while let Ok(Some(e)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), s.next()).await
        {
            if e.topic == EVENT_LOSS_TOPIC {
                loss = Some(e);
                break;
            }
        }
        let loss = loss.expect("a lagging subscriber is told it missed one-off events");
        let payload: serde_json::Value = serde_json::from_str(&loss.data).unwrap();
        assert!(
            payload["missed"].as_u64().unwrap() > 0,
            "loss notice should report how many events were skipped: {payload:?}"
        );
    }

    #[tokio::test]
    async fn a_lagging_stream_still_sees_a_state_topics_final_value() {
        let bus = EventBus::new();
        let mut s = Box::pin(bus.stream());
        // Overrun the channel while nobody reads, then settle a state topic
        // on a final value that never changes again.
        for i in 0..1100 {
            bus.publish("noise", &i);
        }
        bus.set_state("downloads", &"completed");
        for i in 0..1100 {
            bus.publish("noise", &i);
        }
        let mut seen = false;
        while let Ok(Some(e)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), s.next()).await
        {
            if e.topic == "downloads" && e.data == "\"completed\"" {
                seen = true;
                break;
            }
        }
        assert!(seen, "the final `downloads` state was lost to lag");
    }
}
