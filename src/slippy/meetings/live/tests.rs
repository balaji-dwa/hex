use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::slippy::telemetry::Emitter;
use crate::slippy::tests::{Mock, TempDir};

static LIVE_TEST_LOCK: Mutex<()> = Mutex::new(());

fn wait_for(deadline: Duration, mut pred: impl FnMut() -> bool) {
    let started = Instant::now();
    while !pred() {
        assert!(
            started.elapsed() < deadline,
            "timed out waiting for live telemetry condition"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn prep_response(title: &str) -> Value {
    json!({
        "kind": "prep",
        "title": title,
        "asOfMs": 1_700_000_000_000_u64,
        "wordCount": 12,
        "capWords": 200,
        "bullets": [
            { "section": "Context", "text": "Brief summary", "priority": 1 }
        ]
    })
}

fn seed_state(recording_id: &str, title: &str) {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(Snapshot {
        recording_id: Some(recording_id.to_owned()),
        title: title.to_owned(),
        prep: None,
        prep_loading: true,
        cards: Vec::new(),
        streaming_ask: None,
        active_tasks: Vec::new(),
        asking: false,
        error: None,
    });
}

fn clear_state() {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[test]
fn live_meeting_emits_beacons_for_prep_refresh_inline_ask_and_async_polled_ask() {
    let _guard = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rec_id = "rec-live-telemetry-001";
    seed_state(rec_id, "Weekly sync");

    let ask_count = Arc::new(AtomicUsize::new(0));
    let poll_armed = Arc::new(AtomicBool::new(false));
    let srv_asks = Arc::clone(&ask_count);
    let srv_poll_armed = Arc::clone(&poll_armed);
    let turn_path = format!("/meetings/live/{rec_id}/turn");
    let events_path = format!("/meetings/live/{rec_id}/events");

    let live_server =
        Mock::start(
            move |request| match (request.method.as_str(), request.path.as_str()) {
                ("POST", "/meetings/live/prep") => (200, Vec::new(), prep_response("Weekly sync")),
                ("POST", path) if path == turn_path => {
                    let n = srv_asks.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        (
                            200,
                            Vec::new(),
                            json!({
                                "events": [{
                                    "seq": 1,
                                    "kind": "answer",
                                    "payload": {
                                        "question": "What is the target date?",
                                        "text": "Target date is Friday.",
                                        "sources": []
                                    }
                                }],
                                "activeTasks": []
                            }),
                        )
                    } else {
                        srv_poll_armed.store(true, Ordering::Release);
                        (200, Vec::new(), json!({ "events": [], "activeTasks": [] }))
                    }
                }
                ("GET", path) if path == events_path => {
                    if srv_poll_armed.swap(false, Ordering::AcqRel) {
                        (
                            200,
                            Vec::new(),
                            json!({
                                "nextSeq": 2,
                                "events": [{
                                    "seq": 2,
                                    "kind": "answer",
                                    "payload": {
                                        "question": "Who owns rollout?",
                                        "text": "Platform team owns rollout.",
                                        "sources": []
                                    }
                                }],
                                "activeTasks": []
                            }),
                        )
                    } else {
                        (
                            200,
                            Vec::new(),
                            json!({ "nextSeq": 1, "events": [], "activeTasks": [] }),
                        )
                    }
                }
                _ => (404, Vec::new(), json!({})),
            },
        );

    let telemetry_server = Mock::start(|request| {
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/api/hex/telemetry");
        (202, Vec::new(), json!({ "ok": true }))
    });

    let live_dir = TempDir::new();
    let tel_dir = TempDir::new();
    let live_origin = live_server.client(&live_dir.0).origin().to_owned();
    let live_session = live_dir.0.join("session.json");

    let (emitter, tel_handle) = Emitter::with_client(telemetry_server.client(&tel_dir.0));
    let (tx, rx) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);

    let meta = LiveSessionMeta {
        recording_id: rec_id.to_owned(),
        recording_started_ms: now_ms(),
        started_at: Instant::now(),
        title: "Weekly sync".to_owned(),
        attendees: Vec::new(),
        occurrence_start_ms: None,
        uid_hash: None,
        call_hash: None,
    };

    let worker = std::thread::spawn(move || {
        run_worker(
            meta,
            rx,
            worker_cancelled,
            Duration::from_millis(20),
            emitter,
            move || Client::new(live_session.clone(), &live_origin, Some("hex-test".into())).ok(),
        );
    });

    wait_for(Duration::from_secs(2), || {
        !telemetry_server.requests().is_empty()
    });

    tx.send(Command::RefreshPrep(Instant::now())).unwrap();
    wait_for(Duration::from_secs(2), || {
        telemetry_server.requests().len() >= 2
    });

    tx.send(Command::Ask(
        "What is the target date?".into(),
        Instant::now(),
    ))
    .unwrap();
    wait_for(Duration::from_secs(2), || {
        telemetry_server.requests().len() >= 3
    });

    tx.send(Command::Ask("Who owns rollout?".into(), Instant::now()))
        .unwrap();
    wait_for(Duration::from_secs(2), || {
        telemetry_server.requests().len() >= 5
    });

    cancelled.store(true, Ordering::Release);
    let _ = tx.send(Command::Stop);
    worker.join().unwrap();
    tel_handle.join().unwrap();
    clear_state();

    let beacons: Vec<Value> = telemetry_server
        .requests()
        .into_iter()
        .map(|req| serde_json::from_slice(&req.body).unwrap())
        .collect();
    assert_eq!(beacons.len(), 5);

    for beacon in &beacons {
        assert_eq!(beacon["flow"], "live_meeting");
        assert_eq!(beacon["origin"], "live");
        assert_eq!(beacon["recordingId"], rec_id);
    }

    for idx in [0, 1] {
        assert!(beacons[idx]["queueWaitMs"].as_f64().unwrap() >= 0.0);
        assert!(beacons[idx]["ackMs"].as_f64().unwrap() >= 0.0);
        assert!(beacons[idx]["firstRenderMs"].as_f64().unwrap() >= 0.0);
        assert!(beacons[idx]["payloadBytes"].as_u64().unwrap() > 0);
    }

    assert!(beacons[2]["queueWaitMs"].as_f64().unwrap() >= 0.0);
    assert!(beacons[2]["ackMs"].as_f64().unwrap() >= 0.0);
    assert!(beacons[2]["firstRenderMs"].as_f64().unwrap() >= 0.0);
    assert!(beacons[2]["payloadBytes"].as_u64().unwrap() > 0);

    assert!(beacons[3]["queueWaitMs"].as_f64().unwrap() >= 0.0);
    assert!(beacons[3]["ackMs"].as_f64().unwrap() >= 0.0);
    assert!(beacons[3].get("firstRenderMs").is_none());
    assert!(beacons[3]["payloadBytes"].as_u64().unwrap() > 0);

    assert!(beacons[4]["firstRenderMs"].as_f64().unwrap() >= 0.0);
    assert!(beacons[4].get("ackMs").is_none());
    assert!(beacons[4].get("queueWaitMs").is_none());
}

#[test]
fn enqueue_live_prioritizes_ask_and_cancel_and_coalesces_provisional() {
    let mut pending = VecDeque::new();
    let prov = |id: &str, text: &str| {
        Command::Provisional(TurnWire {
            id: id.into(),
            start_ms: 0,
            end_ms: 100,
            speaker: "You".into(),
            text: text.into(),
        })
    };
    enqueue_live(&mut pending, prov("p-1", "first"));
    enqueue_live(&mut pending, prov("p-2", "latest"));
    enqueue_live(&mut pending, Command::Entries(Arc::from([])));
    enqueue_live(&mut pending, Command::Ask("Q?".into(), Instant::now()));
    enqueue_live(&mut pending, Command::CancelTask("t-1".into()));
    enqueue_live(&mut pending, Command::Stop);

    let kinds: Vec<&str> = pending
        .iter()
        .map(|cmd| match cmd {
            Command::Stop => "stop",
            Command::Ask(..) => "ask",
            Command::CancelTask(..) => "cancel",
            Command::Entries(..) => "entries",
            Command::Speakers(..) => "speakers",
            Command::Provisional(t) => t.text.as_str(),
            Command::Feedback(..) => "feedback",
            Command::RefreshPrep(..) => "refresh",
            Command::Retitle(..) => "retitle",
        })
        .collect();
    assert_eq!(kinds, ["stop", "ask", "cancel", "entries", "latest"]);
}

#[test]
fn build_turns_resolves_call_app_names_and_clean_voice_labels_without_raw_ids() {
    use crate::meeting::{NameSource, SpeakerName, Speakers, VoiceCluster};

    let mut speakers = Speakers::default();
    let sarah = speakers.add(
        SpeakerName::parse("Sarah Chen").unwrap(),
        NameSource::CallApp,
    );
    let voice2 = speakers.add_voice(VoiceCluster::numbered(2).unwrap());
    let cal_guess = speakers.add(
        SpeakerName::parse("Calendar Guess").unwrap(),
        NameSource::Calendar,
    );
    let unknown_s4 = {
        let mut tmp = Speakers::default();
        let _ = tmp.add_voice(VoiceCluster::numbered(1).unwrap());
        let _ = tmp.add_voice(VoiceCluster::numbered(2).unwrap());
        let _ = tmp.add_voice(VoiceCluster::numbered(3).unwrap());
        tmp.add_voice(VoiceCluster::numbered(4).unwrap())
    };

    let entries = vec![
        TranscriptEntry {
            source: MeetingSource::Microphone,
            start_ms: 0,
            end_ms: 1000,
            text: "Hello".into(),
            speaker: None,
        },
        TranscriptEntry {
            source: MeetingSource::System,
            start_ms: 1000,
            end_ms: 2000,
            text: "Hi there".into(),
            speaker: Some(sarah),
        },
        TranscriptEntry {
            source: MeetingSource::System,
            start_ms: 2000,
            end_ms: 3000,
            text: "Question on pricing".into(),
            speaker: Some(voice2),
        },
        TranscriptEntry {
            source: MeetingSource::System,
            start_ms: 3000,
            end_ms: 4000,
            text: "Following up".into(),
            speaker: Some(cal_guess),
        },
        TranscriptEntry {
            source: MeetingSource::System,
            start_ms: 4000,
            end_ms: 5000,
            text: "Before table arrived".into(),
            speaker: Some(unknown_s4),
        },
        TranscriptEntry {
            source: MeetingSource::System,
            start_ms: 5000,
            end_ms: 6000,
            text: "Untagged remote".into(),
            speaker: None,
        },
    ];

    let turns = build_turns(&entries, 0, &speakers);
    let labels: Vec<&str> = turns.iter().map(|t| t.speaker.as_str()).collect();
    assert_eq!(
        labels,
        [
            "You",
            "Sarah Chen",
            "Speaker 2",
            "Speaker 3",
            "Speaker 4",
            "Remote"
        ]
    );
}

#[test]
fn live_worker_reuses_client_across_multiple_turns_and_polls() {
    let _guard = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rec_id = "rec-live-step2-001";
    seed_state(rec_id, "Pipeline review");

    let ask_count = Arc::new(AtomicUsize::new(0));
    let srv_asks = Arc::clone(&ask_count);
    let turn_path = format!("/meetings/live/{rec_id}/turn");
    let events_path = format!("/meetings/live/{rec_id}/events");

    let live_server =
        Mock::start(
            move |request| match (request.method.as_str(), request.path.as_str()) {
                ("POST", "/meetings/live/prep") => {
                    (200, Vec::new(), prep_response("Pipeline review"))
                }
                ("POST", path) if path == turn_path => {
                    let seq = srv_asks.fetch_add(1, Ordering::SeqCst) as u64 + 1;
                    (
                        200,
                        Vec::new(),
                        json!({
                            "events": [{
                                "seq": seq,
                                "kind": "answer",
                                "payload": { "question": "ARR?", "text": "$4.2M", "sources": [] }
                            }],
                            "activeTasks": []
                        }),
                    )
                }
                ("GET", path) if path == events_path => (
                    200,
                    Vec::new(),
                    json!({ "nextSeq": 2, "events": [], "activeTasks": [] }),
                ),
                _ => (404, Vec::new(), json!({})),
            },
        );

    let telemetry_server = Mock::start(|_| (202, Vec::new(), json!({ "ok": true })));
    let live_dir = TempDir::new();
    let tel_dir = TempDir::new();
    let live_origin = live_server.client(&live_dir.0).origin().to_owned();
    let live_session = live_dir.0.join("session.json");
    let client_builds = Arc::new(AtomicUsize::new(0));
    let builds = Arc::clone(&client_builds);

    let (emitter, tel_handle) = Emitter::with_client(telemetry_server.client(&tel_dir.0));
    let (tx, rx) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);
    let meta = LiveSessionMeta {
        recording_id: rec_id.to_owned(),
        recording_started_ms: now_ms(),
        started_at: Instant::now(),
        title: "Pipeline review".to_owned(),
        attendees: Vec::new(),
        occurrence_start_ms: None,
        uid_hash: None,
        call_hash: None,
    };

    let worker = std::thread::spawn(move || {
        run_worker(
            meta,
            rx,
            worker_cancelled,
            Duration::from_millis(500),
            emitter,
            move || {
                builds.fetch_add(1, Ordering::SeqCst);
                Client::new(live_session.clone(), &live_origin, Some("hex-test".into())).ok()
            },
        );
    });

    tx.send(Command::Ask("ARR?".into(), Instant::now()))
        .unwrap();
    tx.send(Command::Ask("ARR again?".into(), Instant::now()))
        .unwrap();
    wait_for(Duration::from_secs(2), || {
        telemetry_server.requests().len() >= 3
    });
    assert_eq!(ask_count.load(Ordering::SeqCst), 2);
    // All live session workers share a single cached Client instead of
    // rebuilding on every HTTP request (prep + 2 asks + polls + SSE).
    assert_eq!(client_builds.load(Ordering::SeqCst), 1);

    cancelled.store(true, Ordering::Release);
    let _ = tx.send(Command::Stop);
    worker.join().unwrap();
    tel_handle.join().unwrap();
    clear_state();
}

struct ConcurrentReq {
    method: String,
    path: String,
    query: String,
    body: Vec<u8>,
}

enum ConcurrentReply {
    Json(u16, Value),
    Sse(Vec<(Option<Arc<AtomicBool>>, String)>),
}

struct ConcurrentMock {
    origin: String,
    stop: Arc<AtomicBool>,
    accept_thread: Option<std::thread::JoinHandle<()>>,
    requests: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl ConcurrentMock {
    fn start(handler: impl Fn(&ConcurrentReq) -> ConcurrentReply + Send + Sync + 'static) -> Self {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(handler);

        let srv_stop = Arc::clone(&stop);
        let srv_reqs = Arc::clone(&requests);
        let accept_thread = std::thread::spawn(move || {
            let mut conns = Vec::new();
            for stream in listener.incoming() {
                if srv_stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut stream) = stream else {
                    continue;
                };
                let handler = Arc::clone(&handler);
                let reqs = Arc::clone(&srv_reqs);
                conns.push(std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let Ok(read_stream) = stream.try_clone() else {
                        return;
                    };
                    let mut reader = BufReader::new(read_stream);
                    let mut first = String::new();
                    if reader.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_owned();
                    let full_path = parts.next().unwrap_or_default().to_owned();
                    let (path, query) = match full_path.split_once('?') {
                        Some((p, q)) => (p.to_owned(), q.to_owned()),
                        None => (full_path, String::new()),
                    };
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
                    reqs.lock()
                        .unwrap()
                        .push((method.clone(), path.clone(), query.clone()));
                    let req = ConcurrentReq {
                        method,
                        path,
                        query,
                        body,
                    };
                    match handler(&req) {
                        ConcurrentReply::Json(status, value) => {
                            let bytes = serde_json::to_vec(&value).unwrap();
                            let hdr = format!(
                                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                bytes.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes());
                            let _ = stream.write_all(&bytes);
                            let _ = stream.flush();
                        }
                        ConcurrentReply::Sse(chunks) => {
                            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
                            if stream.write_all(hdr.as_bytes()).is_err() {
                                return;
                            }
                            let _ = stream.flush();
                            for (gate, chunk) in chunks {
                                if let Some(gate) = gate {
                                    let deadline = Instant::now() + Duration::from_secs(2);
                                    while !gate.load(Ordering::Acquire)
                                        && Instant::now() < deadline
                                    {
                                        std::thread::sleep(Duration::from_millis(5));
                                    }
                                }
                                if stream.write_all(chunk.as_bytes()).is_err() {
                                    return;
                                }
                                let _ = stream.flush();
                            }
                        }
                    }
                }));
            }
            for h in conns {
                let _ = h.join();
            }
        });

        Self {
            origin,
            stop,
            accept_thread: Some(accept_thread),
            requests,
        }
    }

    fn client(&self, dir: &std::path::Path) -> Client {
        crate::team_auth::test_client(
            dir.join("session.json"),
            &self.origin,
            "member-sub",
            "access-0",
        )
    }

    fn requests(&self) -> Vec<(String, String, String)> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for ConcurrentMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = std::net::TcpStream::connect(self.origin.trim_start_matches("http://"));
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn optimistic_cancel_removes_task_immediately_and_suppresses_stale_resurrection() {
    let _guard = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rec_id = "rec-live-opt-cancel-001";
    seed_state(rec_id, "Ops review");
    update_state(rec_id, |snap| {
        snap.active_tasks = vec![
            ActiveTask {
                id: "task-1".into(),
                topic: "Lookup pricing".into(),
                status: "running".into(),
            },
            ActiveTask {
                id: "task-2".into(),
                topic: "Check renewals".into(),
                status: "stabilizing".into(),
            },
        ];
    });

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    set_notifier(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));

    let cancel_gate = Arc::new(AtomicBool::new(false));
    let cancel_seen = Arc::new(AtomicBool::new(false));
    let srv_gate = Arc::clone(&cancel_gate);
    let srv_seen = Arc::clone(&cancel_seen);
    let turn_path = format!("/meetings/live/{rec_id}/turn");

    let server = ConcurrentMock::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/meetings/live/prep") => ConcurrentReply::Json(200, prep_response("Ops review")),
        ("POST", path) if path == turn_path => {
            let body: Value = serde_json::from_slice(&req.body).unwrap_or_default();
            if body.get("cancelTaskId").and_then(|v| v.as_str()) == Some("task-1") {
                srv_seen.store(true, Ordering::Release);
                while !srv_gate.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            ConcurrentReply::Json(
                200,
                json!({
                    "events": [],
                    "activeTasks": [
                        { "id": "task-2", "topic": "Check renewals", "status": "stabilizing" }
                    ]
                }),
            )
        }
        _ => ConcurrentReply::Json(404, json!({})),
    });

    let live_dir = TempDir::new();
    let origin = server.client(&live_dir.0).origin().to_owned();
    let session_path = live_dir.0.join("session.json");
    let sync = Arc::new(LiveSyncState::new(rec_id.to_owned(), now_ms()));
    let cancelled = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let (ask_tx, ask_rx) = mpsc::channel();
    let (control_tx, control_rx) = mpsc::channel();

    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(Session {
        local_id: "local-opt-cancel".into(),
        recording_id: rec_id.to_owned(),
        tx: tx.clone(),
        ask_tx: ask_tx.clone(),
        control_tx: control_tx.clone(),
        sync: Arc::clone(&sync),
        cancelled: Arc::clone(&cancelled),
    });

    let meta = LiveSessionMeta {
        recording_id: rec_id.to_owned(),
        recording_started_ms: now_ms(),
        started_at: Instant::now(),
        title: "Ops review".into(),
        attendees: Vec::new(),
        occurrence_start_ms: None,
        uid_hash: None,
        call_hash: None,
    };
    let worker_sync = Arc::clone(&sync);
    let worker_cancelled = Arc::clone(&cancelled);
    let worker = std::thread::spawn(move || {
        run_session(
            meta,
            worker_sync,
            rx,
            ask_tx,
            ask_rx,
            control_tx,
            control_rx,
            worker_cancelled,
            Duration::from_millis(50),
            Duration::from_millis(20),
            Emitter::noop(),
            move || Client::new(session_path.clone(), &origin, Some("hex-test".into())).ok(),
        );
    });

    let wakes_before = wakes.load(Ordering::SeqCst);
    let started = Instant::now();
    cancel_task("task-1".into());
    let ui_elapsed = started.elapsed();

    // UI state updated synchronously in well under 16 ms while network call is still gated.
    assert!(
        ui_elapsed < Duration::from_millis(16),
        "optimistic cancel took {ui_elapsed:?}"
    );
    assert!(wakes.load(Ordering::SeqCst) > wakes_before);
    let snap = snapshot();
    assert_eq!(snap.active_tasks.len(), 1);
    assert_eq!(snap.active_tasks[0].id, "task-2");

    // A stale in-flight response still listing task-1 must NOT resurrect it.
    sync.apply_wire_events(
        Vec::new(),
        vec![
            ActiveTask {
                id: "task-1".into(),
                topic: "Lookup pricing".into(),
                status: "running".into(),
            },
            ActiveTask {
                id: "task-2".into(),
                topic: "Check renewals".into(),
                status: "stabilizing".into(),
            },
        ],
        None,
        "member-sub",
        &Emitter::noop(),
        &cancelled,
    );
    assert_eq!(
        snapshot()
            .active_tasks
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        ["task-2"]
    );

    // Wait for backend to receive cancelTaskId, then release gate and shut down cleanly.
    wait_for(Duration::from_secs(2), || {
        cancel_seen.load(Ordering::Acquire)
    });
    cancel_gate.store(true, Ordering::Release);

    cancelled.store(true, Ordering::Release);
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let _ = tx.send(Command::Stop);
    worker.join().unwrap();
    clear_state();
}

