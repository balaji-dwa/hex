//! Live meeting SSE stream client (`GET /meetings/live/:recordingId/stream?after=<seq>`)
//! with exponential backoff reconnect and graceful fallback to 800 ms `/events` polling.

use std::io::{BufRead, BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::LiveSyncState;
use super::http::SharedClientCache;
use super::types::EventsResponseWire;
use crate::slippy::telemetry::Emitter;
use crate::team_auth::{AuthError, Client};

const MAX_LINE_BYTES: usize = 256 * 1024;
pub(super) const INITIAL_RECONNECT_BACKOFF: Duration = Duration::from_millis(500);
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(15);
const CANCEL_POLL_SLICE: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct AskDeltaWire {
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Debug)]
pub(super) enum LiveStreamFrame {
    Snapshot(EventsResponseWire),
    Update(EventsResponseWire),
    AskDelta(AskDeltaWire),
}

pub(super) fn parse_live_frame(event: &str, data: &str) -> Option<LiveStreamFrame> {
    match event {
        "snapshot" => serde_json::from_str::<EventsResponseWire>(data)
            .ok()
            .map(LiveStreamFrame::Snapshot),
        "update" => serde_json::from_str::<EventsResponseWire>(data)
            .ok()
            .map(LiveStreamFrame::Update),
        "ask_delta" => serde_json::from_str::<AskDeltaWire>(data)
            .ok()
            .map(LiveStreamFrame::AskDelta),
        _ => None,
    }
}

pub(super) fn read_live_sse_stream<R: Read>(
    reader: R,
    cancelled: &AtomicBool,
    emit: &mut impl FnMut(LiveStreamFrame),
) {
    let mut buf = BufReader::new(reader);
    let mut line = String::new();
    let mut event_name = String::new();
    let mut data_lines: Vec<String> = Vec::new();

    loop {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        line.clear();
        let read = match buf.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if read > MAX_LINE_BYTES {
            event_name.clear();
            data_lines.clear();
            continue;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if !event_name.is_empty() && !data_lines.is_empty() {
                let data = data_lines.join("\n");
                if let Some(frame) = parse_live_frame(&event_name, &data)
                    && !cancelled.load(Ordering::Acquire)
                {
                    emit(frame);
                }
            }
            event_name.clear();
            data_lines.clear();
            continue;
        }
        if trimmed.starts_with(':') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("event:") {
            event_name = rest.trim().to_owned();
        } else if let Some(rest) = trimmed.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
        }
    }
}

fn is_event_stream(response: &ureq::http::Response<ureq::Body>) -> bool {
    match response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
    {
        Some(ct) => ct.to_ascii_lowercase().contains("text/event-stream"),
        None => true,
    }
}

fn sleep_cancellable(duration: Duration, cancelled: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if cancelled.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(remaining.min(CANCEL_POLL_SLICE));
    }
}

struct ConnectedGuard(Arc<LiveSyncState>);

impl ConnectedGuard {
    fn new(sync: Arc<LiveSyncState>) -> Self {
        sync.set_sse_connected(true);
        Self(sync)
    }
}

impl Drop for ConnectedGuard {
    fn drop(&mut self) {
        self.0.set_sse_connected(false);
    }
}

/// Keeps `GET /meetings/live/:recordingId/stream?after=<seq>` open for the
/// lifetime of a live meeting session.
///
/// - On HTTP 404/405/501, exits cleanly so the turn loop stays on 800 ms `/events` polling.
/// - On transient errors or disconnects, clears `sse_connected` immediately so
///   polling covers the gap, then reconnects with exponential backoff.
pub(super) fn run_sse_worker<F>(
    sync: Arc<LiveSyncState>,
    clients: Arc<SharedClientCache<F>>,
    cancelled: Arc<AtomicBool>,
    telemetry: Emitter,
    initial_backoff: Duration,
) where
    F: Fn() -> Option<Client> + Send + Sync + 'static,
{
    let base_backoff = initial_backoff.max(Duration::from_millis(10));
    let mut backoff = base_backoff;

    while !cancelled.load(Ordering::Acquire) {
        let Some((client, member)) = clients.resolve(&cancelled) else {
            if !sleep_cancellable(backoff, &cancelled) {
                break;
            }
            backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
            continue;
        };

        let after = sync.cursor();
        let path = format!("/meetings/live/{}/stream?after={after}", sync.recording_id);
        let response = match client.send_authorized_stream(&member, &path, &cancelled) {
            Ok(resp) => resp,
            Err(AuthError::Cancelled) => break,
            Err(_) => {
                clients.reset();
                if !sleep_cancellable(backoff, &cancelled) {
                    break;
                }
                backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
                continue;
            }
        };

        let status = response.status().as_u16();
        if matches!(status, 404 | 405 | 501) {
            sync.set_sse_connected(false);
            break;
        }
        if !response.status().is_success() || !is_event_stream(&response) {
            if !sleep_cancellable(backoff, &cancelled) {
                break;
            }
            backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
            continue;
        }

        backoff = base_backoff;
        {
            let _connected = ConnectedGuard::new(Arc::clone(&sync));
            let reader = response.into_body().into_reader();
            read_live_sse_stream(reader, &cancelled, &mut |frame| match frame {
                LiveStreamFrame::Snapshot(payload) | LiveStreamFrame::Update(payload) => {
                    sync.apply_wire_events(
                        payload.events,
                        payload.active_tasks,
                        Some(payload.next_seq),
                        &member,
                        &telemetry,
                        &cancelled,
                    );
                }
                LiveStreamFrame::AskDelta(delta) => {
                    sync.apply_ask_delta(delta, &cancelled);
                }
            });
        }

        if !sleep_cancellable(backoff, &cancelled) {
            break;
        }
        backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
    }

    sync.set_sse_connected(false);
}
