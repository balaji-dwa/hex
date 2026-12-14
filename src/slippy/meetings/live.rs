//! Live in-call meeting assistant client for Hex (macOS Dev lab).
//! Talks to the configured Team sign-in backend (`Production` or `Local`):
//! - `POST /meetings/live/prep`
//! - `POST /meetings/live/{recordingId}/turn`
//! - `GET  /meetings/live/{recordingId}/stream?after={seq}` (SSE, with 800 ms `/events` fallback)
//! - `GET  /meetings/live/{recordingId}/events?after={seq}`
//! - `POST /meetings/live/{recordingId}/feedback`
//!
//! Concurrency model:
//! - `hex-live-meeting` runs the 1 Hz transcript/provisional turn loop, heartbeats,
//!   and fallback `/events` polling whenever SSE is disconnected.
//! - `hex-live-ask` handles user-initiated `Ask` requests on its own channel so
//!   clicks never wait behind in-flight transcript turns or polls.
//! - `hex-live-control` handles user-initiated `CancelTask` requests on its own
//!   channel so cancel clicks never wait behind turns, polls, or a slow `Ask`.
//! - `hex-live-sse` keeps the SSE stream open, applying `snapshot`, `update`, and
//!   streaming `ask_delta` frames straight into shared state.

mod http;
mod stream;
#[cfg(test)]
mod tests;
mod types;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use self::http::{
    SharedClientCache, TurnOutcome, apply_prep, poll_events, post_end, post_feedback, send_turn,
};
use self::stream::{AskDeltaWire, INITIAL_RECONNECT_BACKOFF, run_sse_worker};
pub(crate) use self::types::{ActiveTask, CardKind, LiveCard, PrepSheet, Snapshot, StreamingAsk};
use self::types::{LiveEventWire, TurnRequestWire, TurnWire, build_turns, wire_event_to_card};
use crate::meeting::{MeetingSource, Speakers, TranscriptEntry};
use crate::slippy::telemetry::{Emitter, duration_ms, live_beacon};
use crate::team_auth::{Client, now_ms};

const POLL_INTERVAL: Duration = Duration::from_millis(800);
const MAX_PENDING_ASKS: usize = 16;
const HEARTBEAT_INTERVAL_MS: u64 = 10_000;

enum Command {
    Entries(Arc<[TranscriptEntry]>),
    Speakers(Speakers),
    Provisional(TurnWire),
    #[cfg(test)]
    Ask(String, Instant),
    #[cfg(test)]
    CancelTask(String),
    Feedback(u64, bool),
    RefreshPrep(Instant),
    Retitle(String),
    Stop,
}

enum AskCommand {
    Ask(String, Instant),
    Stop,
}

enum ControlCommand {
    CancelTask(String, Instant, f64),
    Stop,
}

struct Session {
    local_id: String,
    recording_id: String,
    tx: Sender<Command>,
    ask_tx: Sender<AskCommand>,
    control_tx: Sender<ControlCommand>,
    sync: Arc<LiveSyncState>,
    cancelled: Arc<AtomicBool>,
}

static STATE: Mutex<Option<Snapshot>> = Mutex::new(None);
static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static NOTIFY: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

pub(crate) fn set_notifier(notify: Arc<dyn Fn() + Send + Sync>) {
    *NOTIFY.lock().unwrap_or_else(|e| e.into_inner()) = Some(notify);
}

fn wake() {
    let cb = NOTIFY.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(cb) = cb {
        cb();
    }
}

