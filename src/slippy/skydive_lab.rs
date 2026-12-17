//! Local loopback HTTP client and non-blocking worker for Labs › Skydive Lab
//! (`labs.skydive_lab`, `Audience::Dev`, macOS).
//!
//! Connects strictly to a local loopback origin (`SLIPPY_SKYDIVE_LAB_ORIGIN`,
//! defaulting to `http://127.0.0.1:8794`) via `crate::net::loopback_agent`.
//! Never moves the OS cursor, injects OS input, or touches remote hosts.

use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::{Host, Url};

pub(crate) const DEFAULT_ORIGIN: &str = "http://127.0.0.1:8794";
pub(crate) const ORIGIN_ENV: &str = "SLIPPY_SKYDIVE_LAB_ORIGIN";
const MAX_RESPONSE_BYTES: u64 = 12 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(3);

type ActiveHandleSlot = Option<(u64, Arc<WorkerShared>)>;

static VOICE_CAPTURE_ACTIVE: AtomicBool = AtomicBool::new(false);
static NEXT_WORKER_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_HANDLE: LazyLock<Mutex<ActiveHandleSlot>> = LazyLock::new(|| Mutex::new(None));

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct CursorPoint {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct OverlayBox {
    #[serde(default)]
    pub top: f64,
    #[serde(default)]
    pub bottom: f64,
    #[serde(default)]
    pub left: f64,
    #[serde(default)]
    pub right: f64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ElementBounds {
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub width: f32,
    #[serde(default)]
    pub height: f32,
}

impl ElementBounds {
    pub fn to_overlay_box(self) -> OverlayBox {
        OverlayBox {
            left: f64::from(self.x),
            top: f64::from(self.y),
            right: f64::from(self.x + self.width),
            bottom: f64::from(self.y + self.height),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct PendingConfirm {
    #[serde(default)]
    pub action_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct StepTimings {
    #[serde(default)]
    pub capture_ms: f64,
    #[serde(default)]
    pub diff_ms: f64,
    #[serde(default)]
    pub asr_ms: f64,
    #[serde(default)]
    pub decision_ms: f64,
    #[serde(default)]
    pub exec_ms: f64,
    #[serde(default)]
    pub total_ms: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct SimElement {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub bounds: Option<ElementBounds>,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub irreversible: bool,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[allow(dead_code)]
impl SimElement {
    pub fn display_label(&self) -> &str {
        if !self.label.is_empty() {
            &self.label
        } else if let Some(text) = self.text.as_deref().filter(|t| !t.is_empty()) {
            text
        } else {
            &self.id
        }
    }

    pub fn display_role(&self) -> &str {
        if !self.role.is_empty() {
            &self.role
        } else if !self.kind.is_empty() {
            &self.kind
        } else {
            "element"
        }
    }
}

fn default_mode() -> String {
    "sim".to_owned()
}

fn de_default_on_null<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn de_mode<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?.unwrap_or_default();
    if raw.trim().is_empty() {
        Ok(default_mode())
    } else {
        Ok(raw)
    }
}

fn de_string_or_number<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Option::<serde_json::Value>::deserialize(deserializer)? {
        Some(serde_json::Value::String(s)) => Ok(s),
        Some(serde_json::Value::Number(n)) => Ok(n.to_string()),
        _ => Ok(String::new()),
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ActionTraceItem {
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub id: String,
    #[serde(default, deserialize_with = "de_string_or_number")]
    pub timestamp: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub mode: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub step: u64,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub app: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub goal: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub strategy: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub action_kind: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub target_label: String,
    #[serde(default)]
    pub overlay_box: Option<OverlayBox>,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub confidence: f32,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub irreversible: bool,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub executed: bool,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub read_only: bool,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub decision_ms: f64,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub total_ms: f64,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct WorkflowOption {
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub id: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub title: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub goal: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub mode: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SkydiveLabSnapshot {
    #[serde(default = "default_mode", deserialize_with = "de_mode")]
    pub mode: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub available_modes: Vec<String>,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub running: bool,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub read_only: bool,
    #[serde(default)]
    pub browser_url: Option<String>,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub action_trace: Vec<ActionTraceItem>,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub workflows: Vec<WorkflowOption>,
    #[serde(default)]
    pub scenario_id: String,
    #[serde(default)]
    pub scenario_title: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub strategy: String,
    #[serde(default)]
    pub resolution: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub active_app: Option<String>,
    #[serde(default)]
    pub frame_gen: u64,
    #[serde(default)]
    pub preemption_epoch: u64,
    #[serde(default)]
    pub speech_epoch: u64,
    #[serde(default)]
    pub cursor: CursorPoint,
    #[serde(default)]
    pub overlay_box: Option<OverlayBox>,
    #[serde(default)]
    pub pending_confirm: Option<PendingConfirm>,
    #[serde(default)]
    pub live_transcript: String,
    #[serde(default)]
    pub last_timings: Option<StepTimings>,
    #[serde(default)]
    pub elements: Vec<SimElement>,
    #[serde(default)]
    pub step_count: u64,
    #[serde(default)]
    pub goal_met: bool,
    #[serde(default)]
    pub frame_png_base64: Option<String>,
}

impl Default for SkydiveLabSnapshot {
    fn default() -> Self {
        Self {
            mode: default_mode(),
            available_modes: Vec::new(),
            running: false,
            read_only: false,
            browser_url: None,
            action_trace: Vec::new(),
            workflows: Vec::new(),
            scenario_id: String::new(),
            scenario_title: String::new(),
            goal: String::new(),
            strategy: String::new(),
            resolution: String::new(),
            status: String::new(),
            active_app: None,
            frame_gen: 0,
            preemption_epoch: 0,
            speech_epoch: 0,
            cursor: CursorPoint::default(),
            overlay_box: None,
            pending_confirm: None,
            live_transcript: String::new(),
            last_timings: None,
            elements: Vec::new(),
            step_count: 0,
            goal_met: false,
            frame_png_base64: None,
        }
    }
}

impl SkydiveLabSnapshot {
    pub fn effective_mode(&self) -> &str {
        match self.mode.as_str() {
            "browser" => "browser",
            "macos-watch" => "macos-watch",
            _ => "sim",
        }
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only || self.effective_mode() == "macos-watch"
    }
}

#[derive(Deserialize)]
struct StepEnvelope {
    #[serde(default)]
    status: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
struct WrappedResponse {
    state: SkydiveLabSnapshot,
    #[serde(default)]
    step: Option<StepEnvelope>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResponsePayload {
    pub snapshot: SkydiveLabSnapshot,
    pub step_notice: Option<String>,
}

/// Parses either a direct `SkydiveLabSnapshot` or `{ "state": ..., "step": ... }`
/// envelope, extracting `step.reason` when `step.status` is `"error"` or `"skipped"`.
pub(crate) fn parse_response(body: &str) -> Result<ResponsePayload, String> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body)
        && value.get("state").is_some_and(serde_json::Value::is_object)
    {
        let wrapped = serde_json::from_value::<WrappedResponse>(value)
            .map_err(|error| format!("Invalid Skydive Lab state payload: {error}"))?;
        let step_notice = wrapped.step.and_then(|step| {
            let status = step.status.as_str();
            if matches!(status, "error" | "skipped") {
                Some(
                    step.reason
                        .filter(|r| !r.trim().is_empty())
                        .unwrap_or_else(|| format!("Step {status}")),
                )
            } else {
                None
            }
        });
        return Ok(ResponsePayload {
            snapshot: wrapped.state,
            step_notice,
        });
    }
    let snapshot = serde_json::from_str::<SkydiveLabSnapshot>(body)
        .map_err(|error| format!("Invalid Skydive Lab state payload: {error}"))?;
    Ok(ResponsePayload {
        snapshot,
        step_notice: None,
    })
}

/// Parses either a direct `SkydiveLabSnapshot` or `{ "state": ... }` wrapper.
#[cfg(test)]
pub(crate) fn parse_snapshot(body: &str) -> Result<SkydiveLabSnapshot, String> {
    parse_response(body).map(|payload| payload.snapshot)
}

/// Validates that `raw` is a clean loopback `http://` or `https://` origin.
pub(crate) fn validate_loopback_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = Url::parse(trimmed)
        .map_err(|_| "Skydive Lab origin must be a valid loopback URL".to_owned())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Skydive Lab origin must use http or https".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Skydive Lab origin must not include credentials".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Skydive Lab origin must not include a query or fragment".to_owned());
    }
    if !matches!(url.path(), "" | "/") {
        return Err("Skydive Lab origin must not include a path".to_owned());
    }
    let is_loopback = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    if !is_loopback {
        return Err(format!(
            "Skydive Lab refuses non-loopback origin ({})",
            crate::net::NOT_LOOPBACK
        ));
    }
    Ok(trimmed.to_owned())
}

/// Reads `SLIPPY_SKYDIVE_LAB_ORIGIN` or falls back to `http://127.0.0.1:8794`.
pub(crate) fn configured_origin() -> Result<String, String> {
    let raw = std::env::var(ORIGIN_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_ORIGIN.to_owned());
    validate_loopback_origin(&raw)
}

#[derive(Clone)]
pub(crate) struct Client {
    origin: String,
    agent: ureq::Agent,
}

impl Client {
    pub(crate) fn new(origin: &str) -> Result<Self, String> {
        Self::with_timeout(origin, REQUEST_TIMEOUT)
    }

    pub(crate) fn with_timeout(origin: &str, timeout: Duration) -> Result<Self, String> {
        let origin = validate_loopback_origin(origin)?;
        let agent = crate::net::loopback_agent(|config| {
            config
                .timeout_connect(Some(CONNECT_TIMEOUT))
                .timeout_global(Some(timeout))
                .max_redirects(0)
                .http_status_as_error(false)
        });
        Ok(Self { origin, agent })
    }

    pub(crate) fn from_env() -> Result<Self, String> {
        Self::new(&configured_origin()?)
    }

    pub(crate) fn interrupt_from_env() -> Result<Self, String> {
        Self::with_timeout(&configured_origin()?, INTERRUPT_TIMEOUT)
    }

    #[cfg(test)]
    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.origin, path)
    }

    fn read_response(
        response: ureq::http::Response<ureq::Body>,
    ) -> Result<ResponsePayload, String> {
        let status = response.status().as_u16();
        let mut body = String::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_RESPONSE_BYTES)
            .read_to_string(&mut body)
            .map_err(|error| format!("Couldn't read Skydive Lab response: {error}"))?;
        if !(200..300).contains(&status) {
            let detail = body.trim();
            return if detail.is_empty() {
                Err(format!("Skydive Lab answered HTTP {status}"))
            } else {
                Err(format!("Skydive Lab answered HTTP {status}: {detail}"))
            };
        }
        parse_response(&body)
    }

    fn get_response(&self, path: &str) -> Result<ResponsePayload, String> {
        let response = self
            .agent
            .get(&self.url(path))
            .header("Accept", "application/json")
            .call()
            .map_err(|error| format!("Skydive Lab unavailable: {}", crate::net::reason(&error)))?;
        Self::read_response(response)
    }

    fn post_response<T: Serialize>(
        &self,
        path: &str,
        payload: &T,
    ) -> Result<ResponsePayload, String> {
        let body = serde_json::to_string(payload)
            .map_err(|error| format!("Couldn't encode Skydive Lab request: {error}"))?;
        let response = self
            .agent
            .post(&self.url(path))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .send(body.as_bytes())
            .map_err(|error| format!("Skydive Lab unavailable: {}", crate::net::reason(&error)))?;
        Self::read_response(response)
    }

    pub(crate) fn state(&self) -> Result<ResponsePayload, String> {
        self.get_response("/api/skydive-lab/state")
    }

    pub(crate) fn reset(
        &self,
        scenario_id: &str,
        strategy: &str,
        resolution: &str,
    ) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body<'a> {
            scenario_id: &'a str,
            strategy: &'a str,
            resolution: &'a str,
        }
        self.post_response(
            "/api/skydive-lab/reset",
            &Body {
                scenario_id,
                strategy,
                resolution,
            },
        )
    }

    pub(crate) fn step(&self) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body {}
        self.post_response("/api/skydive-lab/step", &Body {})
    }

    pub(crate) fn send_voice(
        &self,
        text: &str,
        is_final: bool,
        asr_latency_ms: f64,
    ) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body<'a> {
            text: &'a str,
            is_final: bool,
            asr_latency_ms: f64,
        }
        self.post_response(
            "/api/skydive-lab/voice",
            &Body {
                text,
                is_final,
                asr_latency_ms,
            },
        )
    }

    pub(crate) fn takeover(&self, reason: &str) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body<'a> {
            reason: &'a str,
        }
        self.post_response("/api/skydive-lab/takeover", &Body { reason })
    }

    pub(crate) fn resume(&self) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body {}
        self.post_response("/api/skydive-lab/resume", &Body {})
    }

    pub(crate) fn confirm(
        &self,
        action_id: &str,
        approved: bool,
    ) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body<'a> {
            action_id: &'a str,
            approved: bool,
        }
        self.post_response(
            "/api/skydive-lab/confirm",
            &Body {
                action_id,
                approved,
            },
        )
    }

    pub(crate) fn set_config(
        &self,
        strategy: &str,
        resolution: &str,
    ) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body<'a> {
            strategy: &'a str,
            resolution: &'a str,
        }
        self.post_response(
            "/api/skydive-lab/config",
            &Body {
                strategy,
                resolution,
            },
        )
    }

    pub(crate) fn run(&self, max_steps: u32) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body {
            max_steps: u32,
        }
        self.post_response("/api/skydive-lab/run", &Body { max_steps })
    }

    pub(crate) fn pause(&self) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body {}
        self.post_response("/api/skydive-lab/pause", &Body {})
    }

    pub(crate) fn set_mode(
        &self,
        mode: &str,
        workflow_id: Option<&str>,
        goal: Option<&str>,
    ) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body<'a> {
            mode: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            workflow_id: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            goal: Option<&'a str>,
        }
        self.post_response(
            "/api/skydive-lab/mode",
            &Body {
                mode,
                workflow_id,
                goal,
            },
        )
    }

    #[allow(dead_code)]
    pub(crate) fn set_goal(&self, goal: &str) -> Result<ResponsePayload, String> {
        #[derive(Serialize)]
        struct Body<'a> {
            goal: &'a str,
        }
        self.post_response("/api/skydive-lab/goal", &Body { goal })
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) enum Command {
    Refresh,
    Reset {
        scenario_id: String,
        strategy: String,
        resolution: String,
    },
    Step,
    Run {
        max_steps: u32,
    },
    Pause,
    SetMode {
        mode: String,
        workflow_id: Option<String>,
        goal: Option<String>,
    },
    #[allow(dead_code)]
    SetGoal {
        goal: String,
    },
    SendVoice {
        text: String,
        is_final: bool,
        asr_latency_ms: f64,
    },
    Takeover {
        reason: String,
    },
    Resume,
    Confirm {
        action_id: String,
        approved: bool,
    },
    SetConfig {
        strategy: String,
        resolution: String,
    },
    Shutdown,
}

