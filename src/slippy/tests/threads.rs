use super::*;
use crate::slippy::{DEFAULT_TS, Patch, Target};

const SECOND: &str = "9900000000.000002";

fn summary(ts: &str, seq: u64) -> Value {
    let mut row = task(ts, "done", seq);
    row["changeSeq"] = json!(seq);
    row["metaVersion"] = json!(1);
    row["attentionSeq"] = json!(seq);
    row
}

#[test]
fn paged_directory_selection_read_progress_and_revision_checked_patch() {
    let dir = TempDir::new();
    let server = Mock::start(|r| {
        assert_eq!(r.query["mode"], "tasks");
        if r.method == "PATCH" {
            assert_eq!(r.path, format!("/api/hex/tasks/{SECOND}"));
            assert_eq!(r.json(), json!({"ifMetaVersion":1,"title":"Brief"}));
            let mut task = summary(SECOND, 4);
            task["title"] = json!("Brief");
            return ok(json!({"task":task}));
        }
        if r.path.ends_with("/threads") {
            assert_eq!(r.query["limit"], "100");
            let (cursor, through, tasks) = match r.query["since"].as_str() {
                "0" => (1, 2, vec![summary(DEFAULT_TS, 1)]),
                "1" => {
                    assert_eq!(r.query["through"], "2");
                    (2, 2, vec![summary(SECOND, 2)])
                }
                "2" => (3, 3, vec![summary(SECOND, 3)]),
                _ => (3, 3, vec![]),
            };
            return ok(
                json!({"threadsVersion":1,"cursor":cursor,"through":through,"hasMore":cursor<through,"tasks":tasks}),
            );
        }
        ok(json!({"task":summary(SECOND,3),"messages":[]}))
    });
    let auth = server.client(&dir.0);
    let path = auth.cursor_path(MEMBER);
    let worker = Worker::start_for_mode(auth, MEMBER, false, true, Arc::new(|| {})).unwrap();
    let h = &worker.handle;
    h.barrier();
    assert!(h.snapshot().threads_capable);
    assert_eq!(h.snapshot().tasks.len(), 2);
    h.poll_now();
    h.barrier();
    h.select(SECOND.into());
    h.barrier();
    let s = h.snapshot();
    assert!(s.unread.contains(SECOND));
    h.select(DEFAULT_TS.into());
    h.select(SECOND.into());
    h.mark_read(SECOND, s.selection_generation, 3);
    assert!(h.snapshot().unread.contains(SECOND));
    h.mark_read(SECOND, h.snapshot().selection_generation, 2);
    assert!(h.snapshot().unread.contains(SECOND));
    h.mark_read(SECOND, h.snapshot().selection_generation, 3);
    assert!(!h.snapshot().unread.contains(SECOND));
    h.patch_thread(&s.tasks[0], Patch::Title("Brief".into()));
    h.barrier();
    assert_eq!(h.snapshot().tasks[0].title, "Brief");
    assert!(!path.exists());
    let bytes = std::fs::read(path.with_extension("threads-v2.json")).unwrap();
    let progress: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(progress["selected"], SECOND);
    assert_eq!(progress["change_seq"], 3);
    assert_eq!(progress["read_through"][SECOND], 3);
    assert!(!String::from_utf8(bytes).unwrap().contains("Brief"));
    worker.stop_and_join();
}

#[test]
fn draft_ack_promotes_only_its_own_selection_and_never_falls_back() {
    let dir = TempDir::new();
    let server = Mock::start(|r| {
        assert_eq!(r.path, "/api/hex/tasks/threads");
        if r.method == "POST" {
            if r.json()["text"] == "fail" {
                return (404, vec![], json!({}));
            }
            return ok(
                json!({"task":summary(SECOND,2),"messageTs":"1700000000.000001","messageSeq":1,"deduplicated":false}),
            );
        }
        ok(
            json!({"threadsVersion":1,"cursor":1,"through":1,"hasMore":false,"tasks":[summary(DEFAULT_TS,1)]}),
        )
    });
    let worker =
        Worker::start_for_mode(server.client(&dir.0), MEMBER, false, true, Arc::new(|| {}))
            .unwrap();
    let h = &worker.handle;
    h.barrier();
    h.new_draft("other".into());
    let send = |id: &str, text: &str| {
        h.send_to(Target::Local(id.into()), text.into(), None)
            .unwrap()
            .recv()
            .unwrap()
    };
    send("draft", "first").unwrap();
    assert_eq!(h.snapshot().target, Target::Local("other".into()));
    assert_eq!(send("other", "fail"), Err(Error::Rejected(404)));
    h.new_draft("draft".into());
    send("draft", "first").unwrap();
    assert_eq!(h.snapshot().target, Target::Existing(SECOND.into()));
    worker.stop_and_join();
}

