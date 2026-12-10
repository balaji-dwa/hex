use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::slippy::sync::Worker;
use crate::slippy::telemetry::Emitter;
use crate::slippy::tests::{MEMBER, TempDir};
use crate::team_auth::test_client;

const TS1: &str = "991796000001.000001";
const TS2: &str = "991796000002.000001";
const REPLY1_TS: &str = "991796000001.000002";
const USER2_TS: &str = "991796000001.000003";
const REPLY2_TS: &str = "991796000001.000004";

struct HttpReq {
    method: String,
    path: String,
    body: Vec<u8>,
}

impl HttpReq {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

enum MockResponse {
    Json(u16, Value),
    Sse(Vec<(Duration, String)>, Option<Arc<AtomicBool>>),
}

/// Multi-connection HTTP/SSE mock server so concurrent SSE stream + worker poll
/// requests never block each other.
struct ConcurrentMock {
    origin: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ConcurrentMock {
    fn start(handler: impl Fn(&HttpReq) -> MockResponse + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handler = Arc::new(handler);
        let thread = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let handler = Arc::clone(&handler);
                        thread::spawn(move || serve_one(stream, &*handler));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            origin,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for ConcurrentMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve_one(mut stream: TcpStream, handler: &(dyn Fn(&HttpReq) -> MockResponse + Send + Sync)) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(read_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_stream);
    let mut start = String::new();
    if reader.read_line(&mut start).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = start.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let full_path = parts.next().unwrap_or_default().to_owned();
    let path = full_path.split('?').next().unwrap_or_default().to_owned();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        return;
    }
    let req = HttpReq { method, path, body };
    match handler(&req) {
        MockResponse::Json(status, value) => {
            let payload = serde_json::to_vec(&value).unwrap();
            let header = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&payload);
            let _ = stream.flush();
        }
        MockResponse::Sse(chunks, mark_done) => {
            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
            if stream.write_all(header.as_bytes()).is_err() {
                return;
            }
            let _ = stream.flush();
            let last_idx = chunks.len().saturating_sub(1);
            for (idx, (delay, chunk)) in chunks.into_iter().enumerate() {
                if !delay.is_zero() {
                    thread::sleep(delay);
                }
                if idx == last_idx
                    && let Some(flag) = &mark_done
                {
                    flag.store(true, Ordering::Release);
                }
                if stream.write_all(chunk.as_bytes()).is_err() {
                    return;
                }
                let _ = stream.flush();
            }
        }
    }
}

fn task_json(ts: &str, title: &str, status: &str, seq: u64) -> Value {
    json!({
        "ts": ts,
        "origin": "dictation",
        "title": title,
        "status": status,
        "seq": seq,
        "createdAt": 1_796_000_001_000u64,
        "updatedAt": 1_796_000_001_000u64 + seq * 1000,
    })
}

fn msg_json(ts: &str, role: &str, text: &str) -> Value {
    json!({
        "ts": ts,
        "role": role,
        "text": text,
        "files": [],
    })
}

#[test]
fn send_wait_streams_sse_records_timings_and_emits_telemetry_beacons() {
    let dir = TempDir::new();
    let finished = Arc::new(AtomicBool::new(false));
    let finished_srv = Arc::clone(&finished);

    let server = ConcurrentMock::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/hex/tasks") => {
            let body = req.json();
            assert_eq!(body["origin"], "dictation");
            assert_eq!(body["text"], "What is 2 + 2?");
            MockResponse::Json(
                201,
                json!({
                    "task": task_json(TS1, "What is 2 + 2?", "queued", 1),
                    "deduplicated": false,
                }),
            )
        }
        ("GET", p) if p == format!("/api/hex/tasks/{TS1}/stream") => MockResponse::Sse(
            vec![
                (
                    Duration::from_millis(10),
                    "event: status\ndata: {\"status\":\"running\",\"phase\":\"Thinking\"}\n\n"
                        .into(),
                ),
                (
                    Duration::from_millis(25),
                    "event: delta\ndata: {\"text\":\"4\",\"delta\":\"4\"}\n\n".into(),
                ),
                (
                    Duration::from_millis(25),
                    format!(
                        "event: done\ndata: {{\"status\":\"done\",\"message\":{}}}\n\n",
                        msg_json(REPLY1_TS, "assistant", "4")
                    ),
                ),
            ],
            Some(Arc::clone(&finished_srv)),
        ),
        ("GET", "/api/hex/tasks") => {
            if finished_srv.load(Ordering::Acquire) {
                MockResponse::Json(
                    200,
                    json!({
                        "cursor": 2,
                        "tasks": [task_json(TS1, "What is 2 + 2?", "done", 2)],
                    }),
                )
            } else {
                MockResponse::Json(200, json!({ "cursor": 0, "tasks": [] }))
            }
        }
        ("GET", p) if p == format!("/api/hex/tasks/{TS1}") => MockResponse::Json(
            200,
            json!({
                "task": task_json(TS1, "What is 2 + 2?", "done", 2),
                "messages": [
                    msg_json(TS1, "user", "What is 2 + 2?"),
                    msg_json(REPLY1_TS, "assistant", "4"),
                ],
            }),
        ),
        _ => MockResponse::Json(404, json!({})),
    });

    let beacons = Arc::new(Mutex::new(Vec::new()));
    let beacons_sink = Arc::clone(&beacons);
    let (emitter, emitter_thread) = Emitter::with_capacity_and_sink(16, move |_, beacon| {
        beacons_sink.lock().unwrap().push(beacon);
    });

    let auth = test_client(dir.0.join("session.json"), &server.origin, MEMBER, "token");
    let worker =
        Worker::start_with_telemetry(auth, MEMBER, false, Arc::new(|| {}), emitter).unwrap();
    worker.handle.barrier();

    // Ensure selection starts empty and remains untouched.
    assert!(
        worker
            .handle
            .shared
            .state
            .lock()
            .unwrap()
            .selection
            .is_none()
    );

    let report = send_with(
        &worker.handle,
        "What is 2 + 2?".into(),
        None,
        true,
        Duration::from_secs(5),
    )
    .unwrap();

    assert_eq!(report.ts, TS1);
    assert_eq!(report.task_status, Status::Done);
    assert!(report.waited);
    assert_eq!(report.answer.as_deref(), Some("4"));
    assert_eq!(report.answer_ts.as_deref(), Some(REPLY1_TS));
    assert!(report.submit_ms >= 0.0);
    let first_token = report
        .first_token_ms
        .expect("expected firstTokenMs from SSE delta");
    let final_render = report
        .final_render_ms
        .expect("expected finalRenderMs on completion");
    assert!(first_token >= report.submit_ms);
    assert!(final_render >= first_token);

    // Selection must never be mutated by headless CLI.
    assert!(
        worker
            .handle
            .shared
            .state
            .lock()
            .unwrap()
            .selection
            .is_none()
    );

    // Wait for the triggered worker poll/settle to emit finalRenderMs telemetry.
    worker.handle.barrier();
    worker.stop_and_join();
    emitter_thread.join().unwrap();

    let emitted = beacons.lock().unwrap();
    assert!(
        emitted
            .iter()
            .any(|b| b.thread_ts.as_deref() == Some(TS1) && b.ack_ms.is_some()),
        "expected ack telemetry beacon, got {emitted:?}"
    );
    assert!(
        emitted
            .iter()
            .any(|b| b.thread_ts.as_deref() == Some(TS1) && b.final_render_ms.is_some()),
        "expected finalRenderMs telemetry beacon, got {emitted:?}"
    );
}

