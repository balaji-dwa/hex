use super::*;
use crate::slippy::{SubmitDestination, SubmitPayload, VISUAL_PNG_NAMES, VISUAL_WEBP_NAMES};
use std::sync::mpsc;

const M1: &str = "991795815721.000002";
const M2: &str = "991795815721.000003";

fn visual(destination: SubmitDestination, key: &str) -> SubmitPayload {
    let files = VISUAL_WEBP_NAMES
        .iter()
        .enumerate()
        .map(|(i, &name)| Attachment {
            name,
            mime_type: "image/webp",
            raw: vec![i as u8, 42],
        })
        .collect();
    SubmitPayload {
        origin: Origin::Annotate,
        text: "Use these views".into(),
        files,
        destination,
        idempotency_key: Some(key.into()),
        encode_ms: None,
    }
}

fn listed() -> Value {
    json!({"cursor": 0, "tasks": []})
}

fn accepted(seq: u64, message: &str) -> Value {
    json!({"task": task(TS, "queued", seq), "messageTs": message, "deduplicated": false})
}

#[test]
fn prepared_write_finishes_during_blocked_initial_poll() {
    // Hold the GET socket open independently of the POST listener.
    let dir = TempDir::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let auth = test_client(dir.0.join("session.json"), &origin, MEMBER, "access-0");
    let (ready, started) = mpsc::channel();
    let (done, completed) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut poll, _) = listener.accept().unwrap();
        assert_eq!(read(&mut poll).unwrap().method, "GET");
        let delayed = thread::spawn(move || {
            ready.send(()).unwrap();
            thread::sleep(Duration::from_millis(500));
            done.send(()).unwrap();
            respond(
                &mut poll,
                200,
                &[],
                &json!({"cursor": 3, "tasks": [task(TS, "done", 3)]}),
            );
        });
        let (mut write, _) = listener.accept().unwrap();
        let request = read(&mut write).unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/api/hex/tasks");
        respond(&mut write, 202, &[], &accepted(2, M1));
        delayed.join().unwrap();
        // Even a completion already present in that late initial snapshot
        // must be delivered as an answer to our write, not old history.
        let (mut delta, _) = listener.accept().unwrap();
        assert_eq!(read(&mut delta).unwrap().query["since"], "2");
        respond(
            &mut delta,
            200,
            &[],
            &json!({"cursor": 3, "tasks": [task(TS, "done", 3)]}),
        );
        let (mut detail, _) = listener.accept().unwrap();
        assert_eq!(
            read(&mut detail).unwrap().path,
            format!("/api/hex/tasks/{TS}")
        );
        respond(
            &mut detail,
            200,
            &[],
            &json!({
                "task": task(TS, "done", 3),
                "messages": [{"ts": M2, "role": "assistant", "text": "Ready", "files": []}]
            }),
        );
    });
    let worker = Worker::start_for_mode(auth, MEMBER, false, true, Arc::new(|| {})).unwrap();
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    let sent = worker
        .handle
        .submit_prepared(
            visual(SubmitDestination::Primary, "capture-1"),
            Arc::default(),
        )
        .unwrap()
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert_eq!(sent.seq, 2);
    assert!(matches!(
        completed.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    wait_until("completion after the first poll", || {
        !posted(TS).is_empty() && worker.handle.snapshot().tasks[0].seq == 3
    });
    assert_eq!(worker.handle.snapshot().tasks[0].seq, 3);
    worker.stop_and_join();
    server.join().unwrap();
}

#[test]
fn a_newer_task_list_does_not_hide_an_acknowledged_capture_while_detail_lags() {
    let dir = TempDir::new();
    let server = Mock::start(|request| {
        if request.method == "GET" {
            return ok(listed());
        }
        ok(accepted(2, M1))
    });
    let worker =
        Worker::start_for_mode(server.client(&dir.0), MEMBER, false, true, Arc::new(|| {}))
            .unwrap();
    worker.handle.barrier();
    {
        let mut state = worker.handle.shared.state.lock().unwrap();
        state.selection = Some(TS.into());
        state.tasks.insert(
            TS.into(),
            serde_json::from_value(task(TS, "running", 3)).unwrap(),
        );
    }
    worker
        .handle
        .submit_prepared(
            visual(SubmitDestination::Primary, "capture"),
            Arc::default(),
        )
        .unwrap()
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    let snapshot = worker.handle.snapshot();
    worker.stop_and_join();
    assert_eq!(snapshot.visual_writes, 1);
    let detail = snapshot.detail.unwrap().unwrap();
    assert_eq!(detail.messages[0].ts, M1);
    assert_eq!(detail.task.status, Status::Running);
    assert!(detail.task.seq < snapshot.tasks[0].seq);
    assert_eq!(snapshot.tasks[0].seq, 3);
}

#[test]
fn typed_reply_then_cancelled_then_prepared_share_one_fifo() {
    let dir = TempDir::new();
    let (begun, first_post) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let server = Mock::start(move |request| {
        if request.method == "GET" {
            return ok(listed());
        }
        if request.path.ends_with("/messages") {
            begun.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
            return ok(accepted(1, M1));
        }
        ok(accepted(2, M2))
    });
    let worker =
        Worker::start_for_mode(server.client(&dir.0), MEMBER, false, true, Arc::new(|| {}))
            .unwrap();
    let first = worker.handle.reply(TS.into(), "typed".into()).unwrap();
    first_post.recv_timeout(Duration::from_secs(3)).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let cancelled = worker
        .handle
        .submit_prepared(
            visual(SubmitDestination::Primary, "cancel-me"),
            flag.clone(),
        )
        .unwrap();
    let last = worker
        .handle
        .submit_prepared(visual(SubmitDestination::Primary, "last"), Arc::default())
        .unwrap();
    flag.store(true, Ordering::Release);
    assert!(matches!(last.try_recv(), Err(mpsc::TryRecvError::Empty)));
    release.send(()).unwrap();
    assert_eq!(first.recv().unwrap().unwrap().seq, 1);
    assert_eq!(
        cancelled.recv().unwrap(),
        Err(Error::Auth(AuthError::Cancelled))
    );
    assert_eq!(last.recv().unwrap().unwrap().seq, 2);
    worker.stop_and_join();
    let posts: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.method == "POST")
        .collect();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].json()["text"], "typed");
    let (fields, files) = posts[1].multipart();
    assert_eq!(fields["idempotencyKey"], "last");
    assert_eq!(fields["origin"], "annotate");
    assert_eq!(posts[1].query["mode"], "tasks");
    assert_eq!(files.len(), 4);
    for (i, (name, mime, bytes)) in files.iter().enumerate() {
        assert_eq!(name, VISUAL_WEBP_NAMES[i]);
        assert_eq!(mime, "image/webp");
        assert_eq!(bytes, &[i as u8, 42]);
    }
}