pub(crate) fn snapshot() -> Snapshot {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

pub(crate) fn start(
    local_id: String,
    recording_id: String,
    title: String,
    attendees: Vec<String>,
    occurrence_start_ms: Option<u64>,
    uid_hash: Option<String>,
    call_hash: Option<String>,
) {
    stop();
    let started_at = Instant::now();
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);
    let recording_started_ms = now_ms();
    let telemetry = Emitter::default_runtime();
    let sync = Arc::new(LiveSyncState::new(
        recording_id.clone(),
        recording_started_ms,
    ));
    let worker_sync = Arc::clone(&sync);
    let (tx, rx) = mpsc::channel();
    let (ask_tx, ask_rx) = mpsc::channel();
    let (control_tx, control_rx) = mpsc::channel();
    {
        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(Snapshot {
            recording_id: Some(recording_id.clone()),
            title: title.clone(),
            prep: None,
            prep_loading: true,
            cards: Vec::new(),
            streaming_ask: None,
            active_tasks: Vec::new(),
            asking: false,
            error: None,
        });
    }
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(Session {
        local_id,
        recording_id: recording_id.clone(),
        tx,
        ask_tx: ask_tx.clone(),
        control_tx: control_tx.clone(),
        sync,
        cancelled,
    });
    wake();

    let _ = std::thread::Builder::new()
        .name("hex-live-meeting".into())
        .spawn(move || {
            run_session(
                LiveSessionMeta {
                    recording_id,
                    recording_started_ms,
                    started_at,
                    title,
                    attendees,
                    occurrence_start_ms,
                    uid_hash,
                    call_hash,
                },
                worker_sync,
                rx,
                ask_tx,
                ask_rx,
                control_tx,
                control_rx,
                worker_cancelled,
                POLL_INTERVAL,
                INITIAL_RECONNECT_BACKOFF,
                telemetry,
                || Client::configured().ok(),
            )
        });
}

pub(crate) fn stop() {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).take() {
        session.cancelled.store(true, Ordering::Release);
        let _ = session.tx.send(Command::Stop);
        let _ = session.ask_tx.send(AskCommand::Stop);
        let _ = session.control_tx.send(ControlCommand::Stop);
        let rec_id = session.recording_id;
        let _ = std::thread::Builder::new()
            .name("hex-live-end".into())
            .spawn(move || post_end(&rec_id));
    }
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    wake();
}

pub(crate) fn retitle(title: String) {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = session.tx.send(Command::Retitle(title.clone()));
    }
    if let Some(snap) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        snap.title = title;
    }
    wake();
}

pub(crate) fn push_entries(local_id: &str, entries: Arc<[TranscriptEntry]>) {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && session.local_id == local_id
    {
        let _ = session.tx.send(Command::Entries(entries));
    }
}

pub(crate) fn update_speakers(local_id: &str, speakers: Speakers) {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && session.local_id == local_id
    {
        let _ = session.tx.send(Command::Speakers(speakers));
    }
}

/// Pushes a non-destructive 3-second lookback provisional speech snippet once
/// per second so Jev can optimistically extract, steer, or cancel live tasks.
pub(crate) fn push_provisional(source: MeetingSource, start_ms: u64, end_ms: u64, text: String) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let speaker = match source {
            MeetingSource::Microphone => "You".to_owned(),
            MeetingSource::System => "Remote".to_owned(),
        };
        let _ = session.tx.send(Command::Provisional(TurnWire {
            id: format!("p-{end_ms}"),
            start_ms,
            end_ms,
            speaker,
            text: trimmed.to_owned(),
        }));
    }
}

pub(crate) fn ask(question: String) {
    let trimmed = question.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    let ask_tx = {
        let guard = SESSION.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|session| session.ask_tx.clone())
    };
    if let Some(ask_tx) = ask_tx {
        {
            let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(snap) = guard.as_mut() {
                snap.asking = true;
                snap.streaming_ask = None;
                snap.error = None;
            }
        }
        let _ = ask_tx.send(AskCommand::Ask(trimmed, Instant::now()));
        wake();
    }
}