impl Command {
    /// Commands that must bypass the serial worker queue immediately so Escape,
    /// Stop, Pause, and voice redirects preempt an in-flight `step`.
    fn is_interrupt(&self) -> bool {
        matches!(
            self,
            Self::Takeover { .. } | Self::SendVoice { .. } | Self::Pause
        )
    }

    /// Commands that supersede older in-flight responses (stale step/refresh
    /// responses from an earlier epoch are discarded).
    fn bumps_epoch(&self) -> bool {
        matches!(
            self,
            Self::Takeover { .. }
                | Self::SendVoice { .. }
                | Self::Pause
                | Self::Reset { .. }
                | Self::SetMode { .. }
        )
    }

    /// Only read-only polls and queued step/run requests may be skipped when
    /// an out-of-band interrupt advances the epoch; state-changing commands
    /// (`Reset`, `SetMode`, `SetConfig`, `SetGoal`, `Confirm`, `Resume`) must
    /// always execute once queued.
    fn skippable_when_stale(&self) -> bool {
        matches!(self, Self::Refresh | Self::Step | Self::Run { .. })
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct WorkerState {
    pub revision: u64,
    pub busy: bool,
    pub snapshot: Option<SkydiveLabSnapshot>,
    pub error: Option<String>,
}

#[derive(Default)]
struct WorkerInner {
    state: WorkerState,
    epoch: u64,
    next_seq: u64,
    last_published_seq: u64,
    in_flight: usize,
}

struct WorkerShared {
    origin_override: Option<String>,
    inner: Mutex<WorkerInner>,
    cancelled: AtomicBool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl WorkerShared {
    fn client(&self, interrupt: bool) -> Result<Client, String> {
        let timeout = if interrupt {
            INTERRUPT_TIMEOUT
        } else {
            REQUEST_TIMEOUT
        };
        match &self.origin_override {
            Some(origin) => Client::with_timeout(origin, timeout),
            None if interrupt => Client::interrupt_from_env(),
            None => Client::from_env(),
        }
    }

    fn begin_request(&self, bump_epoch: bool) -> (u64, u64) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if bump_epoch {
            guard.epoch = guard.epoch.saturating_add(1);
        }
        guard.next_seq = guard.next_seq.saturating_add(1);
        guard.in_flight = guard.in_flight.saturating_add(1);
        guard.state.busy = true;
        guard.state.revision = guard.state.revision.saturating_add(1);
        (guard.epoch, guard.next_seq)
    }

    fn is_stale(&self, req_epoch: u64, req_seq: u64) -> bool {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        req_epoch < guard.epoch || req_seq < guard.last_published_seq
    }

    /// Re-stamps a queued state-changing command right before it executes so
    /// its post-interrupt HTTP response is not discarded as stale, while still
    /// allowing any newer interrupt during execution to preempt it.
    fn refresh_ticket(&self) -> (u64, u64) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.next_seq = guard.next_seq.saturating_add(1);
        (guard.epoch, guard.next_seq)
    }

    /// Atomically decrements `in_flight`, enforces monotonic publication order
    /// across both `epoch` and `seq`, and publishes `busy = in_flight > 0` plus
    /// snapshot/error under one lock.
    fn apply_result(&self, req_epoch: u64, req_seq: u64, result: Result<ResponsePayload, String>) {
        let should_wake = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.in_flight = guard.in_flight.saturating_sub(1);
            if self.cancelled.load(Ordering::Acquire) {
                guard.state.busy = false;
                false
            } else {
                let stale = req_epoch < guard.epoch || req_seq < guard.last_published_seq;
                guard.state.busy = guard.in_flight > 0;
                guard.state.revision = guard.state.revision.saturating_add(1);
                if !stale {
                    guard.last_published_seq = req_seq;
                    match result {
                        Ok(payload) => {
                            guard.state.snapshot = Some(payload.snapshot);
                            guard.state.error = payload.step_notice;
                        }
                        Err(error) => {
                            guard.state.error = Some(error);
                        }
                    }
                }
                true
            }
        };
        if should_wake && let Some(wake) = &self.wake {
            wake();
        }
    }

