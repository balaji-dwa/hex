use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::slippy::bundle;
use crate::slippy::client::Origin;
use crate::slippy::sync::{SubmitPayload, Worker};
use crate::slippy::tests::{MEMBER, Mock, TempDir};

const TS_A: &str = "991795815721.000001";
const TS_B: &str = "991795815722.000001";
const REPLY_1: &str = "991795815721.000010";
const REPLY_2: &str = "991795815721.000020";

fn tiny_png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 4, 4);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[128_u8; 4 * 4 * 3])
        .unwrap();
    out
}

fn task_json(ts: &str, origin: &str, status: &str, seq: u64) -> Value {
    json!({
        "ts": ts,
        "origin": origin,
        "title": "Sample task",
        "status": status,
        "seq": seq,
        "createdAt": 1_700_000_000_000_u64,
        "updatedAt": 1_700_000_000_000_u64 + seq,
    })
}

fn wait_for(deadline: Duration, mut pred: impl FnMut() -> bool) {
    let started = Instant::now();
    while !pred() {
        assert!(
            started.elapsed() < deadline,
            "timed out waiting for telemetry condition"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn beacon_json_schema_camel_case_and_omits_none() {
    let full = Beacon {
        flow: Flow::FnUi,
        origin: Some(TelemetryOrigin::Dictation),
        thread_ts: Some(TS_A.into()),
        recording_id: Some("rec-123".into()),
        encode_ms: Some(1.25),
        queue_wait_ms: Some(2.5),
        ack_ms: Some(45.75),
        first_render_ms: Some(50.0),
        first_token_ms: Some(120.5),
        final_render_ms: Some(410.25),
        payload_bytes: Some(256),
    };
    let bytes = encode_beacon(&full).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        value,
        json!({
            "flow": "fn_ui",
            "origin": "dictation",
            "threadTs": TS_A,
            "recordingId": "rec-123",
            "encodeMs": 1.25,
            "queueWaitMs": 2.5,
            "ackMs": 45.75,
            "firstRenderMs": 50.0,
            "firstTokenMs": 120.5,
            "finalRenderMs": 410.25,
            "payloadBytes": 256,
        })
    );

    let minimal = Beacon {
        flow: Flow::Followup,
        origin: None,
        thread_ts: None,
        recording_id: None,
        encode_ms: None,
        queue_wait_ms: None,
        ack_ms: None,
        first_render_ms: None,
        first_token_ms: None,
        final_render_ms: None,
        payload_bytes: None,
    };
    let bytes = encode_beacon(&minimal).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value, json!({ "flow": "followup" }));

    for (flow, expected) in [
        (Flow::FnUi, "fn_ui"),
        (Flow::Annotate, "annotate"),
        (Flow::Screenshot, "screenshot"),
        (Flow::LiveMeeting, "live_meeting"),
        (Flow::Followup, "followup"),
    ] {
        assert_eq!(serde_json::to_value(flow).unwrap(), json!(expected));
    }

    for (origin, expected) in [
        (TelemetryOrigin::from(Origin::Dictation), "dictation"),
        (TelemetryOrigin::from(Origin::Screenshot), "screenshot"),
        (TelemetryOrigin::from(Origin::Annotate), "annotate"),
        (TelemetryOrigin::Live, "live"),
    ] {
        assert_eq!(serde_json::to_value(origin).unwrap(), json!(expected));
    }
}

#[test]
fn boundary_validation_sanitizes_invalid_fields_and_size_cap() {
    assert_eq!(duration_ms(Duration::from_micros(12_346)), 12.35);
    assert_eq!(duration_ms(Duration::from_micros(12_344)), 12.34);

    let invalid = Beacon {
        flow: Flow::Annotate,
        origin: Some(TelemetryOrigin::Annotate),
        thread_ts: Some(String::new()),
        recording_id: Some("r".repeat(121)),
        encode_ms: Some(f64::NAN),
        queue_wait_ms: Some(f64::INFINITY),
        ack_ms: Some(f64::NEG_INFINITY),
        first_render_ms: Some(-0.01),
        first_token_ms: Some(3_600_000.01),
        final_render_ms: Some(-0.0),
        payload_bytes: Some(50_000_001),
    };
    let value: Value = serde_json::from_slice(&encode_beacon(&invalid).unwrap()).unwrap();
    assert_eq!(
        value,
        json!({
            "flow": "annotate",
            "origin": "annotate",
            "finalRenderMs": 0.0,
        })
    );

    let too_long_ts = Beacon {
        thread_ts: Some("t".repeat(65)),
        recording_id: Some(String::new()),
        ..invalid.clone()
    };
    let value: Value = serde_json::from_slice(&encode_beacon(&too_long_ts).unwrap()).unwrap();
    assert!(value.get("threadTs").is_none());
    assert!(value.get("recordingId").is_none());

    let at_bounds = Beacon {
        flow: Flow::LiveMeeting,
        origin: Some(TelemetryOrigin::Live),
        thread_ts: Some("t".repeat(64)),
        recording_id: Some("r".repeat(120)),
        encode_ms: Some(0.0),
        queue_wait_ms: Some(3_600_000.0),
        ack_ms: None,
        first_render_ms: None,
        first_token_ms: None,
        final_render_ms: None,
        payload_bytes: Some(50_000_000),
    };
    let encoded = encode_beacon(&at_bounds).unwrap();
    let value: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(value["threadTs"].as_str().unwrap().len(), 64);
    assert_eq!(value["recordingId"].as_str().unwrap().len(), 120);
    assert_eq!(value["encodeMs"], json!(0.0));
    assert_eq!(value["queueWaitMs"], json!(3_600_000.0));
    assert_eq!(value["payloadBytes"], json!(50_000_000));

    assert_eq!(MAX_BEACON_BYTES, 4096);
    assert!(encode_beacon_capped(&at_bounds, encoded.len()).is_some());
    assert!(encode_beacon_capped(&at_bounds, encoded.len() - 1).is_none());
}

#[test]
fn bounded_channel_drops_excess_without_blocking() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    let (emitter, handle) = Emitter::with_capacity_and_sink(2, move |_member, _beacon| {
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        }
    });

    let sample = live_beacon("rec-drop", Some(1.0), Some(2.0), None, Some(10));
    emitter.emit(MEMBER, sample.clone());
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let emit_started = Instant::now();
    for _ in 0..20 {
        emitter.emit(MEMBER, sample.clone());
    }
    assert!(emit_started.elapsed() < Duration::from_millis(200));

    release_tx.send(()).unwrap();
    drop(emitter);
    handle.join().unwrap();

    let processed = count.load(Ordering::SeqCst);
    assert!(
        (1..=3).contains(&processed),
        "expected 1 in-flight + up to 2 queued, got {processed}"
    );

    Emitter::noop().emit(MEMBER, sample);
}