/// Optimistically removes `task_id` from the live panel immediately (<16 ms)
/// and dispatches `{ cancelTaskId }` on the dedicated control worker so it
/// never blocks behind in-flight turns, polls, or slow `Ask` requests.
pub(crate) fn cancel_task(task_id: String) {
    let clicked_at = Instant::now();
    let target = {
        let guard = SESSION.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|session| {
            (
                session.recording_id.clone(),
                Arc::clone(&session.sync),
                session.control_tx.clone(),
            )
        })
    };
    if let Some((recording_id, sync, control_tx)) = target {
        sync.mark_task_cancelled(&task_id);
        update_state(&recording_id, |snap| {
            snap.active_tasks.retain(|t| t.id != task_id);
        });
        let optimistic_render_ms = duration_ms(clicked_at.elapsed());
        let _ = control_tx.send(ControlCommand::CancelTask(
            task_id,
            clicked_at,
            optimistic_render_ms,
        ));
    } else {
        let mut removed = false;
        {
            let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(snap) = guard.as_mut() {
                let before = snap.active_tasks.len();
                snap.active_tasks.retain(|t| t.id != task_id);
                removed = snap.active_tasks.len() != before;
            }
        }
        if removed {
            wake();
        }
    }
}

pub(crate) fn send_feedback(event_seq: u64, helpful: bool) {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = session.tx.send(Command::Feedback(event_seq, helpful));
    }
}

pub(crate) fn refresh_prep() {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if let Some(snap) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            snap.prep_loading = true;
            snap.error = None;
        }
        let _ = session.tx.send(Command::RefreshPrep(Instant::now()));
        wake();
    }
}

#[derive(Clone)]
struct LiveSessionMeta {
    recording_id: String,
    recording_started_ms: u64,
    started_at: Instant,
    title: String,
    attendees: Vec<String>,
    occurrence_start_ms: Option<u64>,
    uid_hash: Option<String>,
    call_hash: Option<String>,
}

struct InFlightAsk {
    id: u64,
    enqueued_at: Instant,
    first_token_at: Option<Instant>,
    rendered_at: Option<Instant>,
    acked: bool,
}

struct SyncInner {
    cursor: u64,
    seen_seqs: HashSet<u64>,
    cancelled_task_ids: HashSet<String>,
    next_ask_id: u64,
    in_flight_asks: VecDeque<InFlightAsk>,
    current_prep: Option<PrepSheet>,
    prep_sent: bool,
    last_heartbeat_ms: u64,
}

/// Shared synchronization state across the turn loop, dedicated Ask/Cancel
/// workers, and the live SSE stream reader.
///
/// Lock order invariant: always acquire `inner` before `STATE`, never `STATE`
/// before `inner`, and never hold either lock while calling `wake()` or doing
/// network I/O.
struct LiveSyncState {
    recording_id: String,
    recording_started_ms: u64,
    sse_connected: AtomicBool,
    inner: Mutex<SyncInner>,
}

impl LiveSyncState {
    fn new(recording_id: String, recording_started_ms: u64) -> Self {
        Self {
            recording_id,
            recording_started_ms,
            sse_connected: AtomicBool::new(false),
            inner: Mutex::new(SyncInner {
                cursor: 0,
                seen_seqs: HashSet::new(),
                cancelled_task_ids: HashSet::new(),
                next_ask_id: 1,
                in_flight_asks: VecDeque::new(),
                current_prep: None,
                prep_sent: false,
                last_heartbeat_ms: now_ms(),
            }),
        }
    }

