//! On-demand SSE streaming client for active Slippy tasks (`GET /api/hex/tasks/:ts/stream`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use serde::Deserialize;

use super::client::{Detail, Error, Message, Role, Status, Task, valid_ts};
use crate::team_auth::Client as AuthClient;

const MAX_LINE_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LiveStream {
    pub ts: String,
    pub status: Status,
    pub phase: String,
    pub text: String,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum StreamUpdate {
    Live(LiveStream),
    Done {
        ts: String,
        status: Status,
        message: Option<Message>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotPayload {
    status: Status,
    #[serde(default)]
    phase: String,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusPayload {
    status: Status,
    #[serde(default)]
    phase: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeltaPayload {
    #[serde(default)]
    text: String,
    #[serde(default)]
    delta: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DonePayload {
    status: Status,
    #[serde(default)]
    message: Option<Message>,
}

#[derive(Debug, Eq, PartialEq)]
enum Frame {
    Snapshot {
        status: Status,
        phase: String,
        text: String,
    },
    Status {
        status: Status,
        phase: String,
    },
    Delta {
        text: String,
        delta: String,
    },
    Done {
        status: Status,
        message: Option<Message>,
    },
}

fn parse_frame(event: &str, data: &str) -> Option<Frame> {
    match event {
        "snapshot" => {
            let p: SnapshotPayload = serde_json::from_str(data).ok()?;
            Some(Frame::Snapshot {
                status: p.status,
                phase: p.phase,
                text: p.text,
            })
        }
        "status" => {
            let p: StatusPayload = serde_json::from_str(data).ok()?;
            Some(Frame::Status {
                status: p.status,
                phase: p.phase,
            })
        }
        "delta" => {
            let p: DeltaPayload = serde_json::from_str(data).ok()?;
            Some(Frame::Delta {
                text: p.text,
                delta: p.delta,
            })
        }
        "done" => {
            let p: DonePayload = serde_json::from_str(data).ok()?;
            Some(Frame::Done {
                status: p.status,
                message: p.message,
            })
        }
        _ => None,
    }
}

fn apply_frame(current: &mut LiveStream, frame: Frame) -> StreamUpdate {
    match frame {
        Frame::Snapshot {
            status,
            phase,
            text,
        } => {
            current.status = status;
            current.phase = phase;
            if !text.is_empty() {
                current.text = text;
            }
            StreamUpdate::Live(current.clone())
        }
        Frame::Status { status, phase } => {
            current.status = status;
            if !phase.is_empty() {
                current.phase = phase;
            }
            StreamUpdate::Live(current.clone())
        }
        Frame::Delta { text, delta } => {
            if !text.is_empty() {
                current.text = text;
            } else if !delta.is_empty() {
                current.text.push_str(&delta);
            }
            if current.phase.is_empty() {
                current.phase = "Writing answer".into();
            }
            current.status = Status::Running;
            StreamUpdate::Live(current.clone())
        }
        Frame::Done { status, message } => StreamUpdate::Done {
            ts: current.ts.clone(),
            status,
            message,
        },
    }
}

pub(super) fn read_sse_stream<R: Read>(
    ts: &str,
    reader: R,
    cancel: &AtomicBool,
    emit: &mut impl FnMut(StreamUpdate),
) {
    let mut buf = BufReader::new(reader);
    let mut line = String::new();
    let mut event_name = String::new();
    let mut data_lines: Vec<String> = Vec::new();
    let mut current = LiveStream {
        ts: ts.to_owned(),
        status: Status::Running,
        phase: String::new(),
        text: String::new(),
    };

    loop {
        if cancel.load(Ordering::Acquire) {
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
                if let Some(frame) = parse_frame(&event_name, &data) {
                    let is_done = matches!(frame, Frame::Done { .. });
                    let update = apply_frame(&mut current, frame);
                    if !cancel.load(Ordering::Acquire) {
                        emit(update);
                    }
                    if is_done {
                        break;
                    }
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

struct ActiveWatch {
    ts: String,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

#[derive(Default)]
pub(super) struct StreamWatcher {
    active: Option<ActiveWatch>,
}

impl StreamWatcher {
    pub(super) fn stop(&mut self) {
        if let Some(watch) = self.active.take() {
            watch.cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn sync<C, F>(
        &mut self,
        target_ts: Option<&str>,
        auth: &Arc<AuthClient>,
        member: &str,
        tasks_mode: bool,
        worker_stopped: C,
        on_update: F,
    ) where
        C: Fn() -> bool + Send + 'static,
        F: Fn(StreamUpdate) + Send + 'static,
    {
        if let Some(watch) = &self.active
            && target_ts == Some(watch.ts.as_str())
            && !watch.done.load(Ordering::Acquire)
        {
            return;
        }
        self.stop();
        let Some(ts) = target_ts.filter(|ts| valid_ts(ts)) else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let watch_cancel = Arc::clone(&cancel);
        let watch_done = Arc::clone(&done);
        let auth = Arc::clone(auth);
        let member = member.to_owned();
        let stream_ts = ts.to_owned();
        let path = if tasks_mode {
            format!("/api/hex/tasks/{stream_ts}/stream?mode=tasks")
        } else {
            format!("/api/hex/tasks/{stream_ts}/stream")
        };

        let spawned = thread::Builder::new()
            .name("hex-slippy-stream".into())
            .spawn(move || {
                struct DoneGuard(Arc<AtomicBool>);
                impl Drop for DoneGuard {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::Release);
                    }
                }
                let _guard = DoneGuard(watch_done);
                if watch_cancel.load(Ordering::Acquire) || worker_stopped() {
                    return;
                }
                let Ok(response) = auth.send_authorized_stream(&member, &path, &watch_cancel)
                else {
                    return;
                };
                if !response.status().is_success() {
                    return;
                }
                let reader = response.into_body().into_reader();
                let mut emit = |update: StreamUpdate| {
                    if !watch_cancel.load(Ordering::Acquire) && !worker_stopped() {
                        on_update(update);
                    }
                };
                read_sse_stream(&stream_ts, reader, &watch_cancel, &mut emit);
            });
        if spawned.is_ok() {
            self.active = Some(ActiveWatch {
                ts: ts.to_owned(),
                cancel,
                done,
            });
        }
    }
}

/// Immediately inserts/appends a newly sent user message into cached thread detail
/// so the UI stays continuous between optimistic send and the next detail fetch.
/// Keeps `entry.task.seq` strictly behind `task.seq` so `detail()` still fetches
/// canonical server metadata (attachments, timestamps) without blanking the view.
pub(super) fn seed_sent_message(
    details: &mut HashMap<String, Detail>,
    detail: &mut Option<Result<Detail, Error>>,
    selection: Option<&str>,
    task: &Task,
    message_ts: String,
    text: String,
    has_files: bool,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() || (has_files && task.seq == 0) {
        return;
    }
    let msg = Message {
        ts: message_ts,
        role: Role::User,
        text: trimmed.to_owned(),
        files: Vec::new(),
    };
    let mut synthetic_task = task.clone();
    synthetic_task.seq = task.seq.saturating_sub(1);
    let entry = details.entry(task.ts.clone()).or_insert_with(|| Detail {
        task: synthetic_task.clone(),
        messages: Vec::new(),
    });
    entry.task = synthetic_task;
    if !entry.messages.iter().any(|m| m.ts == msg.ts) {
        entry.messages.push(msg);
    }
    if selection == Some(task.ts.as_str()) {
        *detail = Some(Ok(entry.clone()));
    }
}

/// Applies a terminal SSE `done` event directly to local thread state before the
/// follow-up poll/detail sync finishes.
pub(super) fn apply_stream_done(
    tasks: &mut HashMap<String, Task>,
    details: &mut HashMap<String, Detail>,
    detail: &mut Option<Result<Detail, Error>>,
    selection: Option<&str>,
    ts: &str,
    status: Status,
    message: Option<Message>,
) {
    if let Some(task) = tasks.get_mut(ts) {
        task.status = status;
    }
    if let Some(entry) = details.get_mut(ts) {
        entry.task.status = status;
        if let Some(msg) = message
            && !entry.messages.iter().any(|m| m.ts == msg.ts)
        {
            entry.messages.push(msg);
        }
        if selection == Some(ts) {
            *detail = Some(Ok(entry.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_reader_applies_snapshot_status_delta_and_done_in_order() {
        let sse = concat!(
            ": ping\n\n",
            "event: snapshot\n",
            "data: {\"status\":\"queued\",\"phase\":\"Queued\",\"text\":\"\"}\n\n",
            "event: status\n",
            "data: {\"status\":\"running\",\"phase\":\"Searching CRM\"}\n\n",
            "event: delta\n",
            "data: {\"text\":\"Top 3\",\"delta\":\"Top 3\"}\n\n",
            "event: delta\n",
            "data: {\"text\":\"Top 3 deals\",\"delta\":\" deals\"}\n\n",
            "event: done\n",
            "data: {\"status\":\"done\",\"message\":{\"ts\":\"991796000001.000002\",\"role\":\"assistant\",\"text\":\"Top 3 deals\",\"files\":[]}}\n\n",
        );
        let cancel = AtomicBool::new(false);
        let mut updates = Vec::new();
        read_sse_stream("991796000001.000001", sse.as_bytes(), &cancel, &mut |u| {
            updates.push(u);
        });
        assert_eq!(updates.len(), 5);
        assert_eq!(
            updates[1],
            StreamUpdate::Live(LiveStream {
                ts: "991796000001.000001".into(),
                status: Status::Running,
                phase: "Searching CRM".into(),
                text: String::new(),
            })
        );
        assert_eq!(
            updates[3],
            StreamUpdate::Live(LiveStream {
                ts: "991796000001.000001".into(),
                status: Status::Running,
                phase: "Searching CRM".into(),
                text: "Top 3 deals".into(),
            })
        );
        assert!(matches!(
            &updates[4],
            StreamUpdate::Done {
                status: Status::Done,
                message: Some(msg),
                ..
            } if msg.text == "Top 3 deals"
        ));
    }
}
