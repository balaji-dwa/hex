use std::collections::HashMap;
#[cfg(not(test))]
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
#[cfg(not(test))]
use std::sync::mpsc::Receiver;
use std::sync::mpsc::{self, SyncSender};
use std::thread;
#[cfg(test)]
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Serialize;

use super::client::{Message, Origin, Role};
use crate::team_auth::Client as AuthClient;

#[cfg(test)]
mod tests;

const TELEMETRY_PATH: &str = "/api/hex/telemetry";
const CHANNEL_CAPACITY: usize = 64;
const MAX_BEACON_BYTES: usize = 4096;
const MAX_MS: f64 = 3_600_000.0;
const MAX_PAYLOAD_BYTES: u64 = 50_000_000;
const MAX_THREAD_TS_LEN: usize = 64;
const MAX_RECORDING_ID_LEN: usize = 120;
const MAX_PENDING: usize = 64;
const PENDING_TTL: Duration = Duration::from_secs(3600);
const DRAIN_LIMIT: u64 = 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Flow {
    FnUi,
    Annotate,
    Screenshot,
    LiveMeeting,
    Followup,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum TelemetryOrigin {
    Dictation,
    Screenshot,
    Annotate,
    Live,
}

impl From<Origin> for TelemetryOrigin {
    fn from(origin: Origin) -> Self {
        match origin {
            Origin::Dictation => Self::Dictation,
            Origin::Screenshot => Self::Screenshot,
            Origin::Annotate => Self::Annotate,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Beacon {
    pub flow: Flow,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<TelemetryOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encode_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_wait_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_render_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_token_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_render_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_bytes: Option<u64>,
}

pub(super) fn duration_ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

fn valid_ms(value: Option<f64>) -> Option<f64> {
    value
        .filter(|&v| v.is_finite() && (0.0..=MAX_MS).contains(&v))
        .map(|v| if v == 0.0 { 0.0 } else { v })
}

pub(super) fn encode_beacon(beacon: &Beacon) -> Option<Vec<u8>> {
    encode_beacon_capped(beacon, MAX_BEACON_BYTES)
}

fn encode_beacon_capped(beacon: &Beacon, max_bytes: usize) -> Option<Vec<u8>> {
    let sanitized = Beacon {
        flow: beacon.flow,
        origin: beacon.origin,
        thread_ts: beacon
            .thread_ts
            .as_ref()
            .filter(|s| (1..=MAX_THREAD_TS_LEN).contains(&s.len()))
            .cloned(),
        recording_id: beacon
            .recording_id
            .as_ref()
            .filter(|s| (1..=MAX_RECORDING_ID_LEN).contains(&s.len()))
            .cloned(),
        encode_ms: valid_ms(beacon.encode_ms),
        queue_wait_ms: valid_ms(beacon.queue_wait_ms),
        ack_ms: valid_ms(beacon.ack_ms),
        first_render_ms: valid_ms(beacon.first_render_ms),
        first_token_ms: valid_ms(beacon.first_token_ms),
        final_render_ms: valid_ms(beacon.final_render_ms),
        payload_bytes: beacon.payload_bytes.filter(|&b| b <= MAX_PAYLOAD_BYTES),
    };
    let bytes = serde_json::to_vec(&sanitized).ok()?;
    (bytes.len() <= max_bytes).then_some(bytes)
}

struct Job {
    member_sub: String,
    beacon: Beacon,
}

#[derive(Clone)]
pub(super) struct Emitter(Option<SyncSender<Job>>);

impl Emitter {
    pub(super) fn noop() -> Self {
        Self(None)
    }

    pub(super) fn default_runtime() -> Self {
        #[cfg(not(test))]
        {
            Self::global().clone()
        }
        #[cfg(test)]
        {
            Self::noop()
        }
    }

    pub(super) fn emit(&self, member_sub: impl Into<String>, beacon: Beacon) {
        if let Some(tx) = &self.0 {
            let _ = tx.try_send(Job {
                member_sub: member_sub.into(),
                beacon,
            });
        }
    }

    #[cfg(not(test))]
    pub(super) fn global() -> &'static Self {
        static GLOBAL: OnceLock<Emitter> = OnceLock::new();
        GLOBAL.get_or_init(Self::spawn_global)
    }

    #[cfg(not(test))]
    fn spawn_global() -> Self {
        let (tx, rx) = mpsc::sync_channel::<Job>(CHANNEL_CAPACITY);
        match thread::Builder::new()
            .name("hex-slippy-telemetry".into())
            .spawn(move || run_global_worker(rx))
        {
            Ok(_) => Self(Some(tx)),
            Err(_) => Self::noop(),
        }
    }

    #[cfg(test)]
    pub(super) fn with_client(auth: AuthClient) -> (Self, JoinHandle<()>) {
        let (tx, rx) = mpsc::sync_channel::<Job>(CHANNEL_CAPACITY);
        let handle = thread::Builder::new()
            .name("hex-slippy-telemetry-test".into())
            .spawn(move || {
                let cancelled = AtomicBool::new(false);
                while let Ok(job) = rx.recv() {
                    send_job(&auth, &job, &cancelled);
                }
            })
            .unwrap();
        (Self(Some(tx)), handle)
    }

    #[cfg(test)]
    pub(super) fn with_capacity_and_sink(
        capacity: usize,
        mut sink: impl FnMut(String, Beacon) + Send + 'static,
    ) -> (Self, JoinHandle<()>) {
        let (tx, rx) = mpsc::sync_channel::<Job>(capacity);
        let handle = thread::Builder::new()
            .name("hex-slippy-telemetry-sink".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    sink(job.member_sub, job.beacon);
                }
            })
            .unwrap();
        (Self(Some(tx)), handle)
    }
}

#[cfg(not(test))]
fn run_global_worker(rx: Receiver<Job>) {
    let mut cached: Option<(String, AuthClient)> = None;
    let cancelled = AtomicBool::new(false);
    while let Ok(job) = rx.recv() {
        let Some(origin) = crate::team_auth::effective_origin_normalized() else {
            continue;
        };
        let reuse = cached
            .as_ref()
            .is_some_and(|(saved_origin, _)| *saved_origin == origin);
        if !reuse {
            cached = AuthClient::configured()
                .ok()
                .map(|client| (client.origin().to_owned(), client));
        }
        if let Some((_, auth)) = cached.as_ref() {
            send_job(auth, &job, &cancelled);
        }
    }
}

fn send_job(auth: &AuthClient, job: &Job, cancelled: &AtomicBool) {
    let Some(body) = encode_beacon(&job.beacon) else {
        return;
    };
    if let Ok(mut resp) =
        auth.send_authorized(&job.member_sub, TELEMETRY_PATH, Some(&body), cancelled)
    {
        let _ = resp
            .body_mut()
            .with_config()
            .limit(DRAIN_LIMIT)
            .read_to_vec();
    }
}

pub(super) struct PendingSubmission {
    pub flow: Flow,
    pub origin: Option<TelemetryOrigin>,
    pub enqueued_at: Instant,
    pub prev_reply_ts: Option<String>,
}

#[derive(Default)]
pub(super) struct PendingSubmissions {
    entries: HashMap<String, PendingSubmission>,
}

impl PendingSubmissions {
    fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.enqueued_at) <= PENDING_TTL);
    }

    pub(super) fn track(&mut self, ts: String, entry: PendingSubmission) {
        let now = entry.enqueued_at;
        self.prune(now);
        self.entries.insert(ts, entry);
        while self.entries.len() > MAX_PENDING {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.enqueued_at)
                .map(|(key, _)| key.clone());
            match oldest {
                Some(key) => {
                    self.entries.remove(&key);
                }
                None => break,
            }
        }
    }

    pub(super) fn complete(
        &mut self,
        ts: &str,
        reply_ts: Option<&str>,
        failed: bool,
        now: Instant,
    ) -> Option<Beacon> {
        self.prune(now);
        let entry = self.entries.get(ts)?;
        if let Some(reply_ts) = reply_ts
            && entry.prev_reply_ts.as_deref() != Some(reply_ts)
        {
            let entry = self.entries.remove(ts)?;
            return Some(Beacon {
                flow: entry.flow,
                origin: entry.origin,
                thread_ts: Some(ts.to_owned()),
                recording_id: None,
                encode_ms: None,
                queue_wait_ms: None,
                ack_ms: None,
                first_render_ms: None,
                first_token_ms: None,
                final_render_ms: Some(duration_ms(
                    now.saturating_duration_since(entry.enqueued_at),
                )),
                payload_bytes: None,
            });
        }
        if failed {
            self.entries.remove(ts);
        }
        None
    }
}