    fn cursor(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).cursor
    }

    fn is_sse_connected(&self) -> bool {
        self.sse_connected.load(Ordering::Acquire)
    }

    fn set_sse_connected(&self, connected: bool) {
        self.sse_connected.store(connected, Ordering::Release);
    }

    fn mark_task_cancelled(&self, task_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancelled_task_ids
            .insert(task_id.to_owned());
    }

    fn set_prep(&self, sheet: PrepSheet) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.current_prep = Some(sheet);
        inner.prep_sent = false;
    }

    fn pending_prep_if_unsent(&self) -> Option<PrepSheet> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.prep_sent {
            None
        } else {
            inner.current_prep.clone()
        }
    }

    fn mark_prep_sent(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.current_prep.is_some() {
            inner.prep_sent = true;
        }
    }

    fn touch_heartbeat(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_heartbeat_ms = now_ms();
    }

    fn heartbeat_due(&self) -> bool {
        let last = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_heartbeat_ms;
        now_ms().saturating_sub(last) >= HEARTBEAT_INTERVAL_MS
    }

    fn register_ask(&self, enqueued_at: Instant) -> u64 {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let id = inner.next_ask_id;
        inner.next_ask_id = inner.next_ask_id.wrapping_add(1).max(1);
        while inner.in_flight_asks.len() >= MAX_PENDING_ASKS {
            inner.in_flight_asks.pop_front();
        }
        inner.in_flight_asks.push_back(InFlightAsk {
            id,
            enqueued_at,
            first_token_at: None,
            rendered_at: None,
            acked: false,
        });
        id
    }

    fn finish_ask_http(
        &self,
        ask_id: u64,
        outcome: Option<&TurnOutcome>,
        queue_wait_ms: f64,
        telemetry: &Emitter,
    ) {
        let beacon_to_emit = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(pos) = inner.in_flight_asks.iter().position(|a| a.id == ask_id) else {
                return;
            };
            let Some(outcome) = outcome else {
                inner.in_flight_asks.remove(pos);
                return;
            };
            if let Some(rendered_at) = inner.in_flight_asks[pos].rendered_at {
                let ask = inner.in_flight_asks.remove(pos).unwrap();
                let first_render_ms =
                    duration_ms(rendered_at.saturating_duration_since(ask.enqueued_at));
                let mut beacon = live_beacon(
                    &self.recording_id,
                    Some(queue_wait_ms),
                    Some(outcome.ack_ms),
                    Some(first_render_ms),
                    Some(outcome.payload_bytes),
                );
                beacon.first_token_ms = ask
                    .first_token_at
                    .map(|t| duration_ms(t.saturating_duration_since(ask.enqueued_at)));
                Some((outcome.member.clone(), beacon))
            } else {
                inner.in_flight_asks[pos].acked = true;
                let beacon = live_beacon(
                    &self.recording_id,
                    Some(queue_wait_ms),
                    Some(outcome.ack_ms),
                    None,
                    Some(outcome.payload_bytes),
                );
                Some((outcome.member.clone(), beacon))
            }
        };

        if let Some((member, beacon)) = beacon_to_emit {
            telemetry.emit(member, beacon);
        }
    }

    fn apply_ask_delta(&self, delta: AskDeltaWire, cancelled: &AtomicBool) {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        if !delta.text.trim().is_empty() {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ask) = inner
                .in_flight_asks
                .iter_mut()
                .find(|a| a.first_token_at.is_none())
            {
                ask.first_token_at = Some(Instant::now());
            }
        }
        update_state(&self.recording_id, |snap| {
            if delta.done {
                if delta.text.trim().is_empty() {
                    snap.streaming_ask = None;
                } else if let Some(existing) = snap.streaming_ask.as_mut() {
                    existing.text = delta.text;
                    if !delta.question.trim().is_empty() {
                        existing.question = delta.question;
                    }
                }
            } else {
                snap.streaming_ask = Some(StreamingAsk {
                    question: delta.question,
                    text: delta.text,
                });
            }
        });
    }

    fn apply_wire_events(
        &self,
        events: Vec<LiveEventWire>,
        active_tasks: Vec<ActiveTask>,
        next_seq: Option<u64>,
        member: &str,
        telemetry: &Emitter,
        cancelled: &AtomicBool,
    ) -> usize {
        if cancelled.load(Ordering::Acquire) {
            return 0;
        }
        let mut completed_async_asks: Vec<(f64, Option<f64>)> = Vec::new();
        let new_answers = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ns) = next_seq
                && ns > inner.cursor
            {
                inner.cursor = ns;
            }
            let mut new_cards = Vec::new();
            for ev in events {
                if ev.seq > inner.cursor {
                    inner.cursor = ev.seq;
                }
                if !inner.seen_seqs.insert(ev.seq) {
                    continue;
                }
                if let Some(card) = wire_event_to_card(ev) {
                    new_cards.push(card);
                }
            }
            let new_answers = new_cards
                .iter()
                .filter(|card| card.kind == CardKind::Answer)
                .count();
            let filtered_tasks: Vec<ActiveTask> = active_tasks
                .into_iter()
                .filter(|t| {
                    (t.status == "stabilizing" || t.status == "running")
                        && !inner.cancelled_task_ids.contains(&t.id)
                })
                .collect();

            if new_answers > 0 {
                let now = Instant::now();
                let mut remaining = new_answers;
                let mut idx = 0;
                while remaining > 0 && idx < inner.in_flight_asks.len() {
                    if inner.in_flight_asks[idx].rendered_at.is_some() {
                        idx += 1;
                        continue;
                    }
                    if inner.in_flight_asks[idx].acked {
                        let ask = inner.in_flight_asks.remove(idx).unwrap();
                        let first_render_ms =
                            duration_ms(now.saturating_duration_since(ask.enqueued_at));
                        let first_token_ms = ask
                            .first_token_at
                            .map(|t| duration_ms(t.saturating_duration_since(ask.enqueued_at)));
                        completed_async_asks.push((first_render_ms, first_token_ms));
                    } else {
                        inner.in_flight_asks[idx].rendered_at = Some(now);
                        idx += 1;
                    }
                    remaining -= 1;
                }
            }

            {
                let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(snap) = guard.as_mut()
                    && snap.recording_id.as_deref() == Some(self.recording_id.as_str())
                {
                    snap.error = None;
                    snap.active_tasks = filtered_tasks;
                    if new_answers > 0 {
                        snap.streaming_ask = None;
                        snap.asking = false;
                    }
                    if !new_cards.is_empty() {
                        snap.cards.extend(new_cards);
                        snap.cards.sort_by_key(|c| c.seq);
                        if snap.cards.len() > 24 {
                            let drop_n = snap.cards.len() - 24;
                            snap.cards.drain(0..drop_n);
                        }
                    }
                }
            }

            new_answers
        };

        wake();

        for (first_render_ms, first_token_ms) in completed_async_asks {
            let mut beacon =
                live_beacon(&self.recording_id, None, None, Some(first_render_ms), None);
            beacon.first_token_ms = first_token_ms;
            telemetry.emit(member, beacon);
        }

        new_answers
    }
}

