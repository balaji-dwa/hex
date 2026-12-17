//! Headless Slippy operations for `hex slippy` over the local control API.
//!
//! Reuses the running [`Handle`], [`Client`], SSE [`read_sse_stream`], and
//! telemetry pipeline without opening the HUD, changing the user's selection,
//! or stealing focus.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use super::client::{Client, Detail, Error, MAX_TEXT_UTF16, Message, Role, Status, Task, valid_ts};
use super::stream::{StreamUpdate, apply_stream_done, read_sse_stream};
use super::sync::{self, Handle, remember, report, upsert};
use super::telemetry::{duration_ms, last_assistant_ts};
use crate::control::slippy::{
    SlippyLiveReport, SlippySendReport, SlippyStatusReport, SlippyThreadReport, check_limit,
    check_timeout,
};
use crate::control::{ControlCommand, ControlError, ControlReply};
use crate::team_auth::AuthError;

#[cfg(test)]
mod tests;

enum WaitEvent {
    Stream(StreamUpdate),
    StreamClosed,
    StateChanged,
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Dispatches a Slippy control command against the running Slippy worker.
pub(crate) fn handle(command: ControlCommand) -> Result<ControlReply, ControlError> {
    match command {
        ControlCommand::SlippySend {
            prompt,
            thread,
            wait,
            timeout_secs,
        } => {
            let trimmed = prompt.trim();
            if trimmed.is_empty() || trimmed.encode_utf16().count() > MAX_TEXT_UTF16 {
                return Err(ControlError::new("invalid-value", Error::Text.message()));
            }
            if let Some(ts) = &thread
                && !valid_ts(ts)
            {
                return Err(ControlError::new(
                    "invalid-value",
                    format!("invalid Slippy thread timestamp: {ts}"),
                ));
            }
            let wait_secs = if wait {
                check_timeout(timeout_secs)?
            } else {
                0
            };
            let handle = active_handle()?;
            let report = send_with(
                &handle,
                trimmed.to_owned(),
                thread,
                wait,
                Duration::from_secs(wait_secs),
            )?;
            Ok(ControlReply::SlippySend(Box::new(report)))
        }
        ControlCommand::SlippyGet { ts } => {
            if !valid_ts(&ts) {
                return Err(ControlError::new(
                    "invalid-value",
                    format!("invalid Slippy thread timestamp: {ts}"),
                ));
            }
            let handle = active_handle()?;
            let report = get_with(&handle, &ts)?;
            Ok(ControlReply::SlippyThread(Box::new(report)))
        }
        ControlCommand::SlippyList { limit } => {
            let limit = check_limit(limit)?;
            let handle = active_handle()?;
            let tasks = list_with(&handle, limit)?;
            Ok(ControlReply::SlippyList { tasks })
        }
        ControlCommand::SlippyStatus => Ok(ControlReply::SlippyStatus(Box::new(status_report()))),
        _ => Err(ControlError::new(
            "invalid-value",
            "expected a Slippy control command",
        )),
    }
}

pub(crate) fn status_report() -> SlippyStatusReport {
    let active = sync::active();
    let has_handle = sync::handle().is_ok();
    let snapshot = sync::snapshot();
    let active_count = snapshot.tasks.iter().filter(|t| t.status.active()).count();
    let waiting_count = snapshot
        .tasks
        .iter()
        .filter(|t| t.status == Status::Waiting)
        .count();
    SlippyStatusReport {
        active,
        signed_in: has_handle && !snapshot.needs_reauth,
        needs_reauth: snapshot.needs_reauth,
        origin: crate::team_auth::effective_origin_normalized(),
        task_count: snapshot.tasks.len(),
        active_count,
        waiting_count,
        unread_count: snapshot.unread.len(),
        error: snapshot.error.map(|e| e.message().to_owned()),
    }
}

fn active_handle() -> Result<Handle, ControlError> {
    match sync::handle() {
        Ok(handle) => {
            if handle.shared.reauth.load(Ordering::Acquire) {
                return Err(ControlError::new(
                    "auth-required",
                    AuthError::Refresh.message(),
                ));
            }
            Ok(handle)
        }
        Err(_) => {
            let enabled = crate::app_settings::AppSettings::read()
                .ok()
                .is_some_and(|settings| crate::labs::team_auth(&settings));
            if !enabled {
                Err(ControlError::new(
                    "disabled",
                    "Slippy isn't enabled; turn on Hex Team sign-in in Labs and sign in",
                ))
            } else {
                Err(ControlError::new(
                    "unavailable",
                    "Slippy isn't active; sign in to Hex Team in Hex first",
                ))
            }
        }
    }
}

fn map_error(error: Error) -> ControlError {
    match error {
        Error::Auth(AuthError::Refresh) => {
            ControlError::new("auth-required", AuthError::Refresh.message())
        }
        Error::Auth(other) => {
            ControlError::new("auth-required", format!("Slippy auth failed ({other:?})"))
        }
        Error::Text => ControlError::new("invalid-value", error.message()),
        Error::Rejected(404) => ControlError::new("not-found", error.message()),
        Error::Rejected(429) => ControlError::new("rate-limited", error.message()),
        Error::Rejected(code) => ControlError::new(
            "failed",
            format!("Slippy rejected the request (HTTP {code})"),
        ),
        Error::Image | Error::Response | Error::Unavailable => {
            ControlError::new("unavailable", error.message())
        }
    }
}

fn fetch_detail_direct(handle: &Handle, ts: &str) -> Result<Detail, Error> {
    let client = Client {
        dispatch_cancel: None,
        auth: &handle.shared.auth,
        member: &handle.shared.member,
        cancel: &handle.shared.cancelled,
        tasks_mode: handle.shared.tasks_mode,
    };
    let result = client.detail(ts);
    if result == Err(Error::Auth(AuthError::Refresh)) {
        report(&handle.shared, Error::Auth(AuthError::Refresh));
    }
    if let Ok(detail) = &result {
        handle.shared.cache.store_detail(detail);
        handle.shared.update(|state| {
            upsert(state, detail.task.clone());
            remember(state, detail.clone());
            if state.selection.as_deref() == Some(ts) && state.details.get(ts) == Some(detail) {
                state.detail = Some(Ok(detail.clone()));
            }
        });
    }
    result
}

pub(super) fn get_with(handle: &Handle, ts: &str) -> Result<SlippyThreadReport, ControlError> {
    let detail = fetch_detail_direct(handle, ts).map_err(map_error)?;
    let live = {
        let state = handle.shared.state.lock().unwrap();
        state
            .live_stream
            .as_ref()
            .filter(|live| live.ts == ts)
            .map(|live| SlippyLiveReport {
                status: live.status,
                phase: live.phase.clone(),
                text: live.text.clone(),
            })
    };
    let (answer, answer_ts) = latest_assistant(&detail.messages);
    Ok(SlippyThreadReport {
        ts: detail.task.ts.clone(),
        task_status: detail.task.status,
        answer,
        answer_ts,
        live,
        task: detail.task,
        messages: detail.messages,
    })
}

pub(super) fn list_with(handle: &Handle, limit: u8) -> Result<Vec<Task>, ControlError> {
    let client = Client {
        dispatch_cancel: None,
        auth: &handle.shared.auth,
        member: &handle.shared.member,
        cancel: &handle.shared.cancelled,
        tasks_mode: handle.shared.tasks_mode,
    };
    let listed = client.list(0, limit);
    if matches!(listed, Err(Error::Auth(AuthError::Refresh))) {
        report(&handle.shared, Error::Auth(AuthError::Refresh));
    }
    let mut tasks = listed.map_err(map_error)?.tasks;
    handle.shared.update(|state| {
        for task in &tasks {
            upsert(state, task.clone());
        }
    });
    tasks.sort_by(|a, b| (&b.updated_at, &b.ts).cmp(&(&a.updated_at, &a.ts)));
    tasks.truncate(usize::from(limit));
    Ok(tasks)
}

pub(super) fn send_with(
    handle: &Handle,
    prompt: String,
    thread: Option<String>,
    wait: bool,
    timeout: Duration,
) -> Result<SlippySendReport, ControlError> {
    let is_reply = thread.is_some() || handle.shared.tasks_mode;
    let prev_reply_ts = thread
        .as_deref()
        .or(handle.shared.tasks_mode.then_some(super::DEFAULT_TS))
        .and_then(|ts| {
            let state = handle.shared.state.lock().unwrap();
            state
                .replies
                .get(ts)
                .cloned()
                .or_else(|| {
                    state
                        .details
                        .get(ts)
                        .and_then(|detail| last_assistant_ts(&detail.messages))
                })
                .or_else(|| {
                    handle
                        .shared
                        .cache
                        .detail(ts)
                        .and_then(|detail| last_assistant_ts(&detail.messages))
                })
        });

    let submit_at = Instant::now();
    let receipt = Arc::new(std::sync::OnceLock::new());
    let target = thread.map(super::Target::Existing).unwrap_or_default();
    let rx = handle
        .send_to(target, prompt, Some(receipt.clone()))
        .map_err(map_error)?;
    let task = rx
        .recv()
        .unwrap_or(Err(Error::Unavailable))
        .map_err(map_error)?;
    let submit_ms = duration_ms(submit_at.elapsed());

    if !wait {
        return Ok(SlippySendReport {
            ts: task.ts.clone(),
            task_status: task.status,
            waited: false,
            answer: None,
            answer_ts: None,
            submit_ms,
            first_token_ms: None,
            final_render_ms: None,
            task,
            messages: Vec::new(),
        });
    }

    let user_message_ts = receipt.get().cloned();
    wait_for_completion(
        handle,
        task,
        is_reply,
        user_message_ts,
        prev_reply_ts,
        submit_at,
        submit_ms,
        timeout,
    )
}

#[allow(clippy::too_many_arguments)]
fn wait_for_completion(
    handle: &Handle,
    submitted: Task,
    is_reply: bool,
    user_message_ts: Option<super::sync::Receipt>,
    prev_reply_ts: Option<String>,
    submit_at: Instant,
    submit_ms: f64,
    timeout: Duration,
) -> Result<SlippySendReport, ControlError> {
    let ts = submitted.ts.clone();
    let submitted_seq = submitted.seq;

    // Fast path: a brand-new task that already arrived in a terminal state.
    if !submitted.status.active() {
        let final_render_ms = Some(duration_ms(submit_at.elapsed()));
        let detail = fetch_detail_direct(handle, &ts).ok();
        return Ok(build_send_report(
            submitted,
            detail,
            None,
            None,
            submit_ms,
            None,
            final_render_ms,
            is_reply,
            user_message_ts.as_ref(),
            prev_reply_ts.as_deref(),
        ));
    }

    let deadline = submit_at + timeout;
    let (event_tx, event_rx) = mpsc::channel::<WaitEvent>();

    let state_tx = event_tx.clone();
    handle.shared.on_change(Box::new(move || {
        state_tx.send(WaitEvent::StateChanged).is_ok()
    }));

    let stream_cancel = Arc::new(AtomicBool::new(false));
    let _cancel_guard = CancelOnDrop(Arc::clone(&stream_cancel));
    spawn_sse_waiter(handle, &ts, Arc::clone(&stream_cancel), event_tx);

    let mut first_token_ms: Option<f64> = None;
    let mut last_stream_text: Option<String> = None;
    let mut stream_closed = false;

    if let Some(report) = check_settled_in_state(
        handle,
        &ts,
        submitted_seq,
        is_reply,
        user_message_ts.as_ref(),
        prev_reply_ts.as_deref(),
        submit_at,
        submit_ms,
        first_token_ms,
        last_stream_text.as_deref(),
    ) {
        return Ok(report);
    }

    loop {
        if handle.shared.reauth.load(Ordering::Acquire) {
            return Err(map_error(Error::Auth(AuthError::Refresh)));
        }
        if handle.shared.cancelled.load(Ordering::Acquire) {
            return Err(map_error(Error::Unavailable));
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let slice = if stream_closed {
            remaining.min(Duration::from_secs(2))
        } else {
            remaining
        };
        match event_rx.recv_timeout(slice) {
            Ok(WaitEvent::Stream(StreamUpdate::Live(live))) => {
                if live.ts == ts && !live.text.is_empty() {
                    if first_token_ms.is_none() {
                        first_token_ms = Some(duration_ms(submit_at.elapsed()));
                    }
                    last_stream_text = Some(live.text);
                }
            }
            Ok(WaitEvent::Stream(StreamUpdate::Done {
                ts: done_ts,
                status,
                message,
                active_tasks,
            })) => {
                if done_ts != ts || status.active() {
                    continue;
                }
                if is_reply && status != Status::Failed {
                    if let Some(msg) = &message {
                        if !is_fresh_answer(msg, user_message_ts.as_ref(), prev_reply_ts.as_deref())
                        {
                            continue;
                        }
                    } else {
                        let verified = fetch_detail_direct(handle, &ts)
                            .ok()
                            .filter(|d| !d.task.status.active() && d.task.seq > submitted_seq);
                        if verified.is_none() {
                            continue;
                        }
                    }
                }
                let final_render_ms = Some(duration_ms(submit_at.elapsed()));
                let done_message = message.clone();
                handle.shared.update(|s| {
                    apply_stream_done(
                        &mut s.tasks,
                        &mut s.details,
                        &mut s.detail,
                        s.selection.as_deref(),
                        &ts,
                        status,
                        message,
                        active_tasks,
                    );
                });
                // Trigger a worker poll so delta/settle advances the cursor
                // and emits the standard finalRenderMs telemetry beacon.
                handle.poll_now();

                let detail = if done_message.is_some() {
                    cached_detail_with_status(handle, &ts, status)
                } else {
                    fetch_detail_direct(handle, &ts)
                        .ok()
                        .or_else(|| cached_detail_with_status(handle, &ts, status))
                };
                let mut final_task = detail
                    .as_ref()
                    .map(|d| d.task.clone())
                    .unwrap_or_else(|| submitted.clone());
                final_task.status = status;
                return Ok(build_send_report(
                    final_task,
                    detail,
                    done_message,
                    last_stream_text.as_deref(),
                    submit_ms,
                    first_token_ms,
                    final_render_ms,
                    is_reply,
                    user_message_ts.as_ref(),
                    prev_reply_ts.as_deref(),
                ));
            }
            Ok(WaitEvent::StreamClosed) => {
                stream_closed = true;
                handle.poll_now();
                if let Some(report) = check_settled_in_state(
                    handle,
                    &ts,
                    submitted_seq,
                    is_reply,
                    user_message_ts.as_ref(),
                    prev_reply_ts.as_deref(),
                    submit_at,
                    submit_ms,
                    first_token_ms,
                    last_stream_text.as_deref(),
                ) {
                    return Ok(report);
                }
            }
            Ok(WaitEvent::StateChanged) => {
                if let Some(report) = check_settled_in_state(
                    handle,
                    &ts,
                    submitted_seq,
                    is_reply,
                    user_message_ts.as_ref(),
                    prev_reply_ts.as_deref(),
                    submit_at,
                    submit_ms,
                    first_token_ms,
                    last_stream_text.as_deref(),
                ) {
                    return Ok(report);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    break;
                }
                if stream_closed {
                    handle.poll_now();
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    if let Some(report) = check_settled_in_state(
        handle,
        &ts,
        submitted_seq,
        is_reply,
        user_message_ts.as_ref(),
        prev_reply_ts.as_deref(),
        submit_at,
        submit_ms,
        first_token_ms,
        last_stream_text.as_deref(),
    ) {
        return Ok(report);
    }

    Err(ControlError::new(
        "timeout",
        format!(
            "Slippy thread {ts} did not finish within {} s; check `hex slippy get {ts}`",
            timeout.as_secs()
        ),
    ))
}

fn spawn_sse_waiter(
    handle: &Handle,
    ts: &str,
    cancel: Arc<AtomicBool>,
    event_tx: mpsc::Sender<WaitEvent>,
) {
    let auth = Arc::clone(&handle.shared.auth);
    let member = handle.shared.member.clone();
    let shared = Arc::clone(&handle.shared);
    let stream_ts = ts.to_owned();
    let suffix = if shared.tasks_mode { "?mode=tasks" } else { "" };
    let path = format!("/api/hex/tasks/{stream_ts}/stream{suffix}");

    let stream_tx = event_tx.clone();
    let spawned = thread::Builder::new()
        .name("hex-slippy-cli-stream".into())
        .spawn(move || {
            struct ClosedGuard(mpsc::Sender<WaitEvent>);
            impl Drop for ClosedGuard {
                fn drop(&mut self) {
                    let _ = self.0.send(WaitEvent::StreamClosed);
                }
            }
            let _guard = ClosedGuard(stream_tx.clone());
            if cancel.load(Ordering::Acquire)
                || shared.cancelled.load(Ordering::Acquire)
                || shared.reauth.load(Ordering::Acquire)
            {
                return;
            }
            let Ok(response) = auth.send_authorized_stream(&member, &path, &cancel) else {
                return;
            };
            if !response.status().is_success() {
                return;
            }
            let reader = response.into_body().into_reader();
            let mut emit = |update: StreamUpdate| {
                if !cancel.load(Ordering::Acquire) && !shared.cancelled.load(Ordering::Acquire) {
                    let _ = stream_tx.send(WaitEvent::Stream(update));
                }
            };
            read_sse_stream(&stream_ts, reader, &cancel, &mut emit);
        });
    if spawned.is_err() {
        let _ = event_tx.send(WaitEvent::StreamClosed);
    }
}

#[allow(clippy::too_many_arguments)]
fn check_settled_in_state(
    handle: &Handle,
    ts: &str,
    submitted_seq: u64,
    is_reply: bool,
    user_message_ts: Option<&super::sync::Receipt>,
    prev_reply_ts: Option<&str>,
    submit_at: Instant,
    submit_ms: f64,
    first_token_ms: Option<f64>,
    fallback_stream_text: Option<&str>,
) -> Option<SlippySendReport> {
    let (task, cached_detail) = {
        let state = handle.shared.state.lock().unwrap();
        let task = state.tasks.get(ts)?.clone();
        if task.status.active() || task.seq <= submitted_seq {
            return None;
        }
        let detail = state.details.get(ts).cloned();
        (task, detail)
    };
    let final_render_ms = Some(duration_ms(submit_at.elapsed()));
    let has_fresh_detail = cached_detail.as_ref().is_some_and(|detail| {
        task.status == Status::Failed
            || find_answer(&detail.messages, is_reply, user_message_ts, prev_reply_ts).is_some()
    });
    let detail = if has_fresh_detail {
        cached_detail
    } else {
        fetch_detail_direct(handle, ts).ok().or(cached_detail)
    };
    Some(build_send_report(
        task,
        detail,
        None,
        fallback_stream_text,
        submit_ms,
        first_token_ms,
        final_render_ms,
        is_reply,
        user_message_ts,
        prev_reply_ts,
    ))
}

fn cached_detail_with_status(handle: &Handle, ts: &str, status: Status) -> Option<Detail> {
    let state = handle.shared.state.lock().unwrap();
    let mut detail = state.details.get(ts)?.clone();
    detail.task.status = status;
    Some(detail)
}

#[allow(clippy::too_many_arguments)]
fn build_send_report(
    task: Task,
    detail: Option<Detail>,
    done_message: Option<Message>,
    fallback_stream_text: Option<&str>,
    submit_ms: f64,
    first_token_ms: Option<f64>,
    final_render_ms: Option<f64>,
    is_reply: bool,
    user_message_ts: Option<&super::sync::Receipt>,
    prev_reply_ts: Option<&str>,
) -> SlippySendReport {
    let messages = detail.map(|d| d.messages).unwrap_or_default();
    let (answer, answer_ts) = if let Some(msg) =
        done_message.filter(|m| !is_reply || is_fresh_answer(m, user_message_ts, prev_reply_ts))
    {
        (Some(msg.text), Some(msg.ts))
    } else if let Some(msg) = find_answer(&messages, is_reply, user_message_ts, prev_reply_ts) {
        (Some(msg.text.clone()), Some(msg.ts.clone()))
    } else if let Some(text) = fallback_stream_text.filter(|t| !is_reply && !t.trim().is_empty()) {
        (Some(text.to_owned()), None)
    } else {
        (None, None)
    };
    SlippySendReport {
        ts: task.ts.clone(),
        task_status: task.status,
        waited: true,
        answer,
        answer_ts,
        submit_ms,
        first_token_ms,
        final_render_ms,
        task,
        messages,
    }
}

fn latest_assistant(messages: &[Message]) -> (Option<String>, Option<String>) {
    messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .map_or((None, None), |m| (Some(m.text.clone()), Some(m.ts.clone())))
}

fn find_answer<'a>(
    messages: &'a [Message],
    is_reply: bool,
    user_message_ts: Option<&super::sync::Receipt>,
    prev_reply_ts: Option<&str>,
) -> Option<&'a Message> {
    messages.iter().rev().find(|msg| {
        msg.role == Role::Assistant
            && (!is_reply || is_fresh_answer(msg, user_message_ts, prev_reply_ts))
    })
}

fn is_fresh_answer(
    msg: &Message,
    user_message_ts: Option<&super::sync::Receipt>,
    prev_reply_ts: Option<&str>,
) -> bool {
    if prev_reply_ts == Some(msg.ts.as_str()) {
        return false;
    }
    match user_message_ts {
        Some(receipt) => match (msg.seq, receipt.seq) {
            (Some(seq), Some(boundary)) => seq > boundary,
            _ => receipt
                .ts
                .as_deref()
                .is_none_or(|baseline| ts_newer(&msg.ts, baseline)),
        },
        None => true,
    }
}

fn parse_ts(ts: &str) -> Option<(u64, u32)> {
    let (secs, micros) = ts.split_once('.')?;
    Some((secs.parse().ok()?, micros.parse().ok()?))
}

fn ts_newer(candidate: &str, baseline: &str) -> bool {
    match (parse_ts(candidate), parse_ts(baseline)) {
        (Some(a), Some(b)) => a > b,
        _ => candidate != baseline,
    }
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    #[test]
    fn freshness_uses_the_ack_even_when_the_default_thread_has_old_answers() {
        let receipt = super::super::sync::Receipt {
            seq: Some(7),
            ts: Some("1200000000.000002".into()),
        };
        let mut msg = Message {
            seq: Some(6),
            ts: "1200000000.000003".into(),
            role: Role::Assistant,
            text: "old".into(),
            files: vec![],
        };
        assert!(!is_fresh_answer(&msg, Some(&receipt), None));
        msg.seq = Some(8);
        assert!(is_fresh_answer(&msg, Some(&receipt), None));
        msg.seq = None;
        msg.ts = "1200000000.000001".into();
        assert!(!is_fresh_answer(&msg, Some(&receipt), None));
    }
}
