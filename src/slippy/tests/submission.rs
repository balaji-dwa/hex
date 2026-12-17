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
        let (mut probe, _) = listener.accept().unwrap();
        assert_eq!(read(&mut probe).unwrap().path, "/api/hex/tasks/threads");
        respond(&mut probe, 404, &[], &json!({}));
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
            client.reply_keyed(TS, "test", &[], invalid, None).err(),
            Some(Error::Rejected(400))
        );
    }
    assert!(server.requests().is_empty());
    let key = "x".repeat(128);
    for _ in 0..2 {
        client
            .create_keyed(Origin::Annotate, "test", &[], &key)
            .unwrap();
        client.reply_keyed(TS, "again", &[], "2", None).unwrap();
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
    cache.stage_visual(
        &detail.task,
        Some(M1),
        &detail.messages[0].text,
        &[Attachment {
            name: VISUAL_WEBP_NAMES[0],
            mime_type: "image/webp",
            raw: vec![1, 2, 3],
        }],
    );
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

#[test]
fn tasks_write_without_message_id_loads_ram_preview_before_poll_and_streams_without_refetch() {
    let dir = TempDir::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let auth = test_client(
        dir.0.join("session.json"),
        &format!("http://{addr}"),
        MEMBER,
        "access",
    );
    let cache = auth.cache_dir(MEMBER);
    let log = Arc::new(Mutex::new(Vec::new()));
    let requests = log.clone();
    let finished = Arc::new(AtomicBool::new(false));
    let done = finished.clone();
    let server = thread::spawn(move || {
        let mut live = None;
        let mut posted = false;
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let Some(r) = read(&mut socket) else { break };
            assert_eq!(r.query["mode"], "tasks");
            if r.path.ends_with("/threads") {
                respond(&mut socket, 404, &[], &json!({}));
                continue;
            }
            let terminal = done.load(Ordering::Acquire);
            let mut task = if terminal {
                task(TS, "done", 2)
            } else {
                task(TS, "running", 1)
            };
            task["activeTasks"] =
                json!([{"taskId":"1","label":"test","status":"running","updatedAt":1}]);
            let body = if r.method == "POST" {
                posted = true;
                json!({"task": task, "deduplicated":false})
            } else if r.path.ends_with("/stream") {
                // Leave the event stream open while the ordinary polls run.
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: snapshot\ndata: {{\"status\":\"running\",\"text\":\"\",\"activeTasks\":{}}}\n\n", task["activeTasks"]).unwrap();
                live = Some(socket);
                continue;
            } else if r.path == "/api/hex/tasks" {
                if !posted {
                    listed()
                } else {
                    requests.lock().unwrap().push("poll");
                    json!({"cursor":task["seq"], "tasks":[task]})
                }
            } else if r.path.ends_with(TS) {
                requests.lock().unwrap().push("detail");
                json!({"task":task, "messages":[{"ts":M1,"role":"user","text":"Use these views",
                       "files":[{"id":"F1","name":"01.png","mimeType":"image/png"}]}]})
            } else {
                requests.lock().unwrap().push("download");
                respond(&mut socket, 404, &[], &json!({}));
                continue;
            };
            respond(&mut socket, 200, &[], &body);
        }
        drop(live);
    });

    let worker = Worker::start_for_mode(auth, MEMBER, true, true, Arc::new(|| {})).unwrap();
    worker.handle.barrier();
    worker.handle.shared.state.lock().unwrap().selection = Some(TS.into());
    let mut payload = visual(SubmitDestination::Primary, "visual-1");
    let raw = png(32, 20, |_, _| [5, 7, 9]);
    payload.files = vec![Attachment {
        name: VISUAL_PNG_NAMES[0],
        mime_type: "image/png",
        raw: raw.clone(),
    }];
    worker
        .handle
        .submit_prepared(payload, Arc::default())
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    worker.handle.barrier();
    assert_eq!(&log.lock().unwrap()[..2], &["detail", "poll"]);
    let key = (TS.to_owned(), "F1".to_owned());
    let thumb = worker.handle.snapshot().thumbs[&key].clone().unwrap();
    assert_eq!(&thumb[..2], &[0xff, 0xd8]);
    assert!(Arc::ptr_eq(
        &thumb,
        &worker.handle.shared.cache.thumb(TS, "F1").unwrap()
    ));
    assert_eq!(&*worker.handle.shared.cache.full(TS, "F1").unwrap(), raw);
    wait_until("live SSE snapshot", || {
        worker.handle.snapshot().live_stream.is_some()
    });
    let details = || {
        log.lock()
            .unwrap()
            .iter()
            .filter(|&&r| r == "detail")
            .count()
    };
    worker.handle.poll_now();
    worker.handle.barrier();
    assert_eq!(details(), 1);
    finished.store(true, Ordering::Release);
    worker.handle.poll_now();
    worker.handle.barrier();
    assert_eq!(details(), 2, "settle already loaded the final detail");
    worker.handle.poll_now();
    worker.handle.barrier();
    assert_eq!(details(), 3, "background activity outlived the turn");
    assert!(!log.lock().unwrap().contains(&"download"));
    assert!(!cache.exists());
    worker.stop_and_join();
    drop(TcpStream::connect(addr).unwrap());
    server.join().unwrap();
}

#[test]
fn exact_visual_ids_take_priority_and_unidentified_uploads_claim_newest_first() {
    let dir = TempDir::new();
    let cache = DiskCache::new(dir.0.join("cache"));
    let detail: crate::slippy::Detail = serde_json::from_value(json!({
        "task":task(TS,"queued",3),
        "messages":([TS,M1,M2].iter().enumerate().map(|(i,ts)| json!({
            "ts":ts, "role":"user", "text":"server-formatted text",
            "files":[{"id":format!("F{i}"), "name":"01.webp", "mimeType":"image/webp"}]
        })).collect::<Vec<_>>())
    }))
    .unwrap();
    for (i, message) in [None, Some(M1), None].into_iter().enumerate() {
        cache.stage_visual(
            &detail.task,
            message,
            "client text",
            &[Attachment {
                name: VISUAL_WEBP_NAMES[0],
                mime_type: "image/webp",
                raw: vec![i as u8],
            }],
        );
    }
    let mut stale = detail.clone();
    stale.task.seq -= 1;
    cache.claim_uploads(&stale);
    assert!(cache.full(TS, "F0").is_none());
    cache.claim_uploads(&detail);
    cache.claim_uploads(&detail);
    for i in 0..3 {
        assert_eq!(&*cache.full(TS, &format!("F{i}")).unwrap(), &[i]);
    }
}

#[test]
fn thumbnail_workers_prioritize_recent_images_and_leave_the_reader_free() {
    let dir = TempDir::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let auth = test_client(
        dir.0.join("session.json"),
        &format!("http://{addr}"),
        MEMBER,
        "access",
    );
    let (events, rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut blocked = Vec::new();
        let mut reads = 0;
        let mut files = vec![];
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let Some(r) = read(&mut socket) else { break };
            if r.path.contains("/files/") {
                let file = r.path.rsplit('/').next().unwrap().to_owned();
                files.push(file.clone());
                events.send(file).unwrap();
                if reads == 1 {
                    blocked.push(socket);
                } else {
                    respond(&mut socket, 404, &[], &json!({}));
                }
            } else if r.path.ends_with(TS) {
                reads += 1;
                let messages: Vec<_> = (0..6).map(|i| json!({
                    "ts":format!("991795815721.{i:06}"), "role":"assistant", "text":"",
                    "files":[{"id":format!("F{i}"), "name":"image.png", "mimeType":"image/png"}]
                })).collect();
                respond(
                    &mut socket,
                    200,
                    &[],
                    &json!({"task":task(TS,"done",1),"messages":messages}),
                );
                if reads == 2 {
                    events.send("refresh".into()).unwrap();
                    for mut held in blocked.drain(..) {
                        respond(&mut held, 404, &[], &json!({}));
                    }
                }
            } else {
                respond(&mut socket, 200, &[], &listed());
            }
        }
        files.sort();
        files
    });
    let worker = Worker::start(auth, MEMBER, true, Arc::new(|| {})).unwrap();
    worker.handle.barrier();
    worker.handle.select(TS.into());
    let next = || rx.recv_timeout(Duration::from_secs(4)).unwrap();
    let mut newest = (0..4).map(|_| next()).collect::<Vec<_>>();
    newest.sort();
    assert_eq!(newest, ["F2", "F3", "F4", "F5"]);
    worker.handle.refresh();
    assert_eq!(next(), "refresh");
    worker.handle.barrier();
    worker.stop_and_join();
    drop(TcpStream::connect(addr).unwrap());
    assert_eq!(server.join().unwrap(), ["F0", "F1", "F2", "F3", "F4", "F5"]);
}