#[test]
fn send_wait_falls_back_to_worker_poll_when_sse_unavailable() {
    let dir = TempDir::new();
    let polls = Arc::new(AtomicUsize::new(0));
    let polls_srv = Arc::clone(&polls);

    let server = ConcurrentMock::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/hex/tasks") => MockResponse::Json(
            201,
            json!({
                "task": task_json(TS1, "Ping", "queued", 1),
                "deduplicated": false,
            }),
        ),
        // SSE stream returns 404 -> headless waiter must fall back to worker poll.
        ("GET", p) if p.ends_with("/stream") => MockResponse::Json(404, json!({})),
        ("GET", "/api/hex/tasks") => {
            let n = polls_srv.fetch_add(1, Ordering::AcqRel);
            if n >= 2 {
                MockResponse::Json(
                    200,
                    json!({
                        "cursor": 2,
                        "tasks": [task_json(TS1, "Ping", "done", 2)],
                    }),
                )
            } else {
                MockResponse::Json(200, json!({ "cursor": 1, "tasks": [] }))
            }
        }
        ("GET", p) if p == format!("/api/hex/tasks/{TS1}") => MockResponse::Json(
            200,
            json!({
                "task": task_json(TS1, "Ping", "done", 2),
                "messages": [
                    msg_json(TS1, "user", "Ping"),
                    msg_json(REPLY1_TS, "assistant", "Pong"),
                ],
            }),
        ),
        _ => MockResponse::Json(404, json!({})),
    });

    let auth = test_client(dir.0.join("session.json"), &server.origin, MEMBER, "token");
    let worker = Worker::start(auth, MEMBER, false, Arc::new(|| {})).unwrap();
    worker.handle.barrier();

    let report = send_with(
        &worker.handle,
        "Ping".into(),
        None,
        true,
        Duration::from_secs(5),
    )
    .unwrap();

    assert_eq!(report.ts, TS1);
    assert_eq!(report.task_status, Status::Done);
    assert_eq!(report.answer.as_deref(), Some("Pong"));
    assert_eq!(report.answer_ts.as_deref(), Some(REPLY1_TS));
    assert_eq!(report.first_token_ms, None);
    assert!(report.final_render_ms.is_some());

    worker.stop_and_join();
}

