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