#[test]
fn emitter_with_client_posts_authorized_beacons_without_retrying() {
    let dir = TempDir::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = Arc::clone(&calls);
    let server = Mock::start(move |request| {
        let n = server_calls.fetch_add(1, Ordering::SeqCst);
        match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/api/hex/telemetry") if n < 2 => (202, Vec::new(), json!({ "ok": true })),
            ("POST", "/api/hex/telemetry") => (500, Vec::new(), json!({ "error": "boom" })),
            _ => (404, Vec::new(), json!({})),
        }
    });

    let (emitter, handle) = Emitter::with_client(server.client(&dir.0));
    emitter.emit(
        MEMBER,
        ack_beacon(
            Flow::FnUi,
            Some(TelemetryOrigin::Dictation),
            TS_A.into(),
            None,
            0.5,
            12.25,
            128,
        ),
    );
    emitter.emit(
        MEMBER,
        live_beacon("rec-001", Some(1.0), Some(15.0), Some(16.0), Some(200)),
    );
    emitter.emit(MEMBER, live_beacon("rec-002", None, None, Some(22.0), None));
    drop(emitter);
    handle.join().unwrap();

    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    for req in &requests {
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/api/hex/telemetry");
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer access-0")
        );
        assert_eq!(
            req.headers.get("content-type").map(String::as_str),
            Some("application/json")
        );
    }

    let first: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        first,
        json!({
            "flow": "fn_ui",
            "origin": "dictation",
            "threadTs": TS_A,
            "queueWaitMs": 0.5,
            "ackMs": 12.25,
            "payloadBytes": 128,
        })
    );
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(
        second,
        json!({
            "flow": "live_meeting",
            "origin": "live",
            "recordingId": "rec-001",
            "queueWaitMs": 1.0,
            "ackMs": 15.0,
            "firstRenderMs": 16.0,
            "payloadBytes": 200,
        })
    );
}