    fn finish_cancelled(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.in_flight = guard.in_flight.saturating_sub(1);
        guard.state.busy = !self.cancelled.load(Ordering::Acquire) && guard.in_flight > 0;
    }

    fn dispatch_interrupt(self: &Arc<Self>, command: Command) {
        if self.cancelled.load(Ordering::Acquire) {
            return;
        }
        let (req_epoch, req_seq) = self.begin_request(true);
        let shared = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("hex-skydive-interrupt".into())
            .spawn(move || {
                if shared.cancelled.load(Ordering::Acquire) {
                    shared.finish_cancelled();
                    return;
                }
                let result = match shared.client(true) {
                    Ok(client) => execute(&client, command),
                    Err(error) => Err(error),
                };
                shared.apply_result(req_epoch, req_seq, result);
            });
    }
}

/// Non-blocking background worker for the Skydive Lab pane so the Rune UI
/// thread never stalls on loopback HTTP calls, while Escape / Take Over /
/// voice redirects execute out-of-band immediately.
pub(crate) struct BackgroundWorker {
    id: u64,
    tx: Sender<(u64, u64, Command)>,
    shared: Arc<WorkerShared>,
}

impl BackgroundWorker {
    pub(crate) fn start(wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self::start_with_origin(None, wake)
    }

