//! Per-Instance throughput history: a bounded ring of encode/decode
//! tokens-per-second samples, kept at the same point `monitoring::task`
//! pushes the live `instance_metrics` row, and read back by the Dashboard's
//! per-Instance graph. Dropped with the Instance (dismiss).

use std::collections::VecDeque;

use serde::Serialize;

/// One reading of an Instance's throughput. `t` is unix seconds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MetricSample {
    /// Unix seconds.
    pub t: u64,
    /// Prompt-processing (encode) tokens per second, right now.
    pub encode: Option<f64>,
    /// Generation (decode) tokens per second, right now.
    pub decode: Option<f64>,
}

/// `GET /api/instances/{id}/metrics-history` replies with this.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MetricsHistoryView {
    pub instance_id: String,
    /// Oldest first.
    pub samples: Vec<MetricSample>,
}

/// A bounded ring of [`MetricSample`]s, modeled on `LogBuffer`'s
/// `VecDeque` pattern. When full, the oldest sample is dropped.
#[derive(Default)]
pub struct MetricsHistory {
    samples: VecDeque<MetricSample>,
    capacity: usize,
}

impl MetricsHistory {
    /// Hold at most `capacity` samples (sized from `metrics_poll_interval`
    /// to cover ~10 minutes).
    pub fn new(capacity: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(capacity.min(1024)),
            capacity: capacity.max(1),
        }
    }

    /// Append a sample; the oldest is dropped when the ring is full.
    pub fn push(&mut self, sample: MetricSample) {
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    pub fn samples(&self) -> Vec<MetricSample> {
        self.samples.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(t: u64) -> MetricSample {
        MetricSample {
            t,
            encode: Some(t as f64),
            decode: Some(t as f64 * 2.0),
        }
    }

    #[test]
    fn drops_the_oldest_when_full() {
        let mut h = MetricsHistory::new(3);
        for t in 1..=5 {
            h.push(sample(t));
        }
        let kept: Vec<u64> = h.samples().iter().map(|s| s.t).collect();
        assert_eq!(kept, vec![3, 4, 5]);
    }

    #[test]
    fn keeps_samples_in_order() {
        let mut h = MetricsHistory::new(10);
        for t in 1..=5 {
            h.push(sample(t));
        }
        let kept: Vec<u64> = h.samples().iter().map(|s| s.t).collect();
        assert_eq!(kept, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_zero_capacity_ring_is_never_empty_but_capped_at_one() {
        let mut h = MetricsHistory::new(0);
        h.push(sample(1));
        h.push(sample(2));
        let kept: Vec<u64> = h.samples().iter().map(|s| s.t).collect();
        assert_eq!(kept, vec![2]);
    }
}