#[test]
fn absent_capability_only_allows_default_creation() {
    let dir = TempDir::new();
    let server = Mock::start(|r| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/api/hex/tasks/threads") => (404, vec![], json!({})),
        ("GET", "/api/hex/tasks") => ok(json!({"cursor":0,"tasks":[]})),
        ("POST", "/api/hex/tasks") => {
            ok(json!({"task":task(DEFAULT_TS,"queued",1),"deduplicated":false}))
        }
        _ => (404, vec![], json!({})),
    });
    let worker =
        Worker::start_for_mode(server.client(&dir.0), MEMBER, false, true, Arc::new(|| {}))
            .unwrap();
    let h = &worker.handle;
    h.barrier();
    assert!(!h.snapshot().threads_capable);
    assert_eq!(
        h.send_to(Target::Local("local".into()), "new".into(), None)
            .unwrap()
            .recv()
            .unwrap(),
        Err(Error::Unavailable)
    );
    assert_eq!(
        h.reply(SECOND.into(), "explicit".into())
            .unwrap()
            .recv()
            .unwrap(),
        Err(Error::Rejected(404))
    );
    assert_eq!(
        h.dictation("default".into())
            .unwrap()
            .recv()
            .unwrap()
            .unwrap()
            .ts,
        DEFAULT_TS
    );
    worker.stop_and_join();
    let writes: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.method == "POST" && r.path == "/api/hex/tasks")
        .collect();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].json()["text"], "default");
}

#[test]
fn restart_reloads_sticky_selection_without_reusing_a_v1_cursor() {
    let dir = TempDir::new();
    let server = Mock::start(|r| {
        assert_eq!(r.query["since"], "0");
        ok(
            json!({"threadsVersion":1,"cursor":3,"through":3,"hasMore":false,"tasks":[summary(DEFAULT_TS,3),summary(SECOND,2)]}),
        )
    });
    let auth = server.client(&dir.0);
    let v1 = auth.cursor_path(MEMBER);
    std::fs::write(&v1, "900").unwrap();
    let v2 = v1.with_extension("threads-v2.json");
    std::fs::write(&v2,json!({"selected":SECOND,"change_seq":3,"read_through":{(SECOND):1,(DEFAULT_TS):3},"last_notified":{(SECOND):2,(DEFAULT_TS):3}}).to_string()).unwrap();
    let worker = Worker::start_for_mode(auth, MEMBER, false, true, Arc::new(|| {})).unwrap();
    worker.handle.barrier();
    let snapshot = worker.handle.snapshot();
    assert_eq!(snapshot.target, Target::server(SECOND));
    assert!(snapshot.unread.contains(SECOND));
    assert_eq!(std::fs::read_to_string(&v1).unwrap(), "900");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&v2).unwrap().permissions().mode() & 0o077,
        0
    );
    worker.stop_and_join();
}

#[test]
fn discarding_empty_local_draft_restores_previous_server_selection() {
    let dir = TempDir::new();
    let server = Mock::start(|_| {
        ok(
            json!({"threadsVersion":1,"cursor":2,"through":2,"hasMore":false,"tasks":[summary(DEFAULT_TS,1),summary(SECOND,2)]}),
        )
    });
    let worker =
        Worker::start_for_mode(server.client(&dir.0), MEMBER, false, true, Arc::new(|| {}))
            .unwrap();
    let h = &worker.handle;
    h.barrier();
    h.select(SECOND.into());
    assert_eq!(h.snapshot().target, Target::Existing(SECOND.into()));

    h.new_draft("unused".into());
    assert_eq!(h.snapshot().target, Target::Local("unused".into()));

    // Mismatched draft id is ignored; matching draft restores the prior server selection.
    h.discard_draft("other");
    assert_eq!(h.snapshot().target, Target::Local("unused".into()));
    h.discard_draft("unused");
    assert_eq!(h.snapshot().target, Target::Existing(SECOND.into()));
    assert_eq!(h.snapshot().selection.as_deref(), Some(SECOND));
    worker.stop_and_join();
}