#[test]
fn ask_and_cancel_never_block_behind_slow_turn_loop_or_each_other() {
    let _guard = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rec_id = "rec-live-unblocked-001";
    seed_state(rec_id, "Design review");
    update_state(rec_id, |snap| {
        snap.active_tasks = vec![ActiveTask {
            id: "task-stuck".into(),
            topic: "Deep CRM query".into(),
            status: "running".into(),
        }];
    });

    let prov_entered = Arc::new(AtomicBool::new(false));
    let prov_release = Arc::new(AtomicBool::new(false));
    let slow_ask_entered = Arc::new(AtomicBool::new(false));
    let slow_ask_release = Arc::new(AtomicBool::new(false));
    let cancel_finished = Arc::new(AtomicBool::new(false));

    let srv_prov_entered = Arc::clone(&prov_entered);
    let srv_prov_release = Arc::clone(&prov_release);
    let srv_ask_entered = Arc::clone(&slow_ask_entered);
    let srv_ask_release = Arc::clone(&slow_ask_release);
    let srv_cancel_finished = Arc::clone(&cancel_finished);
    let turn_path = format!("/meetings/live/{rec_id}/turn");

    let server = ConcurrentMock::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/meetings/live/prep") => {
            ConcurrentReply::Json(200, prep_response("Design review"))
        }
        ("POST", path) if path == turn_path => {
            let body: Value = serde_json::from_slice(&req.body).unwrap_or_default();
            if body.get("provisional").is_some() {
                srv_prov_entered.store(true, Ordering::Release);
                while !srv_prov_release.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return ConcurrentReply::Json(200, json!({ "events": [], "activeTasks": [] }));
            }
            if let Some(q) = body.get("ask").and_then(|v| v.as_str()) {
                if q == "Fast question?" {
                    return ConcurrentReply::Json(
                        200,
                        json!({
                            "events": [{
                                "seq": 1,
                                "kind": "answer",
                                "payload": { "question": q, "text": "Fast answer.", "sources": [] }
                            }],
                            "activeTasks": [{ "id": "task-stuck", "topic": "Deep CRM query", "status": "running" }]
                        }),
                    );
                }
                srv_ask_entered.store(true, Ordering::Release);
                while !srv_ask_release.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return ConcurrentReply::Json(
                    200,
                    json!({
                        "events": [{
                            "seq": 2,
                            "kind": "answer",
                            "payload": { "question": q, "text": "Slow answer.", "sources": [] }
                        }],
                        "activeTasks": []
                    }),
                );
            }
            if body.get("cancelTaskId").and_then(|v| v.as_str()) == Some("task-stuck") {
                srv_cancel_finished.store(true, Ordering::Release);
                return ConcurrentReply::Json(200, json!({ "events": [], "activeTasks": [] }));
            }
            ConcurrentReply::Json(200, json!({ "events": [], "activeTasks": [] }))
        }
        _ => ConcurrentReply::Json(404, json!({})),
    });

    let live_dir = TempDir::new();
    let origin = server.client(&live_dir.0).origin().to_owned();
    let session_path = live_dir.0.join("session.json");
    let sync = Arc::new(LiveSyncState::new(rec_id.to_owned(), now_ms()));
    let cancelled = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let (ask_tx, ask_rx) = mpsc::channel();
    let (control_tx, control_rx) = mpsc::channel();

    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(Session {
        local_id: "local-unblocked".into(),
        recording_id: rec_id.to_owned(),
        tx: tx.clone(),
        ask_tx: ask_tx.clone(),
        control_tx: control_tx.clone(),
        sync: Arc::clone(&sync),
        cancelled: Arc::clone(&cancelled),
    });

    let meta = LiveSessionMeta {
        recording_id: rec_id.to_owned(),
        recording_started_ms: now_ms(),
        started_at: Instant::now(),
        title: "Design review".into(),
        attendees: Vec::new(),
        occurrence_start_ms: None,
        uid_hash: None,
        call_hash: None,
    };
    let worker_sync = Arc::clone(&sync);
    let worker_cancelled = Arc::clone(&cancelled);
    let worker = std::thread::spawn(move || {
        run_session(
            meta,
            worker_sync,
            rx,
            ask_tx,
            ask_rx,
            control_tx,
            control_rx,
            worker_cancelled,
            Duration::from_millis(50),
            Duration::from_millis(20),
            Emitter::noop(),
            move || Client::new(session_path.clone(), &origin, Some("hex-test".into())).ok(),
        );
    });

    // 1. Stall the 1 Hz turn loop inside a provisional POST /turn.
    push_provisional(MeetingSource::System, 0, 1_000, "Talking about Q3".into());
    wait_for(Duration::from_secs(2), || {
        prov_entered.load(Ordering::Acquire)
    });

    // 2. Ask MUST complete immediately while the turn loop is STILL stalled!
    ask("Fast question?".into());
    wait_for(Duration::from_secs(2), || {
        snapshot()
            .cards
            .iter()
            .any(|c| c.kind == CardKind::Answer && c.text == "Fast answer.")
    });
    assert!(
        !prov_release.load(Ordering::Acquire),
        "turn loop must still be stalled"
    );

    // 3. Now ALSO stall the Ask worker on a slow question.
    ask("Slow question?".into());
    wait_for(Duration::from_secs(2), || {
        slow_ask_entered.load(Ordering::Acquire)
    });

    // 4. CancelTask MUST remove optimistically AND reach the server immediately
    //    while BOTH the turn loop AND the slow Ask are still blocked!
    cancel_task("task-stuck".into());
    assert!(snapshot().active_tasks.is_empty());
    wait_for(Duration::from_secs(2), || {
        cancel_finished.load(Ordering::Acquire)
    });
    assert!(!prov_release.load(Ordering::Acquire));
    assert!(!slow_ask_release.load(Ordering::Acquire));

    // Release stalled requests and shut down cleanly.
    prov_release.store(true, Ordering::Release);
    slow_ask_release.store(true, Ordering::Release);
    wait_for(Duration::from_secs(2), || {
        snapshot()
            .cards
            .iter()
            .any(|c| c.kind == CardKind::Answer && c.text == "Slow answer.")
    });

    cancelled.store(true, Ordering::Release);
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let _ = tx.send(Command::Stop);
    worker.join().unwrap();
    clear_state();
}

