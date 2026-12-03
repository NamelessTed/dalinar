//! The JSON shape of Instances, shared by `GET /api/instances` and the
//! `instances` topic, plus the log and test-prompt replies.

use serde::Serialize;

use crate::containers::LogSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceState {
    /// The container is starting and the Engine is loading; not yet usable.
    Starting,
    /// The Engine passed its manifest's health check.
    Ready,
    Stopping,
    Stopped,
    /// It ended without being asked to (or never got going); see `error`.
    /// Final for Instances whose Launch Profile isn't autostart.
    Crashed,
    /// An autostart Instance crashed (see `error`) and starts again after
    /// `restart_delay_ms`.
    Restarting,
    /// An autostart Instance crashed again after its last automatic
    /// restart; `error` is the last crash. Final.
    Failed,
}

impl InstanceState {
    /// Starting, ready, stopping or restarting: the Instance holds (or is
    /// about to take back) its Devices, and its Profile can't start again.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Ready | Self::Stopping | Self::Restarting
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstancesView {
    /// Oldest first; at most one ACTIVE slot per Launch Profile — stopped/crashed/failed slots persist.
    pub instances: Vec<InstanceView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstanceView {
    pub id: String,
    pub launch_profile_id: String,
    /// The Launch Profile's name when it started (the Gateway model id).
    pub name: String,
    pub engine_id: String,
    pub build_id: String,
    /// The Build version it runs (kept until restarted, ticket 15).
    pub build_version: String,
    pub model_id: String,
    /// The Drafter Model it loaded for its Speculative Method, if any: in
    /// use like the Model (SPEC-B-4).
    pub drafter_model_id: Option<String>,
    /// Device ids, Primary Device first.
    pub devices: Vec<String>,
    /// With several Devices: the Split Mode and the split in percent the
    /// Engine was started with (Devices in order).
    pub split_mode: Option<String>,
    pub split_percentages: Vec<u32>,
    /// The context length the Engine was started with (the Launch
    /// Profile's then; an edit applies from the next start).
    pub context_length: u64,
    pub state: InstanceState,
    /// The Instance's own port on `127.0.0.1` (bypasses the Gateway).
    pub port: Option<u16>,
    /// `http://127.0.0.1:<port>`.
    pub address: Option<String>,
    /// Unix seconds.
    pub started_at: u64,
    pub ready_at: Option<u64>,
    pub ended_at: Option<u64>,
    /// How the container ended, once it has.
    pub exit: Option<ExitView>,
    /// Why it crashed (while `crashed`, `restarting` or `failed`: the
    /// latest crash).
    pub error: Option<InstanceFailure>,
    /// Whether the restart policy applies: the Launch Profile is autostart
    /// (as of its latest crash).
    pub autostart: bool,
    /// Automatic restarts so far (counted again from 0 once it has served
    /// for a while; see `ServiceConfig::instance_stable_after`).
    pub restarts: u32,
    /// Automatic restarts allowed before it's `failed`.
    pub max_restarts: u32,
    /// While `restarting`: how long it waits before starting again.
    pub restart_delay_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ExitView {
    pub code: i32,
    pub oom_killed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceFailure {
    /// `container_start_failed`, `exited`, `out_of_memory` (system RAM:
    /// the OOM killer), `out_of_vram` (the Engine logged a Device memory
    /// allocation failure), `health_check_timeout`, `container_lost`.
    pub code: String,
    pub message: String,
    /// The Engine's last log lines.
    pub log_tail: Vec<String>,
}

/// One log line with its position in the Instance's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    /// 1, 2, 3, ... per Instance; lets clients merge the backlog
    /// (`GET .../log`) with live lines (`instance_log` topic).
    pub seq: u64,
    pub source: LogSource,
    pub text: String,
}

/// `GET /api/instances/{id}/log` and each `instance_log` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogView {
    pub instance_id: String,
    pub lines: Vec<LogEntry>,
}

/// The outcome of a test prompt: sent, and answered or not.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TestPromptReply {
    pub instance_id: String,
    pub prompt: String,
    pub ok: bool,
    /// The Engine's answer text.
    pub reply: Option<String>,
    /// Why there's no answer.
    pub error: Option<TestPromptError>,
    pub elapsed_ms: u64,
    pub completion_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestPromptError {
    /// `engine_error` (it answered with an error), `bad_reply`,
    /// `unreachable`, `timeout`.
    pub code: String,
    pub message: String,
}