#[test]
fn pending_submissions_tracks_deduplicates_clears_and_evicts() {
    let base = Instant::now();
    let mut pending = PendingSubmissions::default();

    pending.track(
        TS_A.into(),
        PendingSubmission {
            flow: Flow::Followup,
            origin: Some(TelemetryOrigin::Dictation),
            enqueued_at: base,
            prev_reply_ts: Some(REPLY_1.into()),
        },
    );

    assert!(
        pending
            .complete(TS_A, Some(REPLY_1), false, base + Duration::from_millis(50))
            .is_none()
    );
    assert!(
        pending
            .complete(TS_A, None, false, base + Duration::from_millis(80))
            .is_none()
    );

    let done = pending
        .complete(
            TS_A,
            Some(REPLY_2),
            false,
            base + Duration::from_millis(125),
        )
        .unwrap();
    assert_eq!(done.flow, Flow::Followup);
    assert_eq!(done.origin, Some(TelemetryOrigin::Dictation));
    assert_eq!(done.thread_ts.as_deref(), Some(TS_A));
    assert_eq!(done.final_render_ms, Some(125.0));
    assert!(
        pending
            .complete(
                TS_A,
                Some("991795815721.000030"),
                false,
                base + Duration::from_millis(200)
            )
            .is_none()
    );

    pending.track(
        TS_B.into(),
        PendingSubmission {
            flow: Flow::FnUi,
            origin: Some(TelemetryOrigin::Dictation),
            enqueued_at: base,
            prev_reply_ts: None,
        },
    );
    assert!(
        pending
            .complete(TS_B, None, true, base + Duration::from_millis(40))
            .is_none()
    );
    assert!(
        pending
            .complete(TS_B, Some(REPLY_1), false, base + Duration::from_millis(60))
            .is_none()
    );

    let mut bounded = PendingSubmissions::default();
    for i in 0..=MAX_PENDING {
        bounded.track(
            format!("ts-{i}"),
            PendingSubmission {
                flow: Flow::FnUi,
                origin: Some(TelemetryOrigin::Dictation),
                enqueued_at: base + Duration::from_millis(i as u64),
                prev_reply_ts: None,
            },
        );
    }
    assert_eq!(bounded.entries.len(), MAX_PENDING);
    assert!(!bounded.entries.contains_key("ts-0"));
    assert!(bounded.entries.contains_key(&format!("ts-{MAX_PENDING}")));

    assert!(
        bounded
            .complete(
                &format!("ts-{MAX_PENDING}"),
                Some(REPLY_1),
                false,
                base + Duration::from_secs(3605),
            )
            .is_none()
    );
    assert!(bounded.entries.is_empty());
}