#[test]
fn sse_parser_handles_keepalive_snapshot_update_and_ask_delta() {
    use super::stream::{LiveStreamFrame, read_live_sse_stream};

    let sse = concat!(
        ": keepalive\n\n",
        "event: snapshot\n",
        "data: {\"nextSeq\":1,\"events\":[{\"seq\":1,\"kind\":\"whisper\",\"payload\":{\"text\":\"ARR is $4.2M\"}}],\"activeTasks\":[{\"id\":\"t-1\",\"topic\":\"Pricing\",\"status\":\"running\"}]}\n\n",
        "event: ask_delta\n",
        "data: {\"question\":\"Who owns rollout?\",\"text\":\"Platform\",\"done\":false}\n\n",
        "event: ask_delta\n",
        "data: {\"question\":\"Who owns rollout?\",\"text\":\"Platform team.\",\"done\":true}\n\n",
        "event: update\n",
        "data: {\"nextSeq\":2,\"events\":[{\"seq\":2,\"kind\":\"answer\",\"payload\":{\"question\":\"Who owns rollout?\",\"text\":\"Platform team.\",\"sources\":[]}}],\"activeTasks\":[]}\n\n",
        "event: ignored_custom\n",
        "data: {\"foo\":true}\n\n",
    );

    let cancel = AtomicBool::new(false);
    let mut frames = Vec::new();
    read_live_sse_stream(sse.as_bytes(), &cancel, &mut |frame| frames.push(frame));

    assert_eq!(frames.len(), 4);
    assert!(matches!(
        &frames[0],
        LiveStreamFrame::Snapshot(p)
            if p.next_seq == 1 && p.events.len() == 1 && p.active_tasks.len() == 1
    ));
    assert!(matches!(
        &frames[1],
        LiveStreamFrame::AskDelta(d)
            if d.question == "Who owns rollout?" && d.text == "Platform" && !d.done
    ));
    assert!(matches!(
        &frames[2],
        LiveStreamFrame::AskDelta(d) if d.text == "Platform team." && d.done
    ));
    assert!(matches!(
        &frames[3],
        LiveStreamFrame::Update(p)
            if p.next_seq == 2 && p.events.len() == 1 && p.active_tasks.is_empty()
    ));
}