#[test]
fn explicit_retry_keeps_files_and_key_and_never_creates_on_conflict() {
    let dir = TempDir::new();
    let mut statuses = [404, 409, 202].into_iter();
    let server = Mock::start(move |r| {
        if r.method == "GET" {
            return ok(listed());
        }
        (statuses.next().unwrap(), Vec::new(), accepted(3, M2))
    });
    let worker =
        Worker::start_for_mode(server.client(&dir.0), MEMBER, false, true, Arc::new(|| {}))
            .unwrap();
    for expected in [Some(404), Some(409), None] {
        let sent = worker
            .handle
            .submit_prepared(
                visual(SubmitDestination::Explicit(TS.into()), "a_B-2"),
                Arc::default(),
            )
            .unwrap()
            .recv()
            .unwrap();
        assert_eq!(sent.err(), expected.map(Error::Rejected));
    }
    worker.stop_and_join();
    let posts: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.method == "POST")
        .collect();
    assert_eq!(posts.len(), 3);
    for request in &posts {
        assert_eq!(request.path, format!("/api/hex/tasks/{TS}/messages"));
        assert_eq!(request.query["mode"], "tasks");
        let (fields, files) = request.multipart();
        assert_eq!(files.len(), 4);
        assert!(!fields.contains_key("origin"));
        assert_eq!(fields["idempotencyKey"], "a_B-2");
        assert_eq!(request.body, posts[0].body);
    }
}