    pub(crate) fn start_with_origin(
        origin_override: Option<String>,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let id = NEXT_WORKER_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel::<(u64, u64, Command)>();
        let shared = Arc::new(WorkerShared {
            origin_override,
            inner: Mutex::new(WorkerInner::default()),
            cancelled: AtomicBool::new(false),
            wake,
        });
        if let Ok(mut slot) = ACTIVE_HANDLE.lock() {
            *slot = Some((id, Arc::clone(&shared)));
        }
        let worker_shared = Arc::clone(&shared);
        let _ = std::thread::Builder::new()
            .name("hex-skydive-lab".into())
            .spawn(move || {
                while let Ok((req_epoch, req_seq, command)) = rx.recv() {
                    if matches!(command, Command::Shutdown) {
                        break;
                    }
                    if worker_shared.cancelled.load(Ordering::Acquire) {
                        worker_shared.finish_cancelled();
                        continue;
                    }
                    if worker_shared.is_stale(req_epoch, req_seq) {
                        if command.skippable_when_stale() {
                            worker_shared.apply_result(
                                req_epoch,
                                req_seq,
                                Err("superseded".into()),
                            );
                            continue;
                        }
                        let (fresh_epoch, fresh_seq) = worker_shared.refresh_ticket();
                        let result = match worker_shared.client(false) {
                            Ok(client) => execute(&client, command),
                            Err(error) => Err(error),
                        };
                        worker_shared.apply_result(fresh_epoch, fresh_seq, result);
                        continue;
                    }
                    let result = match worker_shared.client(false) {
                        Ok(client) => execute(&client, command),
                        Err(error) => Err(error),
                    };
                    worker_shared.apply_result(req_epoch, req_seq, result);
                }
            });
        Self { id, tx, shared }
    }

    pub(crate) fn dispatch(&self, command: Command) {
        if self.shared.cancelled.load(Ordering::Acquire) {
            return;
        }
        if command.is_interrupt() {
            self.shared.dispatch_interrupt(command);
            return;
        }
        let (req_epoch, req_seq) = self.shared.begin_request(command.bumps_epoch());
        let _ = self.tx.send((req_epoch, req_seq, command));
    }

    pub(crate) fn revision(&self) -> u64 {
        self.shared
            .inner
            .lock()
            .map(|guard| guard.state.revision)
            .unwrap_or(0)
    }

    pub(crate) fn latest(&self) -> WorkerState {
        self.shared
            .inner
            .lock()
            .map(|guard| guard.state.clone())
            .unwrap_or_default()
    }
}

impl Drop for BackgroundWorker {
    fn drop(&mut self) {
        self.shared.cancelled.store(true, Ordering::Release);
        VOICE_CAPTURE_ACTIVE.store(false, Ordering::Release);
        if let Ok(mut slot) = ACTIVE_HANDLE.lock()
            && slot.as_ref().is_some_and(|(id, _)| *id == self.id)
        {
            *slot = None;
        }
        let _ = self.tx.send((u64::MAX, u64::MAX, Command::Shutdown));
    }
}

fn execute(client: &Client, command: Command) -> Result<ResponsePayload, String> {
    match command {
        Command::Refresh => client.state(),
        Command::Reset {
            scenario_id,
            strategy,
            resolution,
        } => client.reset(&scenario_id, &strategy, &resolution),
        Command::Step => client.step(),
        Command::Run { max_steps } => client.run(max_steps),
        Command::Pause => client.pause(),
        Command::SetMode {
            mode,
            workflow_id,
            goal,
        } => client.set_mode(&mode, workflow_id.as_deref(), goal.as_deref()),
        Command::SetGoal { goal } => client.set_goal(&goal),
        Command::SendVoice {
            text,
            is_final,
            asr_latency_ms,
        } => client.send_voice(&text, is_final, asr_latency_ms),
        Command::Takeover { reason } => client.takeover(&reason),
        Command::Resume => client.resume(),
        Command::Confirm {
            action_id,
            approved,
        } => client.confirm(&action_id, approved),
        Command::SetConfig {
            strategy,
            resolution,
        } => client.set_config(&strategy, &resolution),
        Command::Shutdown => Err("Skydive Lab worker stopped".to_owned()),
    }
}

/// Enables or disables forwarding Hex's dictation transcripts into Skydive Lab
/// instead of pasting them into another OS app.
pub(crate) fn set_voice_capture_active(active: bool) {
    VOICE_CAPTURE_ACTIVE.store(active && crate::labs::skydive_lab(), Ordering::Release);
}

/// Whether Hex's active dictation stream should route to Skydive Lab.
#[cfg(test)]
pub(crate) fn voice_capture_active() -> bool {
    crate::labs::skydive_lab() && VOICE_CAPTURE_ACTIVE.load(Ordering::Acquire)
}

/// Routes a Hex dictation transcript to `/api/skydive-lab/voice` out-of-band
/// when Skydive Lab voice capture AND an active pane worker are live. Returns
/// `true` only when claimed by a live worker so normal dictation is never
/// swallowed when the pane is closed, hidden, or inactive.
#[cfg(test)]
pub(crate) fn forward_dictation_if_active(text: &str, asr_latency_ms: Option<f64>) -> bool {
    if !voice_capture_active() {
        return false;
    }
    forward_to_active_worker(text, asr_latency_ms)
}

/// Forwards a transcript captured on Skydive Lab's dedicated programmatic
/// voice channel directly to the active Skydive Lab worker.
pub(crate) fn forward_voice_command(text: &str, asr_latency_ms: f64) -> bool {
    forward_to_active_worker(text, Some(asr_latency_ms))
}

