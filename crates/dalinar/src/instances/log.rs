//! An Instance's captured log: the last [`KEEP_LINES`] lines, numbered.

use std::collections::VecDeque;

use super::view::LogEntry;
use crate::containers::LogLine;

/// Lines kept per Instance (older ones are dropped).
pub const KEEP_LINES: usize = 5000;

#[derive(Default)]
pub struct LogBuffer {
    lines: VecDeque<LogEntry>,
    last_seq: u64,
}

impl LogBuffer {
    /// Append a line and return it numbered.
    pub fn push(&mut self, line: LogLine) -> LogEntry {
        self.last_seq += 1;
        let entry = LogEntry {
            seq: self.last_seq,
            source: line.source,
            text: line.text,
        };
        if self.lines.len() == KEEP_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(entry.clone());
        entry
    }

    pub fn entries(&self) -> Vec<LogEntry> {
        self.lines.iter().cloned().collect()
    }

    /// The text of the last `n` lines.
    pub fn tail(&self, n: usize) -> Vec<String> {
        let skip = self.lines.len().saturating_sub(n);
        self.lines
            .iter()
            .skip(skip)
            .map(|e| e.text.clone())
            .collect()
    }
}