pub(super) fn last_assistant_ts(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .map(|m| m.ts.clone())
}

pub(super) fn submit_flow(origin: Origin) -> Flow {
    match origin {
        Origin::Dictation => Flow::FnUi,
        Origin::Screenshot => Flow::Screenshot,
        Origin::Annotate => Flow::Annotate,
    }
}

pub(super) fn ack_beacon(
    flow: Flow,
    origin: Option<TelemetryOrigin>,
    thread_ts: String,
    encode_ms: Option<f64>,
    queue_wait_ms: f64,
    ack_ms: f64,
    payload_bytes: u64,
) -> Beacon {
    Beacon {
        flow,
        origin,
        thread_ts: Some(thread_ts),
        recording_id: None,
        encode_ms,
        queue_wait_ms: Some(queue_wait_ms),
        ack_ms: Some(ack_ms),
        first_render_ms: None,
        first_token_ms: None,
        final_render_ms: None,
        payload_bytes: Some(payload_bytes),
    }
}

pub(super) fn live_beacon(
    recording_id: &str,
    queue_wait_ms: Option<f64>,
    ack_ms: Option<f64>,
    first_render_ms: Option<f64>,
    payload_bytes: Option<u64>,
) -> Beacon {
    Beacon {
        flow: Flow::LiveMeeting,
        origin: Some(TelemetryOrigin::Live),
        thread_ts: None,
        recording_id: Some(recording_id.to_owned()),
        encode_ms: None,
        queue_wait_ms,
        ack_ms,
        first_render_ms,
        first_token_ms: None,
        final_render_ms: None,
        payload_bytes,
    }
}

