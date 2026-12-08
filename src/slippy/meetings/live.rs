//! Live in-call meeting assistant client for Hex (macOS Dev lab).
//! Talks to the configured Team sign-in backend (`Production` or `Local`):
//! - `POST /meetings/live/prep`
//! - `POST /meetings/live/{recordingId}/turn`
//! - `GET  /meetings/live/{recordingId}/events?after={seq}`
//! - `POST /meetings/live/{recordingId}/feedback`

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::meeting::{MeetingSource, TranscriptEntry};
use crate::team_auth::{Client, now_ms};

const POLL_INTERVAL: Duration = Duration::from_millis(800);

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
    title: String,
    attendees: Vec<String>,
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
    Ask(String),
    CancelTask(String),
    Feedback(u64, bool),
    RefreshPrep,
    Retitle(String),
    Stop,
}

struct Session {
    local_id: String,
    tx: Sender<Command>,
    cancelled: Arc<AtomicBool>,
}

static STATE: Mutex<Option<Snapshot>> = Mutex::new(None);
static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static NOTIFY: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
static PREFETCHED_PREP: Mutex<Option<HashMap<String, PrepSheet>>> = Mutex::new(None);
static PREFETCH_IN_FLIGHT: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn prep_cache_key(title: &str, attendees: &[String], occurrence_start_ms: Option<u64>) -> String {
    let mut normalized: Vec<String> = attendees
        .iter()
        .map(|a| a.trim().to_lowercase())
        .filter(|a| !a.is_empty())
        .collect();
    normalized.sort();
    format!(
        "{}::{}::{}",
        title.trim().to_lowercase(),
        occurrence_start_ms.unwrap_or(0),
        normalized.join("|")
    )
}

fn take_prefetched_prep(
    title: &str,
    attendees: &[String],
    occurrence_start_ms: Option<u64>,
) -> Option<PrepSheet> {
    let key = prep_cache_key(title, attendees, occurrence_start_ms);
    let guard = PREFETCHED_PREP.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.as_ref()?;
    if let Some(exact) = map.get(&key) {
        return Some(exact.clone());
    }
    let title_lower = title.trim().to_lowercase();
    map.values()
        .find(|sheet| sheet.title.trim().to_lowercase() == title_lower)
        .cloned()
}

/// Proactively fetches a pre-call brief at T-10m (and re-fetches whenever
/// calendar sync changes title, start time, or attendees).
pub(crate) fn prefetch_upcoming(title: String, attendees: Vec<String>, occurrence_start_ms: u64) {
    if !crate::labs::team_auth_for_recording() || title.trim().is_empty() {
        return;
    }
    let key = prep_cache_key(&title, &attendees, Some(occurrence_start_ms));
    {
        let cached = PREFETCHED_PREP.lock().unwrap_or_else(|e| e.into_inner());
        if cached.as_ref().is_some_and(|map| map.contains_key(&key)) {
            return;
        }
    }
    {
        let mut inflight = PREFETCH_IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let set = inflight.get_or_insert_with(HashSet::new);
        if !set.insert(key.clone()) {
            return;
        }
    }
    let _ = std::thread::Builder::new()
        .name("hex-live-prep-prefetch".into())
        .spawn(move || {
            let cancelled = AtomicBool::new(false);
            if let Some(sheet) = fetch_prep(
                &title,
                &attendees,
                Some(occurrence_start_ms),
                false,
                &cancelled,
            ) {
                let mut cached = PREFETCHED_PREP.lock().unwrap_or_else(|e| e.into_inner());
                let map = cached.get_or_insert_with(HashMap::new);
                if map.len() > 16 {
                    map.clear();
                }
                map.insert(key.clone(), sheet);
            }
            let mut inflight = PREFETCH_IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(set) = inflight.as_mut() {
                set.remove(&key);
            }
        });
}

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
) {
    stop();
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);
    let recording_started_ms = now_ms();
    let prefetched = take_prefetched_prep(&title, &attendees, occurrence_start_ms);
    let (tx, rx) = mpsc::channel();
    {
        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(Snapshot {
            recording_id: Some(recording_id.clone()),
            title: title.clone(),
            prep: prefetched.clone(),
            prep_loading: prefetched.is_none(),
            cards: Vec::new(),
            active_tasks: Vec::new(),
            asking: false,
            error: None,
        });
    }
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(Session {
        local_id,
        tx,
        cancelled,
    });
    wake();

    let _ = std::thread::Builder::new()
        .name("hex-live-meeting".into())
        .spawn(move || {
            run_worker(
                recording_id,
                recording_started_ms,
                title,
                attendees,
                occurrence_start_ms,
                prefetched,
                rx,
                worker_cancelled,
            )
        });
}

