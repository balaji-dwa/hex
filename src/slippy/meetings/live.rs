//! Live in-call meeting assistant client for Hex (macOS Dev lab).
//! Talks to the configured Team sign-in backend (`Production` or `Local`):
//! - `POST /meetings/live/prep`
//! - `POST /meetings/live/{recordingId}/turn`
//! - `GET  /meetings/live/{recordingId}/events?after={seq}`
//! - `POST /meetings/live/{recordingId}/feedback`

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::meeting::{MeetingSource, TranscriptEntry};
use crate::slippy::telemetry::{Emitter, duration_ms, live_beacon};
use crate::team_auth::{Client, now_ms};

#[cfg(test)]
mod tests;

const POLL_INTERVAL: Duration = Duration::from_millis(800);
const MAX_PENDING_ASKS: usize = 16;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrepBullet {
    pub section: String,
    pub text: String,
    #[serde(default)]
    pub priority: u8,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrepSheet {
    #[serde(default)]
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub as_of_ms: u64,
    #[serde(default)]
    pub word_count: usize,
    #[serde(default)]
    pub cap_words: usize,
    #[serde(default)]
    pub empty_reason: Option<String>,
    #[serde(default)]
    pub bullets: Vec<PrepBullet>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ActiveTask {
    pub id: String,
    pub topic: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CardKind {
    Whisper,
    Answer,
    Finding,
    PdfReady,
}

#[derive(Clone, Debug)]
pub(crate) struct LiveCard {
    pub seq: u64,
    pub kind: CardKind,
    pub question: Option<String>,
    pub text: String,
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot {
    pub recording_id: Option<String>,
    pub title: String,
    pub prep: Option<PrepSheet>,
    pub prep_loading: bool,
    pub cards: Vec<LiveCard>,
    pub active_tasks: Vec<ActiveTask>,
    pub asking: bool,
    pub error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LiveEventWire {
    seq: u64,
    kind: String,
    #[serde(default)]
    payload: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TurnResponseWire {
    #[serde(default)]
    events: Vec<LiveEventWire>,
    #[serde(default)]
    active_tasks: Vec<ActiveTask>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventsResponseWire {
    #[serde(default)]
    next_seq: u64,
    #[serde(default)]
    events: Vec<LiveEventWire>,
    #[serde(default)]
    active_tasks: Vec<ActiveTask>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnWire {
    id: String,
    start_ms: u64,
    end_ms: u64,
    speaker: String,
    text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnRequestWire {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    turns: Vec<TurnWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provisional: Option<TurnWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ask: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    heartbeat_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prep: Option<PrepSheet>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cancel_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sent_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recording_started_ms: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PrepRequestWire {
    recording_id: String,
    title: String,
    attendees: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uid_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    call_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    occurrence_start_ms: Option<u64>,
    force_refresh: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FeedbackRequestWire {
    event_seq: u64,
    helpful: bool,
}

enum Command {
    Entries(Arc<[TranscriptEntry]>),
    Provisional(TurnWire),
    Ask(String, Instant),
    CancelTask(String),
    Feedback(u64, bool),
    RefreshPrep(Instant),
    Retitle(String),
    Stop,
}

struct Session {
    local_id: String,
    recording_id: String,
    tx: Sender<Command>,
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
    let (tx, rx) = mpsc::channel();
    {
        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(Snapshot {
            recording_id: Some(recording_id.clone()),
            title: title.clone(),
            prep: None,
            prep_loading: true,
            cards: Vec::new(),
            active_tasks: Vec::new(),
            asking: false,
            error: None,
        });
    }
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(Session {
        local_id,
        recording_id: recording_id.clone(),
        tx,
        cancelled,
    });
    wake();

    let _ = std::thread::Builder::new()
        .name("hex-live-meeting".into())
        .spawn(move || {
            run_worker(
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
                rx,
                worker_cancelled,
                POLL_INTERVAL,
                telemetry,
                || Client::configured().ok(),
            )
        });
}

pub(crate) fn stop() {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).take() {
        session.cancelled.store(true, Ordering::Release);
        let _ = session.tx.send(Command::Stop);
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
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if let Some(snap) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            snap.asking = true;
            snap.error = None;
        }
        let _ = session.tx.send(Command::Ask(trimmed, Instant::now()));
        wake();
    }
}

pub(crate) fn cancel_task(task_id: String) {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = session.tx.send(Command::CancelTask(task_id));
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

fn resolve_member(client: &Client, cancelled: &AtomicBool) -> Option<String> {
    if let Some(sub) = client.stored_member_sub() {
        return Some(sub);
    }
    if client.is_loopback()
        && let Ok(crate::team_auth::RefreshOutcome::Complete(
            crate::team_auth::AuthState::SignedIn { member_sub, .. },
        )) = client.refresh_if_needed(cancelled)
    {
        return Some(member_sub);
    }
    None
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

struct LiveClientCache<F> {
    get_client: F,
    client: Option<Client>,
    member: Option<String>,
}

impl<F: Fn() -> Option<Client>> LiveClientCache<F> {
    fn new(get_client: F) -> Self {
        Self {
            get_client,
            client: None,
            member: None,
        }
    }

    fn resolve(&mut self, cancelled: &AtomicBool) -> Option<(&Client, String)> {
        if self.client.is_none() {
            self.client = (self.get_client)();
            self.member = None;
        }
        let client = self.client.as_ref()?;
        if self.member.is_none() {
            self.member = resolve_member(client, cancelled);
        }
        let member = self.member.clone()?;
        Some((client, member))
    }

    fn reset(&mut self) {
        self.client = None;
        self.member = None;
    }
}

fn enqueue_live(pending: &mut VecDeque<Command>, command: Command) {
    match command {
        Command::Stop => pending.push_front(Command::Stop),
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

const HEARTBEAT_INTERVAL_MS: u64 = 10_000;

fn run_worker<F>(
    mut meta: LiveSessionMeta,
    rx: mpsc::Receiver<Command>,
    cancelled: Arc<AtomicBool>,
    poll_interval: Duration,
    telemetry: Emitter,
    get_client: F,
) where
    F: Fn() -> Option<Client> + Send + Sync + 'static,
{
    let get_client = Arc::new(get_client);
    let mut clients = LiveClientCache::new({
        let get_client = Arc::clone(&get_client);
        move || get_client()
    });
    let mut sent_turns: usize = 0;
    let mut last_provisional: String = String::new();
    let mut cursor: u64 = 0;
    let mut seen_seqs: HashSet<u64> = HashSet::new();
    let mut prep_sent = false;
    let mut current_prep: Option<PrepSheet> = None;
    let (prep_tx, prep_rx) = mpsc::channel();
    {
        let prep_meta = meta.clone();
        let prep_cancelled = Arc::clone(&cancelled);
        let prep_tel = telemetry.clone();
        let prep_client = Arc::clone(&get_client);
        let _ = std::thread::Builder::new()
            .name("hex-live-prep".into())
            .spawn(move || {
                let mut prep_cache = LiveClientCache::new(move || prep_client());
                let sheet = apply_prep(
                    &prep_meta,
                    false,
                    prep_meta.started_at,
                    &prep_cancelled,
                    &prep_tel,
                    &mut prep_cache,
                );
                let _ = prep_tx.send(sheet);
            });
    }
    let mut last_heartbeat_ms = now_ms();
    let mut pending_asks: VecDeque<Instant> = VecDeque::new();
    let mut pending: VecDeque<Command> = VecDeque::new();

    loop {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        if let Ok(Some(sheet)) = prep_rx.try_recv() {
            current_prep = Some(sheet);
            prep_sent = false;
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
        if let Ok(Some(sheet)) = prep_rx.try_recv() {
            current_prep = Some(sheet);
            prep_sent = false;
        }
        match next {
            Some(Command::Stop) => break,
            Some(Command::Retitle(next)) => {
                meta.title = next;
            }
            Some(Command::RefreshPrep(enqueued_at)) => {
                if let Some(prep) = apply_prep(
                    &meta,
                    true,
                    enqueued_at,
                    &cancelled,
                    &telemetry,
                    &mut clients,
                ) {
                    current_prep = Some(prep);
                    prep_sent = false;
                }
            }
            Some(Command::Entries(entries)) => {
                if entries.len() <= sent_turns {
                    continue;
                }
                let delta = build_turns(&entries[sent_turns..], sent_turns);
                if delta.is_empty() {
                    sent_turns = entries.len();
                    continue;
                }
                let prep = if !prep_sent {
                    current_prep.clone()
                } else {
                    None
                };
                if let Some(outcome) = send_turn(
                    &meta.recording_id,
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
                    &mut cursor,
                    &mut seen_seqs,
                    &cancelled,
                    &mut clients,
                ) {
                    sent_turns = entries.len();
                    last_heartbeat_ms = now_ms();
                    if current_prep.is_some() {
                        prep_sent = true;
                    }
                    complete_pending_asks(
                        &mut pending_asks,
                        outcome.new_answers,
                        &outcome.member,
                        &meta.recording_id,
                        &telemetry,
                    );
                }
            }
            Some(Command::Provisional(turn)) => {
                if turn.text == last_provisional {
                    continue;
                }
                last_provisional = turn.text.clone();
                let prep = if !prep_sent {
                    current_prep.clone()
                } else {
                    None
                };
                if let Some(outcome) = send_turn(
                    &meta.recording_id,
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
                    &mut cursor,
                    &mut seen_seqs,
                    &cancelled,
                    &mut clients,
                ) {
                    last_heartbeat_ms = now_ms();
                    if current_prep.is_some() {
                        prep_sent = true;
                    }
                    complete_pending_asks(
                        &mut pending_asks,
                        outcome.new_answers,
                        &outcome.member,
                        &meta.recording_id,
                        &telemetry,
                    );
                }
            }
            Some(Command::Ask(question, enqueued_at)) => {
                let queue_wait_ms = duration_ms(enqueued_at.elapsed());
                let prep = if !prep_sent {
                    current_prep.clone()
                } else {
                    None
                };
                let outcome = send_turn(
                    &meta.recording_id,
                    TurnRequestWire {
                        turns: Vec::new(),
                        provisional: None,
                        ask: Some(question),
                        heartbeat_only: None,
                        prep,
                        cancel_task_id: None,
                        sent_at_ms: Some(now_ms()),
                        recording_started_ms: Some(meta.recording_started_ms),
                    },
                    Some(enqueued_at),
                    &mut cursor,
                    &mut seen_seqs,
                    &cancelled,
                    &mut clients,
                );
                update_state(&meta.recording_id, |snap| {
                    snap.asking = false;
                });
                if let Some(outcome) = outcome {
                    last_heartbeat_ms = now_ms();
                    if current_prep.is_some() {
                        prep_sent = true;
                    }
                    if outcome.new_answers > 0 {
                        let first_render_ms = duration_ms(enqueued_at.elapsed());
                        telemetry.emit(
                            outcome.member.clone(),
                            live_beacon(
                                &meta.recording_id,
                                Some(queue_wait_ms),
                                Some(outcome.ack_ms),
                                Some(first_render_ms),
                                Some(outcome.payload_bytes),
                            ),
                        );
                        if outcome.new_answers > 1 {
                            complete_pending_asks(
                                &mut pending_asks,
                                outcome.new_answers - 1,
                                &outcome.member,
                                &meta.recording_id,
                                &telemetry,
                            );
                        }
                    } else {
                        telemetry.emit(
                            outcome.member,
                            live_beacon(
                                &meta.recording_id,
                                Some(queue_wait_ms),
                                Some(outcome.ack_ms),
                                None,
                                Some(outcome.payload_bytes),
                            ),
                        );
                        if pending_asks.len() >= MAX_PENDING_ASKS {
                            pending_asks.pop_front();
                        }
                        pending_asks.push_back(enqueued_at);
                    }
                }
            }
            Some(Command::CancelTask(task_id)) => {
                if let Some(outcome) = send_turn(
                    &meta.recording_id,
                    TurnRequestWire {
                        turns: Vec::new(),
                        provisional: None,
                        ask: None,
                        heartbeat_only: None,
                        prep: None,
                        cancel_task_id: Some(task_id),
                        sent_at_ms: Some(now_ms()),
                        recording_started_ms: Some(meta.recording_started_ms),
                    },
                    None,
                    &mut cursor,
                    &mut seen_seqs,
                    &cancelled,
                    &mut clients,
                ) {
                    complete_pending_asks(
                        &mut pending_asks,
                        outcome.new_answers,
                        &outcome.member,
                        &meta.recording_id,
                        &telemetry,
                    );
                }
            }
            Some(Command::Feedback(event_seq, helpful)) => {
                post_feedback(
                    &meta.recording_id,
                    event_seq,
                    helpful,
                    &cancelled,
                    &mut clients,
                );
            }
            None => {
                if let Some((member, new_answers)) = poll_events(
                    &meta.recording_id,
                    &mut cursor,
                    &mut seen_seqs,
                    &cancelled,
                    &mut clients,
                ) {
                    complete_pending_asks(
                        &mut pending_asks,
                        new_answers,
                        &member,
                        &meta.recording_id,
                        &telemetry,
                    );
                }
                if now_ms().saturating_sub(last_heartbeat_ms) >= HEARTBEAT_INTERVAL_MS
                    && let Some(outcome) = send_turn(
                        &meta.recording_id,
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
                        &mut cursor,
                        &mut seen_seqs,
                        &cancelled,
                        &mut clients,
                    )
                {
                    last_heartbeat_ms = now_ms();
                    complete_pending_asks(
                        &mut pending_asks,
                        outcome.new_answers,
                        &outcome.member,
                        &meta.recording_id,
                        &telemetry,
                    );
                }
            }
        }
    }
}

fn complete_pending_asks(
    pending_asks: &mut VecDeque<Instant>,
    new_answers: usize,
    member: &str,
    recording_id: &str,
    telemetry: &Emitter,
) {
    if new_answers == 0 || pending_asks.is_empty() {
        return;
    }
    let now = Instant::now();
    for _ in 0..new_answers {
        let Some(enqueued_at) = pending_asks.pop_front() else {
            break;
        };
        telemetry.emit(
            member,
            live_beacon(
                recording_id,
                None,
                None,
                Some(duration_ms(now.saturating_duration_since(enqueued_at))),
                None,
            ),
        );
    }
}

fn apply_prep<F: Fn() -> Option<Client>>(
    meta: &LiveSessionMeta,
    force_refresh: bool,
    enqueued_at: Instant,
    cancelled: &AtomicBool,
    telemetry: &Emitter,
    clients: &mut LiveClientCache<F>,
) -> Option<PrepSheet> {
    if let Some(res) = fetch_prep(meta, force_refresh, enqueued_at, cancelled, clients) {
        let copy = res.prep.clone();
        update_state(&meta.recording_id, |snap| {
            snap.prep = Some(res.prep);
            snap.prep_loading = false;
        });
        let first_render_ms = duration_ms(enqueued_at.elapsed());
        telemetry.emit(
            res.member,
            live_beacon(
                &meta.recording_id,
                Some(res.queue_wait_ms),
                Some(res.ack_ms),
                Some(first_render_ms),
                Some(res.payload_bytes),
            ),
        );
        Some(copy)
    } else {
        update_state(&meta.recording_id, |snap| {
            snap.prep_loading = false;
        });
        None
    }
}

fn build_turns(slice: &[TranscriptEntry], offset: usize) -> Vec<TurnWire> {
    slice
        .iter()
        .enumerate()
        .filter_map(|(i, entry)| {
            let text = entry.text.trim();
            if text.is_empty() {
                return None;
            }
            let speaker = match entry.source {
                MeetingSource::Microphone => "You".to_owned(),
                MeetingSource::System => match entry.speaker {
                    Some(ref id) => format!("Speaker {id}"),
                    None => "Remote".to_owned(),
                },
            };
            Some(TurnWire {
                id: format!("t{}", offset + i + 1),
                start_ms: entry.start_ms,
                end_ms: entry.end_ms,
                speaker,
                text: text.to_owned(),
            })
        })
        .collect()
}

fn post_end(recording_id: &str) {
    let Ok(client) = Client::configured() else {
        return;
    };
    let cancelled = AtomicBool::new(false);
    let Some(member) = resolve_member(&client, &cancelled) else {
        return;
    };
    let path = format!("/meetings/live/{recording_id}/end");
    let _ = client.send_authorized(&member, &path, Some(b"{}"), &cancelled);
}

struct PrepResult {
    prep: PrepSheet,
    member: String,
    queue_wait_ms: f64,
    ack_ms: f64,
    payload_bytes: u64,
}

struct TurnOutcome {
    member: String,
    ack_ms: f64,
    payload_bytes: u64,
    new_answers: usize,
}

fn fetch_prep<F: Fn() -> Option<Client>>(
    meta: &LiveSessionMeta,
    force_refresh: bool,
    enqueued_at: Instant,
    cancelled: &AtomicBool,
    clients: &mut LiveClientCache<F>,
) -> Option<PrepResult> {
    let queue_wait_ms = duration_ms(enqueued_at.elapsed());
    let (client, member) = clients.resolve(cancelled)?;
    let body = serde_json::to_vec(&PrepRequestWire {
        recording_id: meta.recording_id.clone(),
        title: if meta.title.trim().is_empty() {
            "Live meeting".into()
        } else {
            meta.title.trim().to_owned()
        },
        attendees: meta.attendees.clone(),
        uid_hash: meta.uid_hash.clone(),
        call_hash: meta.call_hash.clone(),
        occurrence_start_ms: meta.occurrence_start_ms,
        force_refresh,
    })
    .ok()?;
    let payload_bytes = body.len() as u64;
    let Ok(mut response) =
        client.send_authorized(&member, "/meetings/live/prep", Some(&body), cancelled)
    else {
        clients.reset();
        return None;
    };
    if !response.status().is_success() {
        return None;
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
        .ok()?;
    let ack_ms = duration_ms(enqueued_at.elapsed());
    let prep = serde_json::from_slice::<PrepSheet>(&bytes).ok()?;
    Some(PrepResult {
        prep,
        member,
        queue_wait_ms,
        ack_ms,
        payload_bytes,
    })
}

fn send_turn<F: Fn() -> Option<Client>>(
    recording_id: &str,
    payload: TurnRequestWire,
    enqueued_at: Option<Instant>,
    cursor: &mut u64,
    seen_seqs: &mut HashSet<u64>,
    cancelled: &AtomicBool,
    clients: &mut LiveClientCache<F>,
) -> Option<TurnOutcome> {
    let Some((client, member)) = clients.resolve(cancelled) else {
        update_state(recording_id, |snap| {
            snap.error = Some("Sign in under Labs › Team sign-in to enable live help.".into());
        });
        return None;
    };
    let body = serde_json::to_vec(&payload).ok()?;
    let payload_bytes = body.len() as u64;
    let path = format!("/meetings/live/{recording_id}/turn");
    let mut response = match client.send_authorized(&member, &path, Some(&body), cancelled) {
        Ok(resp) => resp,
        Err(_) => {
            clients.reset();
            update_state(recording_id, |snap| {
                snap.error = Some("Couldn't reach the live meeting backend.".into());
            });
            return None;
        }
    };
    if !response.status().is_success() {
        update_state(recording_id, |snap| {
            snap.error = Some(format!(
                "Backend returned HTTP {}",
                response.status().as_u16()
            ));
        });
        return None;
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
        .ok()?;
    let ack_ms = enqueued_at.map_or(0.0, |started| duration_ms(started.elapsed()));
    let parsed = serde_json::from_slice::<TurnResponseWire>(&bytes).ok()?;
    let new_answers = apply_wire_events(
        recording_id,
        parsed.events,
        parsed.active_tasks,
        cursor,
        seen_seqs,
    );
    Some(TurnOutcome {
        member,
        ack_ms,
        payload_bytes,
        new_answers,
    })
}

fn poll_events<F: Fn() -> Option<Client>>(
    recording_id: &str,
    cursor: &mut u64,
    seen_seqs: &mut HashSet<u64>,
    cancelled: &AtomicBool,
    clients: &mut LiveClientCache<F>,
) -> Option<(String, usize)> {
    let (client, member) = clients.resolve(cancelled)?;
    let path = format!("/meetings/live/{recording_id}/events?after={}", *cursor);
    let Ok(mut response) = client.send_authorized(&member, &path, None, cancelled) else {
        clients.reset();
        return None;
    };
    if !response.status().is_success() {
        return None;
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
        .ok()?;
    let parsed = serde_json::from_slice::<EventsResponseWire>(&bytes).ok()?;
    if parsed.next_seq > *cursor {
        *cursor = parsed.next_seq;
    }
    let new_answers = apply_wire_events(
        recording_id,
        parsed.events,
        parsed.active_tasks,
        cursor,
        seen_seqs,
    );
    Some((member, new_answers))
}

fn apply_wire_events(
    recording_id: &str,
    events: Vec<LiveEventWire>,
    active_tasks: Vec<ActiveTask>,
    cursor: &mut u64,
    seen_seqs: &mut HashSet<u64>,
) -> usize {
    let mut new_cards = Vec::new();
    for ev in events {
        if ev.seq > *cursor {
            *cursor = ev.seq;
        }
        if !seen_seqs.insert(ev.seq) {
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
    update_state(recording_id, |snap| {
        snap.error = None;
        snap.active_tasks = active_tasks
            .into_iter()
            .filter(|t| t.status == "stabilizing" || t.status == "running")
            .collect();
        if !new_cards.is_empty() {
            snap.cards.extend(new_cards);
            if snap.cards.len() > 24 {
                let drop_n = snap.cards.len() - 24;
                snap.cards.drain(0..drop_n);
            }
        }
    });
    new_answers
}

fn post_feedback<F: Fn() -> Option<Client>>(
    recording_id: &str,
    event_seq: u64,
    helpful: bool,
    cancelled: &AtomicBool,
    clients: &mut LiveClientCache<F>,
) {
    let Some((client, member)) = clients.resolve(cancelled) else {
        return;
    };
    let Ok(body) = serde_json::to_vec(&FeedbackRequestWire { event_seq, helpful }) else {
        return;
    };
    let path = format!("/meetings/live/{recording_id}/feedback");
    if client
        .send_authorized(&member, &path, Some(&body), cancelled)
        .is_err()
    {
        clients.reset();
    }
}

fn extract_sources(payload: &Value) -> Vec<String> {
    payload
        .get("sources")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("label").and_then(|l| l.as_str()))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .take(3)
                .collect()
        })
        .unwrap_or_default()
}

fn wire_event_to_card(ev: LiveEventWire) -> Option<LiveCard> {
    match ev.kind.as_str() {
        "whisper" => {
            let text = ev.payload.get("text")?.as_str()?.trim().to_owned();
            if text.is_empty() {
                return None;
            }
            Some(LiveCard {
                seq: ev.seq,
                kind: CardKind::Whisper,
                question: None,
                text,
                sources: extract_sources(&ev.payload),
            })
        }
        "answer" => {
            let text = ev.payload.get("text")?.as_str()?.trim().to_owned();
            if text.is_empty() {
                return None;
            }
            let question = ev
                .payload
                .get("question")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            Some(LiveCard {
                seq: ev.seq,
                kind: CardKind::Answer,
                question,
                text,
                sources: extract_sources(&ev.payload),
            })
        }
        "subagent" => {
            let sub_kind = ev
                .payload
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match sub_kind {
                "finding" => {
                    let text = ev.payload.get("text")?.as_str()?.trim().to_owned();
                    if text.is_empty() {
                        return None;
                    }
                    let topic = ev
                        .payload
                        .get("topic")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                    Some(LiveCard {
                        seq: ev.seq,
                        kind: CardKind::Finding,
                        question: topic,
                        text,
                        sources: Vec::new(),
                    })
                }
                "pdf_ready" => {
                    let filename = ev
                        .payload
                        .get("filename")
                        .and_then(|v| v.as_str())
                        .unwrap_or("research-brief.pdf");
                    Some(LiveCard {
                        seq: ev.seq,
                        kind: CardKind::PdfReady,
                        question: None,
                        text: format!("{filename} ready (attaches to #meeting-notes)"),
                        sources: Vec::new(),
                    })
                }
                _ => None,
            }
        }
        _ => None,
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