#[test]
fn worker_emits_dictation_and_followup_ack_and_final_render_beacons() {
    struct ServerState {
        list_tasks: Vec<Value>,
        cursor: u64,
        detail_task: Value,
        messages: Vec<Value>,
        post_create_bytes: usize,
        post_reply_bytes: usize,
    }

    let state = Arc::new(Mutex::new(ServerState {
        list_tasks: Vec::new(),
        cursor: 0,
        detail_task: task_json(TS_A, "dictation", "queued", 1),
        messages: vec![json!({
            "ts": TS_A,
            "role": "user",
            "text": "Draft note",
            "files": [],
        })],
        post_create_bytes: 0,
        post_reply_bytes: 0,
    }));

    let srv_state = Arc::clone(&state);
    let server = Mock::start(move |request| {
        let mut s = srv_state.lock().unwrap();
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/hex/tasks") => (
                200,
                Vec::new(),
                json!({ "cursor": s.cursor, "tasks": s.list_tasks }),
            ),
            ("POST", "/api/hex/tasks") => {
                s.post_create_bytes = request.body.len();
                let created = task_json(TS_A, "dictation", "queued", 1);
                s.list_tasks = vec![created.clone()];
                s.cursor = 1;
                (
                    202,
                    Vec::new(),
                    json!({ "task": created, "deduplicated": false }),
                )
            }
            ("POST", path) if path == format!("/api/hex/tasks/{TS_A}/messages") => {
                s.post_reply_bytes = request.body.len();
                let running = task_json(TS_A, "dictation", "running", 3);
                s.list_tasks = vec![running.clone()];
                s.cursor = 3;
                (
                    202,
                    Vec::new(),
                    json!({ "task": running, "messageTs": "991795815721.000015", "deduplicated": false }),
                )
            }
            ("GET", path) if path == format!("/api/hex/tasks/{TS_A}") => (
                200,
                Vec::new(),
                json!({ "task": s.detail_task, "messages": s.messages }),
            ),
            _ => (404, Vec::new(), json!({})),
        }
    });

    let telemetry_server = Mock::start(|request| {
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/api/hex/telemetry");
        (202, Vec::new(), json!({ "ok": true }))
    });

    let dir = TempDir::new();
    let tel_dir = TempDir::new();
    let (emitter, tel_handle) = Emitter::with_client(telemetry_server.client(&tel_dir.0));
    let worker = Worker::start_with_telemetry(
        server.client(&dir.0),
        MEMBER,
        false,
        Arc::new(|| {}),
        emitter,
    )
    .unwrap();

    let task = worker
        .handle
        .dictation("Check quarterly summary".into())
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    assert_eq!(task.ts, TS_A);

    wait_for(Duration::from_secs(2), || {
        !telemetry_server.requests().is_empty()
    });

    {
        let mut s = state.lock().unwrap();
        let done = task_json(TS_A, "dictation", "done", 2);
        s.list_tasks = vec![done.clone()];
        s.detail_task = done;
        s.cursor = 2;
        s.messages.push(json!({
            "ts": REPLY_1,
            "role": "assistant",
            "text": "Summary ready.",
            "files": [],
        }));
    }
    worker.handle.poll_now();
    wait_for(Duration::from_secs(2), || {
        telemetry_server.requests().len() >= 2
    });

    let replied = worker
        .handle
        .reply(TS_A.into(), "Add bullet points".into())
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    assert_eq!(replied.ts, TS_A);
    wait_for(Duration::from_secs(2), || {
        telemetry_server.requests().len() >= 3
    });

    {
        let mut s = state.lock().unwrap();
        let stale = task_json(TS_A, "dictation", "waiting", 4);
        s.list_tasks = vec![stale.clone()];
        s.detail_task = stale;
        s.cursor = 4;
    }
    worker.handle.poll_now();
    wait_for(Duration::from_secs(2), || {
        worker
            .handle
            .snapshot()
            .tasks
            .iter()
            .any(|t| t.ts == TS_A && t.seq == 4)
    });
    assert_eq!(telemetry_server.requests().len(), 3);

    {
        let mut s = state.lock().unwrap();
        let done = task_json(TS_A, "dictation", "done", 5);
        s.list_tasks = vec![done.clone()];
        s.detail_task = done;
        s.cursor = 5;
        s.messages.push(json!({
            "ts": REPLY_2,
            "role": "assistant",
            "text": "Updated with bullets.",
            "files": [],
        }));
    }
    worker.handle.poll_now();
    wait_for(Duration::from_secs(2), || {
        telemetry_server.requests().len() >= 4
    });

    worker.stop_and_join();
    tel_handle.join().unwrap();

    let beacons: Vec<Value> = telemetry_server
        .requests()
        .into_iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(beacons.len(), 4);

    let (create_bytes, reply_bytes) = {
        let s = state.lock().unwrap();
        (s.post_create_bytes as u64, s.post_reply_bytes as u64)
    };

    assert_eq!(beacons[0]["flow"], "fn_ui");
    assert_eq!(beacons[0]["origin"], "dictation");
    assert_eq!(beacons[0]["threadTs"], TS_A);
    assert!(beacons[0].get("encodeMs").is_none());
    assert!(beacons[0]["queueWaitMs"].as_f64().unwrap() >= 0.0);
    assert!(beacons[0]["ackMs"].as_f64().unwrap() >= 0.0);
    assert_eq!(beacons[0]["payloadBytes"], json!(create_bytes));

    assert_eq!(beacons[1]["flow"], "fn_ui");
    assert_eq!(beacons[1]["origin"], "dictation");
    assert_eq!(beacons[1]["threadTs"], TS_A);
    assert!(beacons[1]["finalRenderMs"].as_f64().unwrap() >= 0.0);

    assert_eq!(beacons[2]["flow"], "followup");
    assert_eq!(beacons[2]["origin"], "dictation");
    assert_eq!(beacons[2]["threadTs"], TS_A);
    assert!(beacons[2]["queueWaitMs"].as_f64().unwrap() >= 0.0);
    assert!(beacons[2]["ackMs"].as_f64().unwrap() >= 0.0);
    assert_eq!(beacons[2]["payloadBytes"], json!(reply_bytes));

    assert_eq!(beacons[3]["flow"], "followup");
    assert_eq!(beacons[3]["origin"], "dictation");
    assert_eq!(beacons[3]["threadTs"], TS_A);
    assert!(beacons[3]["finalRenderMs"].as_f64().unwrap() >= 0.0);
}