pub(super) struct SubmissionAck {
    pub flow: Flow,
    pub origin: Option<TelemetryOrigin>,
    pub ts: String,
    pub encode_ms: Option<f64>,
    pub enqueued_at: Instant,
    pub started: Instant,
    pub payload_bytes: u64,
    pub prev_reply_ts: Option<String>,
}

pub(super) struct TelemetryTracker<'a> {
    emitter: &'a Emitter,
    pending: PendingSubmissions,
}

impl<'a> TelemetryTracker<'a> {
    pub(super) fn new(emitter: &'a Emitter) -> Self {
        Self {
            emitter,
            pending: PendingSubmissions::default(),
        }
    }

    pub(super) fn record_ack(&mut self, member: &str, ack: SubmissionAck) {
        let queue_wait_ms = duration_ms(ack.started.saturating_duration_since(ack.enqueued_at));
        let ack_ms = duration_ms(ack.enqueued_at.elapsed());
        self.emitter.emit(
            member,
            ack_beacon(
                ack.flow,
                ack.origin,
                ack.ts.clone(),
                ack.encode_ms,
                queue_wait_ms,
                ack_ms,
                ack.payload_bytes,
            ),
        );
        self.pending.track(
            ack.ts,
            PendingSubmission {
                flow: ack.flow,
                origin: ack.origin,
                enqueued_at: ack.enqueued_at,
                prev_reply_ts: ack.prev_reply_ts,
            },
        );
    }

    pub(super) fn on_settle(
        &mut self,
        member: &str,
        ts: &str,
        reply_ts: Option<&str>,
        failed: bool,
    ) {
        if let Some(beacon) = self.pending.complete(ts, reply_ts, failed, Instant::now()) {
            self.emitter.emit(member, beacon);
        }
    }
}