#[test]
fn keyed_create_and_reply_validate_before_http_and_reuse_json_keys() {
    let dir = TempDir::new();
    let server = Mock::start(|_| ok(accepted(2, M1)));
    let auth = server.client(&dir.0);
    let client = Client {
        auth: &auth,
        member: MEMBER,
        cancel: &AtomicBool::new(false),
        dispatch_cancel: None,
        tasks_mode: true,
    };
    for invalid in ["", "_foo", "-bar", "a.", "a\r\n", "é", &"a".repeat(129)] {
        assert_eq!(
            client
                .create_keyed(Origin::Annotate, "test", &[], invalid)
                .err(),
            Some(Error::Rejected(400))
        );
        assert_eq!(
            client.reply_keyed(TS, "test", &[], invalid).err(),
            Some(Error::Rejected(400))
        );
    }
    assert!(server.requests().is_empty());
    let key = "x".repeat(128);
    for _ in 0..2 {
        client
            .create_keyed(Origin::Annotate, "test", &[], &key)
            .unwrap();
        client.reply_keyed(TS, "again", &[], "2").unwrap();
    }
    let posts = server.requests();
    assert_eq!(posts.len(), 4);
    assert_eq!(posts[0].json()["idempotencyKey"], key);
    assert_eq!(posts[1].json()["idempotencyKey"], "2");
    assert_eq!(posts[0].body, posts[2].body);
    assert_eq!(posts[1].body, posts[3].body);
}

#[test]
fn cancelled_submission_sends_no_request_or_followup_poll() {
    let dir = TempDir::new();
    let server = Mock::start(|_| ok(listed()));
    let worker = Worker::start(server.client(&dir.0), MEMBER, false, Arc::new(|| {})).unwrap();
    worker.handle.barrier();
    let before = server.requests().len();
    let result = worker
        .handle
        .submit_prepared(
            visual(SubmitDestination::Primary, "cancelled"),
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap()
        .recv()
        .unwrap();
    assert_eq!(result, Err(Error::Auth(AuthError::Cancelled)));
    worker.handle.barrier();
    worker.stop_and_join();
    assert_eq!(server.requests().len(), before);
}

#[test]
fn reply_previews_claim_their_own_files_on_a_shared_task() {
    let dir = TempDir::new();
    let mut messages = [TS, M1, M2].into_iter().enumerate();
    let server = Mock::start(move |r| {
        if r.method == "GET" {
            return ok(listed());
        }
        let (index, ts) = messages.next().unwrap();
        ok(accepted(index as u64 + 1, ts))
    });
    let worker =
        Worker::start_for_mode(server.client(&dir.0), MEMBER, false, true, Arc::new(|| {}))
            .unwrap();
    for index in 0..3 {
        let dest = if index == 0 {
            SubmitDestination::Primary
        } else {
            SubmitDestination::Explicit(TS.into())
        };
        let mut payload = visual(dest, &format!("upload-{index}"));
        payload.files = vec![Attachment {
            name: VISUAL_PNG_NAMES[0],
            mime_type: "image/png",
            raw: vec![index; 10],
        }];
        worker
            .handle
            .submit_prepared(payload, Arc::default())
            .unwrap()
            .recv()
            .unwrap()
            .unwrap();
    }
    let detail: crate::slippy::Detail = serde_json::from_value(json!({
        "task": task(TS, "queued", 3),
        "messages": ([TS, M1, M2].iter().enumerate().map(|(i, ts)| json!({
            "ts": ts, "role": "user", "text": "Use these views",
            "files": [{"id": format!("f{i}"), "name":"01.png", "mimeType":"image/png"}]
        })).collect::<Vec<_>>())
    }))
    .unwrap();
    let cache = &worker.handle.shared.cache;
    cache.claim_uploads(&detail);
    for i in 0..3 {
        assert_eq!(&*cache.full(TS, &format!("f{i}")).unwrap(), &[i; 10]);
    }
    worker.stop_and_join();
}

#[test]
fn visual_upload_and_subsequent_refresh_never_populate_the_disk_cache() {
    let dir = TempDir::new();
    let path = dir.0.join("cache");
    let cache = DiskCache::new(path.clone());
    let detail: crate::slippy::Detail = serde_json::from_value(json!({
        "task":task(TS,"queued",1),
        "messages":[{"ts":M1,"role":"user","text":"[Hex · Hold 1.0s · ctx 1]\nprivate",
        "files":[{"id":"f0","name":"01.webp","mimeType":"image/webp"}]}]
    }))
    .unwrap();
    cache.stage_visual(TS, M1, 0, &[1, 2, 3]);
    cache.store_detail(&detail);
    cache.claim_uploads(&detail);
    assert_eq!(&*cache.full(TS, "f0").unwrap(), &[1, 2, 3]);
    assert!(cache.thumb(TS, "f0").is_some());
    assert!(!path.exists());
    let refreshed = DiskCache::new(path.clone());
    refreshed.store_detail(&detail);
    refreshed.store(TS, "f0", &[4, 5, 6]);
    assert!(!path.exists());
}