fn enqueue_live(pending: &mut VecDeque<Command>, command: Command) {
    match command {
        Command::Stop => pending.push_front(Command::Stop),
        #[cfg(test)]
        Command::Ask(..) | Command::CancelTask(..) => {
            let pos = pending
                .iter()
                .position(|q| {
                    !matches!(
                        q,
                        Command::Stop | Command::Ask(..) | Command::CancelTask(..)
                    )
                })
                .unwrap_or(pending.len());
            pending.insert(pos, command);
        }
        Command::Provisional(turn) => {
            if let Some(slot) = pending
                .iter_mut()
                .find(|q| matches!(q, Command::Provisional(..)))
            {
                *slot = Command::Provisional(turn);
            } else {
                pending.push_back(Command::Provisional(turn));
            }
        }
        Command::Speakers(speakers) => {
            if let Some(slot) = pending
                .iter_mut()
                .find(|q| matches!(q, Command::Speakers(..)))
            {
                *slot = Command::Speakers(speakers);
            } else {
                let pos = pending
                    .iter()
                    .position(|q| matches!(q, Command::Entries(..) | Command::Provisional(..)))
                    .unwrap_or(pending.len());
                pending.insert(pos, Command::Speakers(speakers));
            }
        }
        Command::Entries(entries) => {
            if let Some(slot) = pending
                .iter_mut()
                .find(|q| matches!(q, Command::Entries(..)))
            {
                *slot = Command::Entries(entries);
            } else {
                let pos = pending
                    .iter()
                    .position(|q| matches!(q, Command::Provisional(..)))
                    .unwrap_or(pending.len());
                pending.insert(pos, Command::Entries(entries));
            }
        }
        other => pending.push_back(other),
    }
}