#[test]
fn sse_streams_snapshot_ask_delta_update_and_falls_back_to_polling_on_disconnect() {
    let _guard = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rec_id = "rec-live-sse-001";
    seed_state(rec_id, "Exec sync");

    let stream_calls = Arc::new(AtomicUsize::new(0));
    let sse_phase_saw_delta = Arc::new(AtomicBool::new(false));
    let stream_path = format!("/meetings/live/{rec_id}/stream");
    let events_path = format!("/meetings/live/{rec_id}/events");

    let srv_stream_calls = Arc::clone(&stream_calls);
    let srv_saw_delta = Arc::clone(&sse_phase_saw_delta);
    let server = ConcurrentMock::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/meetings/live/prep") => ConcurrentReply::Json(200, prep_response("Exec sync")),
        ("GET", path) if path == stream_path => {
            let call = srv_stream_calls.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                // Stream snapshot -> ask_delta -> wait until client observed streaming_ask -> final answer -> close.
                let chunk1 = concat!(
                    ": keepalive\n\n",
                    "event: snapshot\n",
                    "data: {\"nextSeq\":1,\"events\":[{\"seq\":1,\"kind\":\"whisper\",\"payload\":{\"text\":\"Margin is 78%\"}}],\"activeTasks\":[{\"id\":\"t-9\",\"topic\":\"Renewal terms\",\"status\":\"running\"}]}\n\n",
                    "event: ask_delta\n",
                    "data: {\"question\":\"When is renewal?\",\"text\":\"Renewal is in\",\"done\":false}\n\n",
                )
                .to_owned();
                let chunk2 = concat!(
                    "event: ask_delta\n",
                    "data: {\"question\":\"When is renewal?\",\"text\":\"Renewal is in October.\",\"done\":true}\n\n",
                    "event: update\n",
                    "data: {\"nextSeq\":2,\"events\":[{\"seq\":2,\"kind\":\"answer\",\"payload\":{\"question\":\"When is renewal?\",\"text\":\"Renewal is in October.\",\"sources\":[{\"label\":\"CRM\"}]}}],\"activeTasks\":[]}\n\n",
                )
                .to_owned();
                ConcurrentReply::Sse(vec![
                    (None, chunk1),
                    (Some(Arc::clone(&srv_saw_delta)), chunk2),
                ])
            } else {
                // On reconnect after disconnect, return 404 to trigger clean polling fallback.
                ConcurrentReply::Json(404, json!({}))
            }
        }
        ("GET", path) if path == events_path => {
            // Fallback polling must resume with `after=2` and deliver seq 3.
            if req.query == "after=2" {
                ConcurrentReply::Json(
                    200,
                    json!({
                        "nextSeq": 3,
                        "events": [{
                            "seq": 3,
                            "kind": "subagent",
                            "payload": {
                                "kind": "finding",
                                "topic": "Renewal terms",
                                "text": "3-year enterprise lock."
                            }
                        }],
                        "activeTasks": []
                    }),
                )
            } else {
                ConcurrentReply::Json(
                    200,
                    json!({ "nextSeq": 3, "events": [], "activeTasks": [] }),
                )
            }
        }
        _ => ConcurrentReply::Json(404, json!({})),
    });

    let live_dir = TempDir::new();
    let origin = server.client(&live_dir.0).origin().to_owned();
    let session_path = live_dir.0.join("session.json");
    let (tx, rx) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);

    let meta = LiveSessionMeta {
        recording_id: rec_id.to_owned(),
        recording_started_ms: now_ms(),
        started_at: Instant::now(),
        title: "Exec sync".into(),
        attendees: Vec::new(),
        occurrence_start_ms: None,
        uid_hash: None,
        call_hash: None,
    };

    let worker = std::thread::spawn(move || {
        run_worker(
            meta,
            rx,
            worker_cancelled,
            Duration::from_millis(25),
            Emitter::noop(),
            move || Client::new(session_path.clone(), &origin, Some("hex-test".into())).ok(),
        );
    });

    // 1. Live streaming_ask partial text + snapshot whisper + active task arrive via SSE.
    wait_for(Duration::from_secs(2), || {
        let s = snapshot();
        s.streaming_ask
            .as_ref()
            .is_some_and(|a| a.question == "When is renewal?" && a.text == "Renewal is in")
            && s.cards
                .iter()
                .any(|c| c.seq == 1 && c.kind == CardKind::Whisper)
            && s.active_tasks.iter().any(|t| t.id == "t-9")
    });
    sse_phase_saw_delta.store(true, Ordering::Release);

    // 2. Final answer arrives over SSE `update`, clearing streaming_ask and active_tasks.
    wait_for(Duration::from_secs(2), || {
        let s = snapshot();
        s.streaming_ask.is_none()
            && s.active_tasks.is_empty()
            && s.cards.iter().any(|c| {
                c.seq == 2
                    && c.kind == CardKind::Answer
                    && c.text == "Renewal is in October."
                    && c.sources == ["CRM"]
            })
    });

    // 3. After SSE closes and reconnect gets 404, polling fallback resumes at after=2
    //    and delivers the seq=3 finding cleanly!
    wait_for(Duration::from_secs(2), || {
        snapshot().cards.iter().any(|c| {
            c.seq == 3 && c.kind == CardKind::Finding && c.text == "3-year enterprise lock."
        })
    });

    // Confirm SSE reconnect resumed from the latest cursor (>= 2) before falling back on 404.
    wait_for(Duration::from_secs(2), || {
        stream_calls.load(Ordering::Acquire) >= 2
    });
    let reqs = server.requests();
    assert!(
        reqs.iter().any(|(m, p, q)| m == "GET"
            && p == &format!("/meetings/live/{rec_id}/stream")
            && (q == "after=2" || q == "after=3")),
        "expected SSE reconnect with after>=2, saw {reqs:?}"
    );

    cancelled.store(true, Ordering::Release);
    let _ = tx.send(Command::Stop);
    worker.join().unwrap();
    clear_state();
}