pub(crate) fn stop() {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).take() {
        session.cancelled.store(true, Ordering::Release);
        let _ = session.tx.send(Command::Stop);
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
        let _ = session.tx.send(Command::Ask(trimmed));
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
        let _ = session.tx.send(Command::RefreshPrep);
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

#[allow(clippy::too_many_arguments)]
fn run_worker(
    recording_id: String,
    recording_started_ms: u64,
    mut title: String,
    attendees: Vec<String>,
    occurrence_start_ms: Option<u64>,
    prefetched: Option<PrepSheet>,
    rx: mpsc::Receiver<Command>,
    cancelled: Arc<AtomicBool>,
) {
    let mut sent_turns: usize = 0;
    let mut last_provisional: String = String::new();
    let mut cursor: u64 = 0;
    let mut seen_seqs: HashSet<u64> = HashSet::new();
    let mut prep_sent = false;
    let mut current_prep: Option<PrepSheet> = prefetched;

    // Use the T-10m prefetched brief immediately if present; otherwise fetch now.
    if current_prep.is_none() {
        if let Some(prep) = fetch_prep(&title, &attendees, occurrence_start_ms, false, &cancelled) {
            current_prep = Some(prep.clone());
            update_state(&recording_id, |snap| {
                snap.prep = Some(prep);
                snap.prep_loading = false;
            });
        } else {
            update_state(&recording_id, |snap| {
                snap.prep_loading = false;
            });
        }
    }

    loop {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        match rx.recv_timeout(POLL_INTERVAL) {
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Command::Retitle(next)) => {
                title = next;
            }
            Ok(Command::RefreshPrep) => {
                let fetched = fetch_prep(&title, &attendees, occurrence_start_ms, true, &cancelled);
                if let Some(prep) = fetched {
                    current_prep = Some(prep.clone());
                    prep_sent = false;
                    update_state(&recording_id, |snap| {
                        snap.prep = Some(prep);
                        snap.prep_loading = false;
                    });
                } else {
                    update_state(&recording_id, |snap| {
                        snap.prep_loading = false;
                    });
                }
            }
            Ok(Command::Entries(entries)) => {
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
                if send_turn(
                    &recording_id,
                    TurnRequestWire {
                        turns: delta,
                        provisional: None,
                        ask: None,
                        prep,
                        cancel_task_id: None,
                        sent_at_ms: Some(now_ms()),
                        recording_started_ms: Some(recording_started_ms),
                    },
                    &mut cursor,
                    &mut seen_seqs,
                    &cancelled,
                ) {
                    sent_turns = entries.len();
                    if current_prep.is_some() {
                        prep_sent = true;
                    }
                }
            }
            Ok(Command::Provisional(turn)) => {
                if turn.text == last_provisional {
                    continue;
                }
                last_provisional = turn.text.clone();
                let prep = if !prep_sent {
                    current_prep.clone()
                } else {
                    None
                };
                if send_turn(
                    &recording_id,
                    TurnRequestWire {
                        turns: Vec::new(),
                        provisional: Some(turn),
                        ask: None,
                        prep,
                        cancel_task_id: None,
                        sent_at_ms: Some(now_ms()),
                        recording_started_ms: Some(recording_started_ms),
                    },
                    &mut cursor,
                    &mut seen_seqs,
                    &cancelled,
                ) && current_prep.is_some()
                {
                    prep_sent = true;
                }
            }
            Ok(Command::Ask(question)) => {
                let prep = if !prep_sent {
                    current_prep.clone()
                } else {
                    None
                };
                let ok = send_turn(
                    &recording_id,
                    TurnRequestWire {
                        turns: Vec::new(),
                        provisional: None,
                        ask: Some(question),
                        prep,
                        cancel_task_id: None,
                        sent_at_ms: Some(now_ms()),
                        recording_started_ms: Some(recording_started_ms),
                    },
                    &mut cursor,
                    &mut seen_seqs,
                    &cancelled,
                );
                if ok && current_prep.is_some() {
                    prep_sent = true;
                }
                update_state(&recording_id, |snap| {
                    snap.asking = false;
                });
            }
            Ok(Command::CancelTask(task_id)) => {
                let _ = send_turn(
                    &recording_id,
                    TurnRequestWire {
                        turns: Vec::new(),
                        provisional: None,
                        ask: None,
                        prep: None,
                        cancel_task_id: Some(task_id),
                        sent_at_ms: Some(now_ms()),
                        recording_started_ms: Some(recording_started_ms),
                    },
                    &mut cursor,
                    &mut seen_seqs,
                    &cancelled,
                );
            }
            Ok(Command::Feedback(event_seq, helpful)) => {
                post_feedback(&recording_id, event_seq, helpful, &cancelled);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                poll_events(&recording_id, &mut cursor, &mut seen_seqs, &cancelled);
            }
        }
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

fn fetch_prep(
    title: &str,
    attendees: &[String],
    occurrence_start_ms: Option<u64>,
    force_refresh: bool,
    cancelled: &AtomicBool,
) -> Option<PrepSheet> {
    let client = Client::configured().ok()?;
    let member = resolve_member(&client, cancelled)?;
    let body = serde_json::to_vec(&PrepRequestWire {
        title: if title.trim().is_empty() {
            "Live meeting".into()
        } else {
            title.trim().to_owned()
        },
        attendees: attendees.to_vec(),
        occurrence_start_ms,
        force_refresh,
    })
    .ok()?;
    let mut response = client
        .send_authorized(&member, "/meetings/live/prep", Some(&body), cancelled)
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
        .ok()?;
    serde_json::from_slice::<PrepSheet>(&bytes).ok()
}

fn send_turn(
    recording_id: &str,
    payload: TurnRequestWire,
    cursor: &mut u64,
    seen_seqs: &mut HashSet<u64>,
    cancelled: &AtomicBool,
) -> bool {
    let Ok(client) = Client::configured() else {
        return false;
    };
    let Some(member) = resolve_member(&client, cancelled) else {
        update_state(recording_id, |snap| {
            snap.error = Some("Sign in under Labs › Team sign-in to enable live help.".into());
        });
        return false;
    };
    let Ok(body) = serde_json::to_vec(&payload) else {
        return false;
    };
    let path = format!("/meetings/live/{recording_id}/turn");
    let mut response = match client.send_authorized(&member, &path, Some(&body), cancelled) {
        Ok(resp) => resp,
        Err(_) => {
            update_state(recording_id, |snap| {
                snap.error = Some("Couldn't reach the live meeting backend.".into());
            });
            return false;
        }
    };
    if !response.status().is_success() {
        update_state(recording_id, |snap| {
            snap.error = Some(format!(
                "Backend returned HTTP {}",
                response.status().as_u16()
            ));
        });
        return false;
    }
    let Ok(bytes) = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
    else {
        return false;
    };
    let Ok(parsed) = serde_json::from_slice::<TurnResponseWire>(&bytes) else {
        return false;
    };
    apply_wire_events(
        recording_id,
        parsed.events,
        parsed.active_tasks,
        cursor,
        seen_seqs,
    );
    true
}

fn poll_events(
    recording_id: &str,
    cursor: &mut u64,
    seen_seqs: &mut HashSet<u64>,
    cancelled: &AtomicBool,
) {
    let Ok(client) = Client::configured() else {
        return;
    };
    let Some(member) = resolve_member(&client, cancelled) else {
        return;
    };
    let path = format!("/meetings/live/{recording_id}/events?after={}", *cursor);
    let Ok(mut response) = client.send_authorized(&member, &path, None, cancelled) else {
        return;
    };
    if !response.status().is_success() {
        return;
    }
    let Ok(bytes) = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
    else {
        return;
    };
    let Ok(parsed) = serde_json::from_slice::<EventsResponseWire>(&bytes) else {
        return;
    };
    if parsed.next_seq > *cursor {
        *cursor = parsed.next_seq;
    }
    apply_wire_events(
        recording_id,
        parsed.events,
        parsed.active_tasks,
        cursor,
        seen_seqs,
    );
}

fn apply_wire_events(
    recording_id: &str,
    events: Vec<LiveEventWire>,
    active_tasks: Vec<ActiveTask>,
    cursor: &mut u64,
    seen_seqs: &mut HashSet<u64>,
) {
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
}

fn post_feedback(recording_id: &str, event_seq: u64, helpful: bool, cancelled: &AtomicBool) {
    let Ok(client) = Client::configured() else {
        return;
    };
    let Some(member) = resolve_member(&client, cancelled) else {
        return;
    };
    let Ok(body) = serde_json::to_vec(&FeedbackRequestWire { event_seq, helpful }) else {
        return;
    };
    let path = format!("/meetings/live/{recording_id}/feedback");
    let _ = client.send_authorized(&member, &path, Some(&body), cancelled);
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