#[test]
fn worker_emits_screenshot_and_annotation_bundle_encode_ms() {
    let dir = TempDir::new();
    let bundle_dir = dir.0.join("sample.hexannotation");
    std::fs::create_dir(&bundle_dir).unwrap();
    std::fs::write(bundle_dir.join("sheet.png"), tiny_png()).unwrap();
    let manifest: scrawl_capture::model::ScrawlBundle = serde_json::from_value(json!({
        "version": 1,
        "id": "sample",
        "createdAtMs": 1_700_000_000_000_u64,
        "durationMs": 500,
        "target": {
            "mode": "display",
            "displayId": 1,
            "frame": { "x": 0.0, "y": 0.0, "width": 4.0, "height": 4.0, "scale": 1.0 }
        },
        "transcript": { "source": "mic", "text": "Fix spacing", "segments": [] },
        "strokes": [],
        "marks": [],
        "events": [],
        "keyframes": [],
        "contactSheet": "sheet.png",
    }))
    .unwrap();
    scrawl_capture::bundle::publish(&bundle_dir, &manifest).unwrap();

    let next_ts = Arc::new(AtomicUsize::new(0));
    let server_ts = Arc::clone(&next_ts);
    let server =
        Mock::start(
            move |request| match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/api/hex/tasks") => (200, Vec::new(), json!({ "cursor": 0, "tasks": [] })),
                ("POST", "/api/hex/tasks") => {
                    let n = server_ts.fetch_add(1, Ordering::SeqCst);
                    let (ts, origin) = if n == 0 {
                        (TS_A, "screenshot")
                    } else {
                        (TS_B, "annotate")
                    };
                    (
                        202,
                        Vec::new(),
                        json!({
                            "task": task_json(ts, origin, "queued", (n + 1) as u64),
                            "deduplicated": false,
                        }),
                    )
                }
                _ => (404, Vec::new(), json!({})),
            },
        );

    let recorded = Arc::new(Mutex::new(Vec::<Beacon>::new()));
    let sink_log = Arc::clone(&recorded);
    let (emitter, tel_handle) = Emitter::with_capacity_and_sink(16, move |_member, beacon| {
        sink_log.lock().unwrap().push(beacon);
    });

    let worker = Worker::start_with_telemetry(
        server.client(&dir.0),
        MEMBER,
        false,
        Arc::new(|| {}),
        emitter,
    )
    .unwrap();

    let shot_task = worker
        .handle
        .image(Origin::Screenshot, tiny_png(), "Check contrast".into())
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    assert_eq!(shot_task.ts, TS_A);

    let bundle_path = bundle_dir.clone();
    let ann_task = worker
        .handle
        .submit_payload(move || {
            let payload = bundle::read(&bundle_path)?;
            Ok(SubmitPayload {
                origin: Origin::Annotate,
                text: payload.text,
                files: vec![payload.attachment],
                destination: crate::slippy::SubmitDestination::Recent(payload.thread_key),
                idempotency_key: None,
                encode_ms: Some(payload.encode_ms),
            })
        })
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    assert_eq!(ann_task.ts, TS_B);

    worker.stop_and_join();
    tel_handle.join().unwrap();

    let beacons = recorded.lock().unwrap();
    assert_eq!(beacons.len(), 2);

    assert_eq!(beacons[0].flow, Flow::Screenshot);
    assert_eq!(beacons[0].origin, Some(TelemetryOrigin::Screenshot));
    assert_eq!(beacons[0].thread_ts.as_deref(), Some(TS_A));
    assert!(beacons[0].encode_ms.is_some_and(|v| v >= 0.0));
    assert!(beacons[0].queue_wait_ms.is_some_and(|v| v >= 0.0));
    assert!(beacons[0].ack_ms.is_some_and(|v| v >= 0.0));
    assert!(beacons[0].payload_bytes.is_some_and(|b| b > 0));

    assert_eq!(beacons[1].flow, Flow::Annotate);
    assert_eq!(beacons[1].origin, Some(TelemetryOrigin::Annotate));
    assert_eq!(beacons[1].thread_ts.as_deref(), Some(TS_B));
    assert!(beacons[1].encode_ms.is_some_and(|v| v >= 0.0));
    assert!(beacons[1].queue_wait_ms.is_some_and(|v| v >= 0.0));
    assert!(beacons[1].ack_ms.is_some_and(|v| v >= 0.0));
    assert!(beacons[1].payload_bytes.is_some_and(|b| b > 0));
}