#[test]
fn send_wait_followup_ignores_stale_reply_and_returns_new_answer() {
    let dir = TempDir::new();
    let replied = Arc::new(AtomicBool::new(false));
    let replied_srv = Arc::clone(&replied);

    let server = ConcurrentMock::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", p) if p == format!("/api/hex/tasks/{TS1}/messages") => {
            replied_srv.store(true, Ordering::Release);
            MockResponse::Json(
                201,
                json!({
                    "task": task_json(TS1, "Math", "queued", 3),
                    "messageTs": USER2_TS,
                    "deduplicated": false,
                }),
            )
        }
        ("GET", p) if p == format!("/api/hex/tasks/{TS1}/stream") => MockResponse::Sse(
            vec![
                // Simulate a stale done event carrying the previous turn's answer first,
                // followed by the real new answer on a later frame? Actually SSE breaks on
                // `done`, so returning stale `done` closes stream and triggers worker poll!
                (
                    Duration::from_millis(5),
                    format!(
                        "event: done\ndata: {{\"status\":\"done\",\"message\":{}}}\n\n",
                        msg_json(REPLY1_TS, "assistant", "4")
                    ),
                ),
            ],
            None,
        ),
        ("GET", "/api/hex/tasks") => {
            if replied_srv.load(Ordering::Acquire) {
                MockResponse::Json(
                    200,
                    json!({
                        "cursor": 4,
                        "tasks": [task_json(TS1, "Math", "done", 4)],
                    }),
                )
            } else {
                MockResponse::Json(
                    200,
                    json!({
                        "cursor": 2,
                        "tasks": [task_json(TS1, "Math", "done", 2)],
                    }),
                )
            }
        }
        ("GET", p) if p == format!("/api/hex/tasks/{TS1}") => {
            let messages = if replied_srv.load(Ordering::Acquire) {
                vec![
                    msg_json(TS1, "user", "What is 2 + 2?"),
                    msg_json(REPLY1_TS, "assistant", "4"),
                    msg_json(USER2_TS, "user", "And times 3?"),
                    msg_json(REPLY2_TS, "assistant", "12"),
                ]
            } else {
                vec![
                    msg_json(TS1, "user", "What is 2 + 2?"),
                    msg_json(REPLY1_TS, "assistant", "4"),
                ]
            };
            let seq = if replied_srv.load(Ordering::Acquire) {
                4
            } else {
                2
            };
            MockResponse::Json(
                200,
                json!({
                    "task": task_json(TS1, "Math", "done", seq),
                    "messages": messages,
                }),
            )
        }
        _ => MockResponse::Json(404, json!({})),
    });

    let auth = test_client(dir.0.join("session.json"), &server.origin, MEMBER, "token");
    let worker = Worker::start(auth, MEMBER, false, Arc::new(|| {})).unwrap();
    worker.handle.barrier();

    // Seed initial thread detail via `get_with`.
    let initial = get_with(&worker.handle, TS1).unwrap();
    assert_eq!(initial.answer.as_deref(), Some("4"));

    // Send follow-up with `--wait`: must ignore stale REPLY1_TS and return REPLY2_TS ("12").
    let report = send_with(
        &worker.handle,
        "And times 3?".into(),
        Some(TS1.into()),
        true,
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(report.ts, TS1);
    assert_eq!(report.task_status, Status::Done);
    assert_eq!(report.answer.as_deref(), Some("12"));
    assert_eq!(report.answer_ts.as_deref(), Some(REPLY2_TS));

    worker.stop_and_join();
}