fn forward_to_active_worker(text: &str, asr_latency_ms: Option<f64>) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let handle = ACTIVE_HANDLE
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|(_, shared)| Arc::clone(shared)));
    let Some(shared) = handle.filter(|h| !h.cancelled.load(Ordering::Acquire)) else {
        return false;
    };
    shared.dispatch_interrupt(Command::SendVoice {
        text: trimmed.to_owned(),
        is_final: true,
        asr_latency_ms: asr_latency_ms.unwrap_or(0.0),
    });
    true
}

/// Decodes standard base64 (optionally prefixed with a `data:...;base64,` URI)
/// into raw bytes for in-memory PNG frame rendering.
pub(crate) fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let payload = input
        .trim()
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,").map(|(_, data)| data))
        .unwrap_or_else(|| input.trim());
    let mut cleaned = Vec::with_capacity(payload.len());
    for byte in payload.bytes() {
        if !byte.is_ascii_whitespace() {
            cleaned.push(byte);
        }
    }
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    if cleaned.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    let (chunks, _) = cleaned.as_chunks::<4>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = (idx + 1) * 4 == cleaned.len();
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return None;
            }
            break;
        }
        let c = b64_val(chunk[2])?;
        out.push(((b & 0x0f) << 4) | (c >> 2));
        if chunk[3] == b'=' {
            if !is_last {
                return None;
            }
            break;
        }
        let d = b64_val(chunk[3])?;
        out.push(((c & 0x03) << 6) | d);
    }
    Some(out)
}

fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Barrier;

    use super::*;

    #[test]
    fn loopback_origin_validation_accepts_only_local_loopback() {
        assert_eq!(
            validate_loopback_origin("http://127.0.0.1:8794/").unwrap(),
            "http://127.0.0.1:8794"
        );
        assert_eq!(
            validate_loopback_origin("http://localhost:8794").unwrap(),
            "http://localhost:8794"
        );
        assert_eq!(
            validate_loopback_origin("http://[::1]:8794").unwrap(),
            "http://[::1]:8794"
        );

        for bad in [
            "https://example.com",
            "http://192.168.1.10:8794",
            "http://0.0.0.0:8794",
            "http://169.254.169.254",
            "ftp://127.0.0.1:8794",
            "http://user:pass@127.0.0.1:8794",
            "http://127.0.0.1:8794/api",
            "http://127.0.0.1:8794?foo=bar",
        ] {
            assert!(
                validate_loopback_origin(bad).is_err(),
                "{bad} must be rejected"
            );
        }
    }

    #[test]
    fn parses_canonical_snapshot_with_element_bounds_and_irreversible() {
        let json = r#"{
            "scenario_id": "irreversible-delete-gate",
            "scenario_title": "Safety Gate: Delete Permanently",
            "goal": "Delete Q4-Forecast.pdf only after confirmation",
            "strategy": "hybrid-planner",
            "resolution": "960x600",
            "status": "awaiting_confirm",
            "active_app": "Finder",
            "frame_gen": 14,
            "preemption_epoch": 2,
            "speech_epoch": 3,
            "cursor": { "x": 0.69, "y": 0.64 },
            "overlay_box": { "top": 0.59, "bottom": 0.69, "left": 0.58, "right": 0.80 },
            "pending_confirm": {
                "action_id": "act-9",
                "kind": "delete_permanently",
                "reason": "Permanent deletion of Q4-Forecast.pdf cannot be undone."
            },
            "live_transcript": "Wait, hold on before deleting that file",
            "last_timings": {
                "capture_ms": 12.5,
                "diff_ms": 2.0,
                "asr_ms": 55.0,
                "decision_ms": 110.0,
                "exec_ms": 8.5,
                "total_ms": 188.0
            },
            "elements": [
                {
                    "id": "btn-delete-perm",
                    "label": "Delete Permanently",
                    "role": "button",
                    "bounds": { "x": 0.58, "y": 0.59, "width": 0.22, "height": 0.10 },
                    "focused": true,
                    "irreversible": true
                }
            ],
            "step_count": 3,
            "goal_met": false,
            "frame_png_base64": "aGVsbG8="
        }"#;

        let direct = parse_snapshot(json).unwrap();
        assert_eq!(direct.scenario_id, "irreversible-delete-gate");
        assert_eq!(direct.strategy, "hybrid-planner");
        assert_eq!(direct.resolution, "960x600");
        assert_eq!(direct.status, "awaiting_confirm");
        assert_eq!(direct.elements.len(), 1);
        let el = &direct.elements[0];
        assert!(el.irreversible);
        let bounds = el.bounds.unwrap();
        assert!((bounds.x - 0.58).abs() < 1e-5);
        assert!((bounds.width - 0.22).abs() < 1e-5);
        let overlay = bounds.to_overlay_box();
        assert!((overlay.left - 0.58).abs() < 1e-4);
        assert!((overlay.right - 0.80).abs() < 1e-4);
        assert!((overlay.top - 0.59).abs() < 1e-4);
        assert!((overlay.bottom - 0.69).abs() < 1e-4);

        let wrapped = format!(r#"{{"ok": true, "state": {json}}}"#);
        assert_eq!(parse_snapshot(&wrapped).unwrap(), direct);
    }

    #[test]
    fn base64_decoder_handles_standard_and_data_uri_inputs() {
        assert_eq!(decode_base64("").unwrap(), b"");
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(
            decode_base64("data:image/png;base64,SGV4\n").unwrap(),
            b"Hex"
        );
        assert!(decode_base64("not-valid-b64!").is_none());
        assert!(decode_base64("abc").is_none());
    }

    #[test]
    fn client_executes_loopback_state_and_action_routes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let recorded_srv = Arc::clone(&recorded);

        let server = std::thread::spawn(move || {
            for _ in 0..8 {
                let (mut stream, _) = listener.accept().unwrap();
                let (req_line, body_str) = read_http_request(&mut stream);
                recorded_srv.lock().unwrap().push((req_line, body_str));
                write_http_json(
                    &mut stream,
                    r#"{"scenario_id":"finder-archive","scenario_title":"Finder: Archive Q4-Forecast.pdf","goal":"Archive file","strategy":"hybrid","resolution":"960x600","status":"sensing","frame_gen":2,"preemption_epoch":1,"speech_epoch":1,"cursor":{"x":0.4,"y":0.5},"live_transcript":"ok","elements":[],"step_count":1,"goal_met":false}"#,
                );
            }
        });

        let client = Client::new(&format!("http://{addr}")).unwrap();
        assert_eq!(client.origin(), format!("http://{addr}"));
        assert_eq!(
            client.state().unwrap().snapshot.scenario_id,
            "finder-archive"
        );
        assert_eq!(
            client
                .reset("finder-archive", "hybrid", "960x600")
                .unwrap()
                .snapshot
                .frame_gen,
            2
        );
        assert_eq!(client.step().unwrap().snapshot.step_count, 1);
        assert_eq!(
            client
                .send_voice("stop now", true, 42.0)
                .unwrap()
                .snapshot
                .speech_epoch,
            1
        );
        assert_eq!(
            client
                .takeover("escape_key")
                .unwrap()
                .snapshot
                .preemption_epoch,
            1
        );
        assert_eq!(client.resume().unwrap().snapshot.status, "sensing");
        assert_eq!(
            client.confirm("act-1", true).unwrap().snapshot.status,
            "sensing"
        );
        assert_eq!(
            client
                .set_config("jev-ax", "1280x800")
                .unwrap()
                .snapshot
                .status,
            "sensing"
        );
        server.join().unwrap();

        let requests = recorded.lock().unwrap();
        let paths: Vec<&str> = requests.iter().map(|(line, _)| line.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "GET /api/skydive-lab/state HTTP/1.1",
                "POST /api/skydive-lab/reset HTTP/1.1",
                "POST /api/skydive-lab/step HTTP/1.1",
                "POST /api/skydive-lab/voice HTTP/1.1",
                "POST /api/skydive-lab/takeover HTTP/1.1",
                "POST /api/skydive-lab/resume HTTP/1.1",
                "POST /api/skydive-lab/confirm HTTP/1.1",
                "POST /api/skydive-lab/config HTTP/1.1",
            ]
        );
        assert!(requests[3].1.contains("\"text\":\"stop now\""));
        assert!(requests[6].1.contains("\"approved\":true"));
    }

    #[test]
    fn takeover_bypasses_in_flight_step_and_discards_stale_step_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let step_started = Arc::new(Barrier::new(2));
        let release_step = Arc::new(Barrier::new(2));
        let step_started_srv = Arc::clone(&step_started);
        let release_step_srv = Arc::clone(&release_step);

        let server = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let step_started = Arc::clone(&step_started_srv);
                let release_step = Arc::clone(&release_step_srv);
                handlers.push(std::thread::spawn(move || {
                    let (req_line, _) = read_http_request(&mut stream);
                    if req_line.contains("/step") {
                        step_started.wait();
                        release_step.wait();
                        write_http_json(
                            &mut stream,
                            r#"{"scenario_id":"finder-archive","status":"sensing","frame_gen":1,"preemption_epoch":0,"step_count":1}"#,
                        );
                    } else if req_line.contains("/takeover") {
                        write_http_json(
                            &mut stream,
                            r#"{"scenario_id":"finder-archive","status":"halted","frame_gen":2,"preemption_epoch":1,"step_count":0}"#,
                        );
                    }
                }));
            }
            for handle in handlers {
                handle.join().unwrap();
            }
        });

        let worker = BackgroundWorker::start_with_origin(Some(format!("http://{addr}")), None);
        worker.dispatch(Command::Step);
        step_started.wait();

        // Dispatch Take Over while Step is blocked on the server.
        worker.dispatch(Command::Takeover {
            reason: "escape_key".into(),
        });

        // Wait until the out-of-band takeover arrives BEFORE releasing step.
        let mut halted_seen = false;
        for _ in 0..100 {
            if worker
                .latest()
                .snapshot
                .as_ref()
                .is_some_and(|s| s.status == "halted")
            {
                halted_seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            halted_seen,
            "takeover must complete while step is still in flight"
        );

        // Now let the stale step return and verify it does NOT overwrite halted.
        release_step.wait();
        server.join().unwrap();
        for _ in 0..50 {
            if !worker.latest().busy {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let latest = worker.latest();
        assert_eq!(latest.snapshot.unwrap().status, "halted");
        assert!(!latest.busy);
    }

    #[test]
    fn delayed_takeover_cannot_overwrite_newer_set_config_snapshot() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let takeover_entered = Arc::new(std::sync::Barrier::new(2));
        let release_takeover = Arc::new(std::sync::Barrier::new(2));
        let entered_srv = Arc::clone(&takeover_entered);
        let release_srv = Arc::clone(&release_takeover);

        std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let entered = Arc::clone(&entered_srv);
                let release = Arc::clone(&release_srv);
                std::thread::spawn(move || {
                    let (req_line, _) = read_http_request(&mut stream);
                    if req_line.contains("/takeover") {
                        entered.wait();
                        release.wait();
                        write_http_json(
                            &mut stream,
                            r#"{"state":{"scenario_id":"finder-archive","strategy":"jev-vision","status":"halted","frame_gen":4}}"#,
                        );
                    } else if req_line.contains("/config") {
                        write_http_json(
                            &mut stream,
                            r#"{"state":{"scenario_id":"finder-archive","strategy":"hybrid-planner","status":"halted","frame_gen":5}}"#,
                        );
                    }
                });
            }
        });

        let worker = BackgroundWorker::start_with_origin(Some(format!("http://{addr}")), None);
        worker.dispatch(Command::Takeover {
            reason: "escape_key".into(),
        });
        takeover_entered.wait();

        // Dispatch SetConfig while Takeover is still in flight; SetConfig finishes first.
        worker.dispatch(Command::SetConfig {
            strategy: "hybrid-planner".into(),
            resolution: "960x600".into(),
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if worker
                .latest()
                .snapshot
                .as_ref()
                .is_some_and(|s| s.strategy == "hybrid-planner")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            worker.latest().snapshot.as_ref().unwrap().strategy,
            "hybrid-planner"
        );

        // Release older Takeover response; monotonic publication order must discard it.
        release_takeover.wait();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline && worker.latest().busy {
            std::thread::sleep(Duration::from_millis(10));
        }
        let latest = worker.latest();
        assert!(!latest.busy);
        assert_eq!(latest.snapshot.unwrap().strategy, "hybrid-planner");
    }

    #[test]
    fn queued_reset_is_not_skipped_by_following_set_config() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);

        std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let (req_line, _) = read_http_request(&mut stream);
                seen_srv.lock().unwrap().push(req_line.clone());
                if req_line.contains("/reset") {
                    write_http_json(
                        &mut stream,
                        r#"{"state":{"scenario_id":"settings-dnd","strategy":"hybrid","status":"idle","frame_gen":1}}"#,
                    );
                } else {
                    write_http_json(
                        &mut stream,
                        r#"{"state":{"scenario_id":"settings-dnd","strategy":"jev-ax","status":"idle","frame_gen":2}}"#,
                    );
                }
            }
        });

        let worker = BackgroundWorker::start_with_origin(Some(format!("http://{addr}")), None);
        worker.dispatch(Command::Reset {
            scenario_id: "settings-dnd".into(),
            strategy: "hybrid".into(),
            resolution: "960x600".into(),
        });
        worker.dispatch(Command::SetConfig {
            strategy: "jev-ax".into(),
            resolution: "960x600".into(),
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline && worker.latest().busy {
            std::thread::sleep(Duration::from_millis(10));
        }
        let routes = seen.lock().unwrap().clone();
        assert_eq!(routes.len(), 2);
        assert!(routes[0].contains("/reset"));
        assert!(routes[1].contains("/config"));
        let snap = worker.latest().snapshot.unwrap();
        assert_eq!(snap.scenario_id, "settings-dnd");
        assert_eq!(snap.strategy, "jev-ax");
    }

    #[test]
    fn parses_step_envelope_error_and_skipped_reasons() {
        let error_json = r#"{
            "state": { "scenario_id": "finder-archive", "status": "idle", "frame_gen": 3 },
            "step": { "status": "error", "reason": "Jev Vision timeout on frame 3" }
        }"#;
        let payload = parse_response(error_json).unwrap();
        assert_eq!(payload.snapshot.frame_gen, 3);
        assert_eq!(
            payload.step_notice.as_deref(),
            Some("Jev Vision timeout on frame 3")
        );

        let skipped_json = r#"{
            "state": { "scenario_id": "hardware-takeover-abort", "status": "halted", "frame_gen": 4 },
            "step": { "status": "skipped", "reason": "Step skipped: halted by user takeover" }
        }"#;
        let payload = parse_response(skipped_json).unwrap();
        assert_eq!(payload.snapshot.status, "halted");
        assert_eq!(
            payload.step_notice.as_deref(),
            Some("Step skipped: halted by user takeover")
        );

        let ok_json = r#"{
            "state": { "scenario_id": "finder-archive", "status": "sensing", "frame_gen": 5 },
            "step": { "status": "ok" }
        }"#;
        let payload = parse_response(ok_json).unwrap();
        assert_eq!(payload.step_notice, None);
    }

    #[test]
    fn voice_forwarding_requires_live_worker_and_disarms_on_drop() {
        set_voice_capture_active(false);
        assert!(!voice_capture_active());
        assert!(!forward_dictation_if_active("click approve", Some(32.0)));
        // Even calling the inner helper with no live worker must never claim text.
        assert!(!forward_to_active_worker("click approve", Some(32.0)));
    }

    #[test]
    fn parses_phase2_snapshot_and_defaults_phase1_payloads() {
        // Phase 1 payload without any Phase 2 fields must deserialize cleanly.
        let phase1 = parse_snapshot(r#"{"scenario_id":"finder-archive","status":"idle"}"#).unwrap();
        assert_eq!(phase1.mode, "sim");
        assert!(phase1.available_modes.is_empty());
        assert!(!phase1.running);
        assert!(!phase1.read_only);
        assert_eq!(phase1.browser_url, None);
        assert!(phase1.action_trace.is_empty());
        assert!(phase1.workflows.is_empty());

        let phase2_json = r#"{
            "mode": "macos-watch",
            "available_modes": ["sim", "macos-watch"],
            "running": true,
            "read_only": true,
            "browser_url": "http://127.0.0.1:8794/browser",
            "scenario_id": "mac-watch-pdf-edit",
            "goal": "Locate PDF annotation control",
            "status": "sensing",
            "action_trace": [
                {
                    "id": "tr-1",
                    "timestamp": 1734460000123,
                    "mode": "macos-watch",
                    "step": 2,
                    "app": "Preview",
                    "goal": "Locate PDF annotation control",
                    "strategy": "hybrid-planner",
                    "action_kind": "click",
                    "target_label": "Markup Toolbar",
                    "overlay_box": { "top": 0.1, "bottom": 0.2, "left": 0.3, "right": 0.5 },
                    "confidence": 0.94,
                    "irreversible": false,
                    "executed": false,
                    "read_only": true,
                    "decision_ms": 84.5,
                    "total_ms": 112.0,
                    "reason": "read_only_watch"
                }
            ],
            "workflows": [
                {
                    "id": "browser-pdf-annotate",
                    "title": "PDF Annotate",
                    "goal": "Annotate PDF",
                    "mode": "browser"
                }
            ]
        }"#;
        let phase2 = parse_snapshot(phase2_json).unwrap();
        assert_eq!(phase2.mode, "macos-watch");
        assert_eq!(phase2.available_modes, vec!["sim", "macos-watch"]);
        assert!(phase2.running);
        assert!(phase2.read_only);
        assert!(phase2.is_read_only());
        assert_eq!(
            phase2.browser_url.as_deref(),
            Some("http://127.0.0.1:8794/browser")
        );
        assert_eq!(phase2.action_trace.len(), 1);
        assert_eq!(phase2.action_trace[0].timestamp, "1734460000123");
        assert_eq!(phase2.action_trace[0].target_label, "Markup Toolbar");
        assert!(phase2.action_trace[0].read_only);
        assert!(!phase2.action_trace[0].executed);
        assert_eq!(phase2.workflows.len(), 1);
        assert_eq!(phase2.workflows[0].id, "browser-pdf-annotate");
    }

    #[test]
    fn client_executes_phase2_run_pause_mode_and_goal_routes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let recorded_srv = Arc::clone(&recorded);

        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let (req_line, body_str) = read_http_request(&mut stream);
                recorded_srv.lock().unwrap().push((req_line, body_str));
                write_http_json(
                    &mut stream,
                    r#"{"state":{"mode":"browser","running":true,"read_only":false,"status":"running","goal":"Annotate PDF"}}"#,
                );
            }
        });

        let client = Client::new(&format!("http://{addr}")).unwrap();
        assert!(client.run(15).unwrap().snapshot.running);
        assert_eq!(client.pause().unwrap().snapshot.mode, "browser");
        assert_eq!(
            client
                .set_mode(
                    "browser",
                    Some("browser-pdf-annotate"),
                    Some("Annotate PDF")
                )
                .unwrap()
                .snapshot
                .mode,
            "browser"
        );
        assert_eq!(
            client
                .set_goal("Find Q4-Forecast.pdf")
                .unwrap()
                .snapshot
                .goal,
            "Annotate PDF"
        );
        server.join().unwrap();

        let requests = recorded.lock().unwrap();
        let paths: Vec<&str> = requests.iter().map(|(line, _)| line.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "POST /api/skydive-lab/run HTTP/1.1",
                "POST /api/skydive-lab/pause HTTP/1.1",
                "POST /api/skydive-lab/mode HTTP/1.1",
                "POST /api/skydive-lab/goal HTTP/1.1",
            ]
        );
        assert!(requests[0].1.contains("\"max_steps\":15"));
        assert!(requests[2].1.contains("\"mode\":\"browser\""));
        assert!(
            requests[2]
                .1
                .contains("\"workflow_id\":\"browser-pdf-annotate\"")
        );
        assert!(requests[2].1.contains("\"goal\":\"Annotate PDF\""));
        assert!(requests[3].1.contains("\"goal\":\"Find Q4-Forecast.pdf\""));
    }

    #[test]
    fn pause_bypasses_in_flight_step_and_discards_stale_step_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let step_started = Arc::new(Barrier::new(2));
        let release_step = Arc::new(Barrier::new(2));
        let step_started_srv = Arc::clone(&step_started);
        let release_step_srv = Arc::clone(&release_step);

        let server = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let step_started = Arc::clone(&step_started_srv);
                let release_step = Arc::clone(&release_step_srv);
                handlers.push(std::thread::spawn(move || {
                    let (req_line, _) = read_http_request(&mut stream);
                    if req_line.contains("/step") {
                        step_started.wait();
                        release_step.wait();
                        write_http_json(
                            &mut stream,
                            r#"{"state":{"mode":"sim","running":true,"status":"running","frame_gen":1,"step_count":1}}"#,
                        );
                    } else if req_line.contains("/pause") {
                        write_http_json(
                            &mut stream,
                            r#"{"state":{"mode":"sim","running":false,"status":"idle","frame_gen":2,"step_count":1}}"#,
                        );
                    }
                }));
            }
            for handle in handlers {
                handle.join().unwrap();
            }
        });

        let worker = BackgroundWorker::start_with_origin(Some(format!("http://{addr}")), None);
        worker.dispatch(Command::Step);
        step_started.wait();

        // Dispatch Pause while Step is blocked on the server.
        worker.dispatch(Command::Pause);

        let mut paused_seen = false;
        for _ in 0..100 {
            if worker
                .latest()
                .snapshot
                .as_ref()
                .is_some_and(|s| !s.running && s.frame_gen == 2)
            {
                paused_seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            paused_seen,
            "pause must complete out-of-band while step is still in flight"
        );

        // Release stale Step; monotonic epoch+seq ordering must discard it.
        release_step.wait();
        server.join().unwrap();
        for _ in 0..50 {
            if !worker.latest().busy {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let latest = worker.latest();
        let snap = latest.snapshot.unwrap();
        assert!(!snap.running);
        assert_eq!(snap.frame_gen, 2);
        assert!(!latest.busy);
    }

    #[test]
    fn queued_set_config_executes_after_pause_interrupt() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let step_started = Arc::new(Barrier::new(2));
        let release_step = Arc::new(Barrier::new(2));
        let step_started_srv = Arc::clone(&step_started);
        let release_step_srv = Arc::clone(&release_step);
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);

        let server = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let step_started = Arc::clone(&step_started_srv);
                let release_step = Arc::clone(&release_step_srv);
                let seen = Arc::clone(&seen_srv);
                handlers.push(std::thread::spawn(move || {
                    let (req_line, _) = read_http_request(&mut stream);
                    seen.lock().unwrap().push(req_line.clone());
                    if req_line.contains("/step") {
                        step_started.wait();
                        release_step.wait();
                        write_http_json(
                            &mut stream,
                            r#"{"state":{"mode":"sim","running":true,"strategy":"hybrid","status":"running","frame_gen":1}}"#,
                        );
                    } else if req_line.contains("/pause") {
                        write_http_json(
                            &mut stream,
                            r#"{"state":{"mode":"sim","running":false,"strategy":"hybrid","status":"idle","frame_gen":2}}"#,
                        );
                    } else if req_line.contains("/config") {
                        write_http_json(
                            &mut stream,
                            r#"{"state":{"mode":"sim","running":false,"strategy":"jev-ax","status":"idle","frame_gen":3}}"#,
                        );
                    }
                }));
            }
            for handle in handlers {
                handle.join().unwrap();
            }
        });

        let worker = BackgroundWorker::start_with_origin(Some(format!("http://{addr}")), None);
        worker.dispatch(Command::Step);
        step_started.wait();

        // Queue a state-changing SetConfig and a skippable Refresh behind the blocked Step.
        worker.dispatch(Command::SetConfig {
            strategy: "jev-ax".into(),
            resolution: "1280x800".into(),
        });
        worker.dispatch(Command::Refresh);

        // Interrupt with Pause; Pause completes immediately out-of-band.
        worker.dispatch(Command::Pause);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if worker
                .latest()
                .snapshot
                .as_ref()
                .is_some_and(|s| !s.running && s.frame_gen == 2)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(worker.latest().snapshot.as_ref().unwrap().frame_gen, 2);
        let rev_after_pause = worker.revision();

        // Release blocked Step: Refresh must be skipped, while queued SetConfig MUST still execute.
        release_step.wait();
        server.join().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline && worker.latest().busy {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(worker.revision() > rev_after_pause);
        let latest = worker.latest();
        assert!(!latest.busy);
        let snap = latest.snapshot.unwrap();
        assert_eq!(snap.strategy, "jev-ax");
        assert!(!snap.running);
        assert_eq!(snap.frame_gen, 3);
        let routes = seen.lock().unwrap().clone();
        assert_eq!(routes.len(), 3);
        assert!(routes.iter().any(|r| r.contains("/step")));
        assert!(routes.iter().any(|r| r.contains("/pause")));
        assert!(routes.iter().any(|r| r.contains("/config")));
        assert!(!routes.iter().any(|r| r.contains("/state")));
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> (String, String) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let mut content_len = 0usize;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            if header == "\r\n" || header.is_empty() {
                break;
            }
            if let Some((k, v)) = header.split_once(':')
                && k.eq_ignore_ascii_case("content-length")
            {
                content_len = v.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0u8; content_len];
        if content_len > 0 {
            reader.read_exact(&mut body).unwrap();
        }
        (
            request_line.trim().to_owned(),
            String::from_utf8(body).unwrap(),
        )
    }

    fn write_http_json(stream: &mut std::net::TcpStream, json: &str) {
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            json.len(),
            json
        );
        stream.write_all(resp.as_bytes()).unwrap();
    }
}