#[cfg(test)]
fn run_worker<F>(
    meta: LiveSessionMeta,
    rx: Receiver<Command>,
    cancelled: Arc<AtomicBool>,
    poll_interval: Duration,
    telemetry: Emitter,
    get_client: F,
) where
    F: Fn() -> Option<Client> + Send + Sync + 'static,
{
    let sync = Arc::new(LiveSyncState::new(
        meta.recording_id.clone(),
        meta.recording_started_ms,
    ));
    let (ask_tx, ask_rx) = mpsc::channel();
    let (control_tx, control_rx) = mpsc::channel();
    run_session(
        meta,
        sync,
        rx,
        ask_tx,
        ask_rx,
        control_tx,
        control_rx,
        cancelled,
        poll_interval,
        Duration::from_millis(20),
        telemetry,
        get_client,
    );
}

#[allow(clippy::too_many_arguments)]
fn run_session<F>(
    mut meta: LiveSessionMeta,
    sync: Arc<LiveSyncState>,
    rx: Receiver<Command>,
    ask_tx: Sender<AskCommand>,
    ask_rx: Receiver<AskCommand>,
    control_tx: Sender<ControlCommand>,
    control_rx: Receiver<ControlCommand>,
    cancelled: Arc<AtomicBool>,
    poll_interval: Duration,
    sse_initial_backoff: Duration,
    telemetry: Emitter,
    get_client: F,
) where
    F: Fn() -> Option<Client> + Send + Sync + 'static,
{
    let clients = Arc::new(SharedClientCache::new(get_client));

    let prep_handle = {
        let prep_meta = meta.clone();
        let prep_sync = Arc::clone(&sync);
        let prep_clients = Arc::clone(&clients);
        let prep_cancelled = Arc::clone(&cancelled);
        let prep_tel = telemetry.clone();
        std::thread::Builder::new()
            .name("hex-live-prep".into())
            .spawn(move || {
                if let Some(sheet) = apply_prep(
                    &prep_meta,
                    false,
                    prep_meta.started_at,
                    &prep_cancelled,
                    &prep_tel,
                    &prep_clients,
                ) {
                    prep_sync.set_prep(sheet);
                }
            })
            .ok()
    };

    let ask_handle = {
        let ask_sync = Arc::clone(&sync);
        let ask_clients = Arc::clone(&clients);
        let ask_cancelled = Arc::clone(&cancelled);
        let ask_tel = telemetry.clone();
        std::thread::Builder::new()
            .name("hex-live-ask".into())
            .spawn(move || {
                run_ask_worker(ask_rx, ask_sync, ask_clients, ask_cancelled, ask_tel);
            })
            .ok()
    };

    let control_handle = {
        let ctrl_sync = Arc::clone(&sync);
        let ctrl_clients = Arc::clone(&clients);
        let ctrl_cancelled = Arc::clone(&cancelled);
        let ctrl_tel = telemetry.clone();
        std::thread::Builder::new()
            .name("hex-live-control".into())
            .spawn(move || {
                run_control_worker(
                    control_rx,
                    ctrl_sync,
                    ctrl_clients,
                    ctrl_cancelled,
                    ctrl_tel,
                );
            })
            .ok()
    };

    let sse_handle = {
        let sse_sync = Arc::clone(&sync);
        let sse_clients = Arc::clone(&clients);
        let sse_cancelled = Arc::clone(&cancelled);
        let sse_tel = telemetry.clone();
        std::thread::Builder::new()
            .name("hex-live-sse".into())
            .spawn(move || {
                run_sse_worker(
                    sse_sync,
                    sse_clients,
                    sse_cancelled,
                    sse_tel,
                    sse_initial_backoff,
                );
            })
            .ok()
    };

    let mut sent_turns: usize = 0;
    let mut speakers = Speakers::default();
    let mut last_provisional_by_speaker: HashMap<String, String> = HashMap::new();
    let mut pending: VecDeque<Command> = VecDeque::new();

    loop {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        while let Ok(cmd) = rx.try_recv() {
            enqueue_live(&mut pending, cmd);
        }
        let next = match pending.pop_front() {
            Some(cmd) => Some(cmd),
            None => match rx.recv_timeout(poll_interval) {
                Ok(cmd) => {
                    enqueue_live(&mut pending, cmd);
                    while let Ok(more) = rx.try_recv() {
                        enqueue_live(&mut pending, more);
                    }
                    pending.pop_front()
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => None,
            },
        };
        match next {
            Some(Command::Stop) => break,
            Some(Command::Retitle(next)) => {
                meta.title = next;
            }
            Some(Command::RefreshPrep(enqueued_at)) => {
                if let Some(prep) =
                    apply_prep(&meta, true, enqueued_at, &cancelled, &telemetry, &clients)
                {
                    sync.set_prep(prep);
                }
            }
            #[cfg(test)]
            Some(Command::Ask(question, enqueued_at)) => {
                let _ = ask_tx.send(AskCommand::Ask(question, enqueued_at));
            }
            #[cfg(test)]
            Some(Command::CancelTask(task_id)) => {
                sync.mark_task_cancelled(&task_id);
                update_state(&meta.recording_id, |snap| {
                    snap.active_tasks.retain(|t| t.id != task_id);
                });
                let _ = control_tx.send(ControlCommand::CancelTask(task_id, Instant::now(), 0.0));
            }
            Some(Command::Speakers(next)) => {
                speakers = next;
            }
            Some(Command::Entries(entries)) => {
                if entries.len() <= sent_turns {
                    continue;
                }
                let delta = build_turns(&entries[sent_turns..], sent_turns, &speakers);
                if delta.is_empty() {
                    sent_turns = entries.len();
                    continue;
                }
                let prep = sync.pending_prep_if_unsent();
                if send_turn(
                    &sync,
                    TurnRequestWire {
                        turns: delta,
                        provisional: None,
                        ask: None,
                        heartbeat_only: None,
                        prep,
                        cancel_task_id: None,
                        sent_at_ms: Some(now_ms()),
                        recording_started_ms: Some(meta.recording_started_ms),
                    },
                    None,
                    &cancelled,
                    &clients,
                    &telemetry,
                )
                .is_some()
                {
                    sent_turns = entries.len();
                    sync.touch_heartbeat();
                    sync.mark_prep_sent();
                }
            }
            Some(Command::Provisional(turn)) => {
                if last_provisional_by_speaker
                    .get(&turn.speaker)
                    .is_some_and(|prev| prev == &turn.text)
                {
                    continue;
                }
                last_provisional_by_speaker.insert(turn.speaker.clone(), turn.text.clone());
                let prep = sync.pending_prep_if_unsent();
                if send_turn(
                    &sync,
                    TurnRequestWire {
                        turns: Vec::new(),
                        provisional: Some(turn),
                        ask: None,
                        heartbeat_only: None,
                        prep,
                        cancel_task_id: None,
                        sent_at_ms: Some(now_ms()),
                        recording_started_ms: Some(meta.recording_started_ms),
                    },
                    None,
                    &cancelled,
                    &clients,
                    &telemetry,
                )
                .is_some()
                {
                    sync.touch_heartbeat();
                    sync.mark_prep_sent();
                }
            }
            Some(Command::Feedback(event_seq, helpful)) => {
                post_feedback(&meta.recording_id, event_seq, helpful, &cancelled, &clients);
            }
            None => {
                if !sync.is_sse_connected() {
                    poll_events(&sync, &cancelled, &clients, &telemetry);
                }
                if sync.heartbeat_due()
                    && send_turn(
                        &sync,
                        TurnRequestWire {
                            turns: Vec::new(),
                            provisional: None,
                            ask: None,
                            heartbeat_only: Some(true),
                            prep: None,
                            cancel_task_id: None,
                            sent_at_ms: Some(now_ms()),
                            recording_started_ms: Some(meta.recording_started_ms),
                        },
                        None,
                        &cancelled,
                        &clients,
                        &telemetry,
                    )
                    .is_some()
                {
                    sync.touch_heartbeat();
                }
            }
        }
    }

    let _ = ask_tx.send(AskCommand::Stop);
    let _ = control_tx.send(ControlCommand::Stop);
    drop(ask_tx);
    drop(control_tx);
    if let Some(handle) = ask_handle {
        let _ = handle.join();
    }
    if let Some(handle) = control_handle {
        let _ = handle.join();
    }
    if let Some(handle) = prep_handle {
        let _ = handle.join();
    }
    if let Some(handle) = sse_handle {
        let _ = handle.join();
    }
}

fn run_ask_worker<F>(
    rx: Receiver<AskCommand>,
    sync: Arc<LiveSyncState>,
    clients: Arc<SharedClientCache<F>>,
    cancelled: Arc<AtomicBool>,
    telemetry: Emitter,
) where
    F: Fn() -> Option<Client> + Send + Sync + 'static,
{
    while !cancelled.load(Ordering::Acquire) {
        let cmd = match rx.recv() {
            Ok(cmd) => cmd,
            Err(_) => break,
        };
        match cmd {
            AskCommand::Stop => break,
            AskCommand::Ask(question, enqueued_at) => {
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                let queue_wait_ms = duration_ms(enqueued_at.elapsed());
                let ask_id = sync.register_ask(enqueued_at);
                let prep = sync.pending_prep_if_unsent();
                let outcome = send_turn(
                    &sync,
                    TurnRequestWire {
                        turns: Vec::new(),
                        provisional: None,
                        ask: Some(question),
                        heartbeat_only: None,
                        prep,
                        cancel_task_id: None,
                        sent_at_ms: Some(now_ms()),
                        recording_started_ms: Some(sync.recording_started_ms),
                    },
                    Some(enqueued_at),
                    &cancelled,
                    &clients,
                    &telemetry,
                );
                update_state(&sync.recording_id, |snap| {
                    snap.asking = false;
                    if outcome.is_none() {
                        snap.streaming_ask = None;
                    }
                });
                if outcome.is_some() {
                    sync.touch_heartbeat();
                    sync.mark_prep_sent();
                }
                sync.finish_ask_http(ask_id, outcome.as_ref(), queue_wait_ms, &telemetry);
            }
        }
    }
}

fn run_control_worker<F>(
    rx: Receiver<ControlCommand>,
    sync: Arc<LiveSyncState>,
    clients: Arc<SharedClientCache<F>>,
    cancelled: Arc<AtomicBool>,
    telemetry: Emitter,
) where
    F: Fn() -> Option<Client> + Send + Sync + 'static,
{
    while !cancelled.load(Ordering::Acquire) {
        let cmd = match rx.recv() {
            Ok(cmd) => cmd,
            Err(_) => break,
        };
        match cmd {
            ControlCommand::Stop => break,
            ControlCommand::CancelTask(task_id, enqueued_at, optimistic_render_ms) => {
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                let queue_wait_ms = duration_ms(enqueued_at.elapsed());
                if let Some(outcome) = send_turn(
                    &sync,
                    TurnRequestWire {
                        turns: Vec::new(),
                        provisional: None,
                        ask: None,
                        heartbeat_only: None,
                        prep: None,
                        cancel_task_id: Some(task_id),
                        sent_at_ms: Some(now_ms()),
                        recording_started_ms: Some(sync.recording_started_ms),
                    },
                    Some(enqueued_at),
                    &cancelled,
                    &clients,
                    &telemetry,
                ) {
                    sync.touch_heartbeat();
                    telemetry.emit(
                        outcome.member,
                        live_beacon(
                            &sync.recording_id,
                            Some(queue_wait_ms),
                            Some(outcome.ack_ms),
                            Some(optimistic_render_ms),
                            Some(outcome.payload_bytes),
                        ),
                    );
                }
            }
        }
    }
}

fn update_state(recording_id: &str, f: impl FnOnce(&mut Snapshot)) {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(snap) = guard.as_mut()
        && snap.recording_id.as_deref() == Some(recording_id)
    {
        f(snap);
    }
    drop(guard);
    wake();
}