#[test]
fn send_without_wait_and_get_and_list_preserve_selection() {
    let dir = TempDir::new();
    let server = ConcurrentMock::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/hex/tasks") => MockResponse::Json(
            201,
            json!({
                "task": task_json(TS2, "New prompt", "queued", 5),
                "deduplicated": false,
            }),
        ),
        ("GET", "/api/hex/tasks") => MockResponse::Json(
            200,
            json!({
                "cursor": 5,
                "tasks": [
                    task_json(TS1, "Older", "done", 2),
                    task_json(TS2, "New prompt", "queued", 5),
                ],
            }),
        ),
        ("GET", p) if p == format!("/api/hex/tasks/{TS1}") => MockResponse::Json(
            200,
            json!({
                "task": task_json(TS1, "Older", "done", 2),
                "messages": [
                    msg_json(TS1, "user", "Older"),
                    msg_json(REPLY1_TS, "assistant", "Done earlier"),
                ],
            }),
        ),
        _ => MockResponse::Json(404, json!({})),
    });

    let auth = test_client(dir.0.join("session.json"), &server.origin, MEMBER, "token");
    let worker = Worker::start(auth, MEMBER, false, Arc::new(|| {})).unwrap();
    worker.handle.barrier();

    // User has TS1 selected in HUD/pane.
    worker.handle.select(TS1.into());
    worker.handle.barrier();

    let sent = send_with(
        &worker.handle,
        "New prompt".into(),
        None,
        false,
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(sent.ts, TS2);
    assert!(!sent.waited);
    assert_eq!(sent.answer, None);
    assert_eq!(sent.first_token_ms, None);
    assert_eq!(sent.final_render_ms, None);

    let tasks = list_with(&worker.handle, 1).unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].ts, TS2);

    let thread = get_with(&worker.handle, TS1).unwrap();
    assert_eq!(thread.answer.as_deref(), Some("Done earlier"));

    let missing = get_with(&worker.handle, "991796009999.000001").unwrap_err();
    assert_eq!(missing.code, "not-found");

    // Selection stayed on TS1 throughout.
    assert_eq!(
        worker
            .handle
            .shared
            .state
            .lock()
            .unwrap()
            .selection
            .as_deref(),
        Some(TS1)
    );
    worker.stop_and_join();
}

#[test]
fn send_wait_timeout_names_thread_ts() {
    let dir = TempDir::new();
    let server = ConcurrentMock::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/hex/tasks") => MockResponse::Json(
            201,
            json!({
                "task": task_json(TS1, "Slow", "queued", 1),
                "deduplicated": false,
            }),
        ),
        ("GET", p) if p.ends_with("/stream") => MockResponse::Sse(
            vec![(Duration::from_secs(2), ": keepalive\n\n".into())],
            None,
        ),
        ("GET", "/api/hex/tasks") => MockResponse::Json(
            200,
            json!({
                "cursor": 1,
                "tasks": [task_json(TS1, "Slow", "running", 1)],
            }),
        ),
        _ => MockResponse::Json(404, json!({})),
    });

    let auth = test_client(dir.0.join("session.json"), &server.origin, MEMBER, "token");
    let worker = Worker::start(auth, MEMBER, false, Arc::new(|| {})).unwrap();
    worker.handle.barrier();

    let err = send_with(
        &worker.handle,
        "Slow".into(),
        None,
        true,
        Duration::from_millis(80),
    )
    .unwrap_err();
    assert_eq!(err.code, "timeout");
    assert!(err.message.contains(TS1), "{}", err.message);

    worker.stop_and_join();
}

#[test]
fn handle_rejects_invalid_inputs_before_worker_lookup() {
    let empty = handle(ControlCommand::SlippySend {
        prompt: "   ".into(),
        thread: None,
        wait: false,
        timeout_secs: None,
    })
    .unwrap_err();
    assert_eq!(empty.code, "invalid-value");

    let bad_thread = handle(ControlCommand::SlippySend {
        prompt: "hi".into(),
        thread: Some("not-a-ts".into()),
        wait: false,
        timeout_secs: None,
    })
    .unwrap_err();
    assert_eq!(bad_thread.code, "invalid-value");

    let bad_get = handle(ControlCommand::SlippyGet { ts: "bad".into() }).unwrap_err();
    assert_eq!(bad_get.code, "invalid-value");

    let bad_limit = handle(ControlCommand::SlippyList { limit: Some(0) }).unwrap_err();
    assert_eq!(bad_limit.code, "invalid-value");

    let bad_timeout = handle(ControlCommand::SlippySend {
        prompt: "hi".into(),
        thread: None,
        wait: true,
        timeout_secs: Some(0),
    })
    .unwrap_err();
    assert_eq!(bad_timeout.code, "invalid-value");
}
