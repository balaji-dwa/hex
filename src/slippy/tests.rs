//! The Slippy client against a loopback `HEX_TEAM_AUTH_ORIGIN`: the four
//! `/api/hex/tasks*` endpoints as the wire contract names them, the
//! notification cursor, sign-out, and the attachments it prepares.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::cache::DiskCache;
use super::client::{Attachment, Client, Error, Origin, Status, valid_ts};
use super::image::Kind;
use super::sync::{self, Worker};
use crate::team_auth::{AuthError, Client as AuthClient, test_client};

const TS: &str = "991795815721.000001";
pub(super) const MEMBER: &str = "member-sub";

type MultipartFile = (String, String, Vec<u8>);

#[derive(Clone, Debug)]
pub(super) struct Request {
    pub(super) method: String,
    pub(super) path: String,
    query: HashMap<String, String>,
    pub(super) headers: HashMap<String, String>,
    pub(super) body: Vec<u8>,
}

impl Request {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn is_multipart(&self) -> bool {
        self.headers
            .get("content-type")
            .is_some_and(|ct| ct.starts_with("multipart/form-data; boundary="))
    }

    /// Parses a `multipart/form-data` body into `(fields, files)` where each
    /// file entry is `(filename, content_type, raw_bytes)`.
    fn multipart(&self) -> (HashMap<String, String>, Vec<MultipartFile>) {
        let ct = &self.headers["content-type"];
        let boundary = ct
            .strip_prefix("multipart/form-data; boundary=")
            .expect("expected multipart boundary");
        let delim = format!("--{boundary}").into_bytes();
        let mut fields = HashMap::new();
        let mut files = Vec::new();
        let mut pos = 0;
        while let Some(idx) = find_bytes(&self.body[pos..], &delim) {
            let start = pos + idx + delim.len();
            if self.body[start..].starts_with(b"--") {
                break;
            }
            let part_start = start + 2; // skip \r\n
            let next = find_bytes(&self.body[part_start..], &delim).expect("closing boundary");
            let part = &self.body[part_start..part_start + next - 2]; // strip trailing \r\n
            let hdr_end = find_bytes(part, b"\r\n\r\n").expect("part header separator");
            let hdr = std::str::from_utf8(&part[..hdr_end]).unwrap();
            let payload = &part[hdr_end + 4..];
            let mut name = None;
            let mut filename = None;
            let mut mime = None;
            for line in hdr.split("\r\n") {
                if let Some(rest) = line.strip_prefix("Content-Disposition:") {
                    for seg in rest.split(';') {
                        let seg = seg.trim();
                        if let Some(v) = seg.strip_prefix("name=\"") {
                            name = v.strip_suffix('"').map(str::to_owned);
                        } else if let Some(v) = seg.strip_prefix("filename=\"") {
                            filename = v.strip_suffix('"').map(str::to_owned);
                        }
                    }
                } else if let Some(rest) = line.strip_prefix("Content-Type:") {
                    mime = Some(rest.trim().to_owned());
                }
            }
            let field_name = name.expect("multipart name");
            if let Some(fname) = filename {
                files.push((fname, mime.unwrap_or_default(), payload.to_vec()));
            } else {
                fields.insert(field_name, String::from_utf8(payload.to_vec()).unwrap());
            }
            pos = part_start + next;
        }
        (fields, files)
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

type Reply = (u16, Vec<(&'static str, String)>, Value);
type Handler = Box<dyn FnMut(&Request) -> Reply + Send>;

/// A one-connection-at-a-time HTTP server that records every request.
pub(super) struct Mock {
    origin: String,
    requests: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Mock {
    pub(super) fn start(handler: impl FnMut(&Request) -> Reply + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (server_requests, server_stop) = (requests.clone(), stop.clone());
        let mut handler: Handler = Box::new(handler);
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if server_stop.load(Ordering::Acquire) {
                    break;
                }
                let mut stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let Some(request) = read(&mut stream) else {
                    continue;
                };
                server_requests.lock().unwrap().push(request.clone());
                let (status, headers, body) = handler(&request);
                respond(&mut stream, status, &headers, &body);
            }
        });
        Self {
            origin,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    pub(super) fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    pub(super) fn client(&self, dir: &Path) -> AuthClient {
        test_client(dir.join("session.json"), &self.origin, MEMBER, "access-0")
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.origin.trim_start_matches("http://"));
        let result = self.thread.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn read(stream: &mut TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(&mut *stream);
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut parts = line.split_ascii_whitespace();
    let method = parts.next()?.to_owned();
    let url = url::Url::parse(&format!("http://mock{}", parts.next()?)).ok()?;
    let mut headers = HashMap::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 || line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':')?;
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let size = headers
        .get("content-length")
        .map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; size];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path: url.path().to_owned(),
        query: url.query_pairs().into_owned().collect(),
        headers,
        body,
    })
}

/// Writes `body` as JSON, or, under a `Content-Type` header, an array of
/// byte values as those raw bytes.
fn respond(stream: &mut TcpStream, status: u16, headers: &[(&str, String)], body: &Value) {
    let raw = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"));
    let (content_type, data) = match (raw, body) {
        (Some((_, kind)), Value::Array(bytes)) => (
            kind.as_str(),
            bytes
                .iter()
                .map(|byte| byte.as_u64().unwrap() as u8)
                .collect(),
        ),
        _ => ("application/json", body.to_string().into_bytes()),
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} Mock\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: private, no-store\r\n",
        data.len()
    );
    for (name, value) in headers {
        if !name.eq_ignore_ascii_case("content-type") {
            let _ = write!(stream, "{name}: {value}\r\n");
        }
    }
    let _ = write!(stream, "\r\n");
    let _ = stream.write_all(&data);
}

fn raw(content_type: &str, bytes: &[u8]) -> Reply {
    (
        200,
        vec![("Content-Type", content_type.into())],
        Value::Array(bytes.iter().map(|byte| json!(byte)).collect()),
    )
}

fn task(ts: &str, status: &str, seq: u64) -> Value {
    json!({
        "ts": ts,
        "origin": "dictation",
        "title": "Draft the renewal email",
        "status": status,
        "seq": seq,
        "createdAt": 1_700_000_000_000_u64,
        "updatedAt": 1_700_000_000_000_u64 + seq,
    })
}

fn ok(body: Value) -> Reply {
    (200, Vec::new(), body)
}

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new() -> Self {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).unwrap();
        let name: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = std::env::temp_dir().join(format!("hex-slippy-{name}"));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn keys(value: &Value) -> Vec<&str> {
    let mut keys: Vec<_> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

fn idempotency_key_is_valid(key: &str) -> bool {
    let bytes = key.as_bytes();
    (1..=128).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[test]
fn the_four_endpoints_match_the_wire_contract() {
    let dir = TempDir::new();
    let server = Mock::start(
        |request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/api/hex/tasks") => (
                202,
                Vec::new(),
                json!({"task": task(TS, "queued", 1), "deduplicated": false}),
            ),
            ("GET", "/api/hex/tasks") => ok(json!({"cursor": 3, "tasks": [task(TS, "done", 3)]})),
            ("GET", path) if path == format!("/api/hex/tasks/{TS}") => ok(json!({
                "task": task(TS, "waiting", 2),
                "messages": [
                    {"ts": TS, "role": "user", "text": "Draft it", "files": [{"id": "f1", "name": "screenshot.png", "mimeType": "image/png"}]},
                    {"ts": "991795815721.000002", "role": "assistant", "text": "Here is a draft.", "files": []},
                ],
            })),
            ("POST", path) if path == format!("/api/hex/tasks/{TS}/messages") => (
                202,
                Vec::new(),
                json!({"task": task(TS, "running", 4), "messageTs": "991795815721.000003", "deduplicated": false}),
            ),
            _ => (404, Vec::new(), json!({"error": "Not found"})),
        },
    );
    let auth = server.client(&dir.0);
    let cancel = AtomicBool::new(false);
    let client = Client {
        dispatch_cancel: None,
        auth: &auth,
        member: MEMBER,
        cancel: &cancel,
        tasks_mode: false,
    };
    let files = [Attachment {
        name: "screenshot.png",
        mime_type: "image/png",
        raw: b"png".to_vec(),
    }];

    let created = client
        .create(Origin::Screenshot, "  Look at this  ", &files)
        .unwrap();
    assert_eq!(created.task.ts, TS);
    assert_eq!(created.task.status, Status::Queued);
    assert!(!created.deduplicated);
    let listed = client.list(0, 50).unwrap();
    assert_eq!(listed.cursor, 3);
    assert_eq!(listed.tasks[0].status, Status::Done);
    let detail = client.detail(TS).unwrap();
    assert_eq!(detail.task.status, Status::Waiting);
    assert_eq!(detail.messages[0].files[0].mime_type, "image/png");
    assert_eq!(detail.messages[1].text, "Here is a draft.");
    let replied = client.reply(TS, "Send it", &[]).unwrap();
    assert_eq!(replied.task.status, Status::Running);
    assert_eq!(replied.message_ts, "991795815721.000003");
    assert!(!replied.deduplicated);

    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    for request in &requests {
        assert_eq!(request.headers["authorization"], "Bearer access-0");
        assert!(!request.headers.contains_key("cf-access-jwt-assertion"));
    }
    assert!(requests[0].is_multipart());
    let (create_fields, create_files) = requests[0].multipart();
    assert_eq!(create_fields["origin"], "screenshot");
    assert_eq!(create_fields["text"], "Look at this");
    let create_key = &create_fields["idempotencyKey"];
    assert!(idempotency_key_is_valid(create_key));
    assert_eq!(create_files.len(), 1);
    assert_eq!(create_files[0].0, "screenshot.png");
    assert_eq!(create_files[0].1, "image/png");
    assert_eq!(create_files[0].2, b"png");
    assert_eq!(requests[1].path, "/api/hex/tasks");
    assert_eq!(requests[1].query["since"], "0");
    assert_eq!(requests[1].query["limit"], "50");
    assert_eq!(requests[2].path, format!("/api/hex/tasks/{TS}"));
    assert_eq!(requests[3].headers["content-type"], "application/json");
    let reply = requests[3].json();
    assert_eq!(keys(&reply), ["idempotencyKey", "text"]);
    assert_eq!(reply["text"], "Send it");
    assert_ne!(reply["idempotencyKey"], create_key.as_str());
}

#[test]
fn tasks_mode_appends_mode_query_param_to_every_slippy_request() {
    let dir = TempDir::new();
    let server = Mock::start(
        |request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/api/hex/tasks") => (
                202,
                Vec::new(),
                json!({"task": task(TS, "queued", 1), "deduplicated": false}),
            ),
            ("GET", "/api/hex/tasks") => ok(json!({"cursor": 1, "tasks": [task(TS, "done", 1)]})),
            ("GET", path) if path == format!("/api/hex/tasks/{TS}") => {
                ok(json!({"task": task(TS, "done", 1), "messages": []}))
            }
            ("POST", path) if path == format!("/api/hex/tasks/{TS}/messages") => (
                202,
                Vec::new(),
                json!({"task": task(TS, "running", 2), "messageTs": "991795815721.000003", "deduplicated": false}),
            ),
            _ => (404, Vec::new(), json!({"error": "Not found"})),
        },
    );
    let auth = server.client(&dir.0);
    let cancel = AtomicBool::new(false);
    let client = Client {
        dispatch_cancel: None,
        auth: &auth,
        member: MEMBER,
        cancel: &cancel,
        tasks_mode: true,
    };
    client.create(Origin::Dictation, "hello", &[]).unwrap();
    client.list(0, 50).unwrap();
    client.detail(TS).unwrap();
    client.reply(TS, "follow up", &[]).unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    for request in &requests {
        assert_eq!(
            request.query.get("mode").map(String::as_str),
            Some("tasks"),
            "missing mode=tasks on {} {}",
            request.method,
            request.path
        );
    }
}

#[test]
fn a_rejected_bearer_refreshes_once_and_resends_the_same_idempotency_key() {
    let dir = TempDir::new();
    let server = Mock::start(
        |request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/cdn-cgi/access/oauth/token") => ok(json!({
                "access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 3600,
            })),
            ("POST", "/api/hex/tasks") if request.headers["authorization"] == "Bearer access-0" => {
                (
                    302,
                    vec![(
                        "Location",
                        "https://team.cloudflareaccess.com/cdn-cgi/access/login/hex.example".into(),
                    )],
                    json!({}),
                )
            }
            ("POST", "/api/hex/tasks") => (
                200,
                Vec::new(),
                json!({"task": task(TS, "queued", 1), "deduplicated": true}),
            ),
            _ => (404, Vec::new(), json!({"error": "Not found"})),
        },
    );
    let auth = server.client(&dir.0);
    let cancel = AtomicBool::new(false);
    let client = Client {
        dispatch_cancel: None,
        auth: &auth,
        member: MEMBER,
        cancel: &cancel,
        tasks_mode: false,
    };
    assert!(
        client
            .create(Origin::Dictation, "hello", &[])
            .unwrap()
            .deduplicated
    );
    let posts: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|request| request.path == "/api/hex/tasks")
        .collect();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].body, posts[1].body);
    assert_eq!(posts[1].headers["authorization"], "Bearer access-1");
}

#[test]
fn rejected_requests_map_to_their_errors_without_bad_paths() {
    let dir = TempDir::new();
    let server = Mock::start(|request| match request.path.as_str() {
        "/api/hex/tasks" => (429, Vec::new(), json!({"error": "Too many open tasks"})),
        _ => (404, Vec::new(), json!({"error": "Not found"})),
    });
    let auth = server.client(&dir.0);
    let cancel = AtomicBool::new(false);
    let client = Client {
        dispatch_cancel: None,
        auth: &auth,
        member: MEMBER,
        cancel: &cancel,
        tasks_mode: false,
    };
    assert_eq!(
        client.create(Origin::Dictation, "hello", &[]).err(),
        Some(Error::Rejected(429))
    );
    assert_eq!(client.detail(TS).err(), Some(Error::Rejected(404)));
    // Never sent: the text is empty or too long, or the ts isn't one.
    assert_eq!(
        client.create(Origin::Dictation, "   ", &[]).err(),
        Some(Error::Text)
    );
    assert_eq!(
        client
            .create(Origin::Dictation, &"x".repeat(12_001), &[])
            .err(),
        Some(Error::Text)
    );
    assert_eq!(client.detail("../whoami").err(), Some(Error::Rejected(404)));
    assert_eq!(server.requests().len(), 2);
    assert!(valid_ts("1700000000.000001"));
    assert!(!valid_ts("170000000.000001"));
    assert!(!valid_ts("1700000000.00001"));
}

/// The initial window and ascending delta pages match listHexThreads.
#[derive(Default)]
struct History {
    tasks: Vec<Value>,
}

impl History {
    fn list(&self, request: &Request) -> Value {
        let since: u64 = request.query["since"].parse().unwrap();
        let limit: usize = request.query["limit"].parse().unwrap();
        let seq = |task: &Value| task["seq"].as_u64().unwrap();
        let mut tasks: Vec<_> = self.tasks.iter().filter(|task| seq(task) > since).collect();
        if since == 0 {
            let cursor = tasks.iter().map(|task| seq(task)).max().unwrap_or(0);
            tasks.sort_by(|left, right| {
                right["updatedAt"]
                    .as_u64()
                    .cmp(&left["updatedAt"].as_u64())
                    .then_with(|| right["ts"].as_str().cmp(&left["ts"].as_str()))
            });
            tasks.truncate(limit);
            json!({"cursor": cursor, "tasks": tasks})
        } else {
            tasks.sort_by_key(|task| seq(task));
            tasks.truncate(limit);
            let cursor = tasks.last().map_or(since, |task| seq(task));
            json!({"cursor": cursor, "tasks": tasks})
        }
    }
}

fn history_server(history: Arc<Mutex<History>>) -> Mock {
    Mock::start(move |request| {
        let history = history.lock().unwrap();
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/hex/tasks") => ok(history.list(request)),
            ("GET", path) => {
                let ts = path.trim_start_matches("/api/hex/tasks/");
                let task = history.tasks.iter().find(|task| task["ts"] == ts).unwrap();
                ok(json!({
                    "task": task,
                    "messages": [{"ts": ts, "role": "assistant", "text": "Drafted the reply.", "files": []}],
                }))
            }
            _ => (404, Vec::new(), json!({"error": "Not found"})),
        }
    })
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn posted(ts: &str) -> Vec<(String, String)> {
    super::notify::POSTED
        .lock()
        .unwrap()
        .iter()
        .filter(|(identifier, _)| identifier.contains(ts))
        .cloned()
        .collect()
}

#[test]
fn the_cursor_is_seeded_privately_and_each_completion_notifies_once() {
    let dir = TempDir::new();
    let (old, new) = ("991795815722.000001", "991795815722.000002");
    let history = Arc::new(Mutex::new(History {
        tasks: vec![task(old, "done", 5)],
    }));
    let server = history_server(history.clone());
    let auth = server.client(&dir.0);
    let cursor = auth.cursor_path(MEMBER);
    let worker = Worker::start(auth, MEMBER, false, Arc::new(|| {})).unwrap();
    wait_until("the first load", || {
        worker.handle.snapshot().tasks.len() == 1
    });
    // First sign-in: nothing finished before it notifies.
    assert_eq!(std::fs::read_to_string(&cursor).unwrap(), "5");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cursor).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(posted(old).is_empty());
    assert!(worker.handle.snapshot().unread.is_empty());

    history.lock().unwrap().tasks.push(task(new, "running", 6));
    worker.handle.refresh();
    wait_until("the running task", || {
        worker.handle.snapshot().tasks.len() == 2
    });
    assert!(posted(new).is_empty());
    history.lock().unwrap().tasks[1] = task(new, "done", 7);
    worker.handle.refresh();
    wait_until("the completion", || !posted(new).is_empty());
    worker.handle.refresh();
    worker.handle.refresh();
    wait_until("the cursor", || {
        std::fs::read_to_string(&cursor).is_ok_and(|seq| seq == "7")
    });
    let snapshot = worker.handle.snapshot();
    assert!(snapshot.unread.contains(new));
    assert_eq!(
        posted(new),
        [(format!("hex.slippy.{new}.7"), "Drafted the reply.".into())]
    );
    // The thread is still alive: another refresh is answered, not queued.
    let version = snapshot.version;
    worker.handle.refresh();
    wait_until("another poll", || {
        worker.handle.snapshot().version > version
    });
    worker.stop_and_join();
    // Stopping (sign-out) drops the cursor with the session.
    assert!(!cursor.exists());

    // A restart with a saved cursor reloads history without notifying again,
    // and notifies what finished while Hex was closed.
    let later = "991795815722.000003";
    std::fs::write(&cursor, "7").unwrap();
    history.lock().unwrap().tasks.push(task(later, "failed", 8));
    let auth = server.client(&dir.0);
    let worker = Worker::start(auth, MEMBER, false, Arc::new(|| {})).unwrap();
    wait_until("the reload", || worker.handle.snapshot().tasks.len() == 3);
    wait_until("the cursor", || {
        std::fs::read_to_string(&cursor).is_ok_and(|seq| seq == "8")
    });
    assert_eq!(
        posted(later),
        [(format!("hex.slippy.{later}.8"), "Drafted the reply.".into())]
    );
    assert_eq!(posted(new).len(), 1);
    assert!(posted(old).is_empty());
    worker.stop_and_join();
}

#[test]
fn restarting_from_saved_zero_notifies_the_completion_and_advances_the_cursor() {
    let dir = TempDir::new();
    let ts = "991795815790.000001";
    let history = Arc::new(Mutex::new(History::default()));
    let server = history_server(history.clone());
    let auth = server.client(&dir.0);
    let cursor = auth.cursor_path(MEMBER);
    let worker = Worker::start(auth, MEMBER, false, Arc::new(|| {})).unwrap();
    wait_until("initial empty history saves zero", || {
        std::fs::read_to_string(&cursor).is_ok_and(|seq| seq == "0")
    });
    // In a test, stopping the worker signs out. Restore the persisted cursor
    // to simulate quitting Hex and restarting it after a task has completed.
    let saved = std::fs::read_to_string(&cursor).unwrap();
    worker.stop_and_join();
    std::fs::write(&cursor, saved).unwrap();
    history.lock().unwrap().tasks.push(task(ts, "done", 2));

    let worker = Worker::start(server.client(&dir.0), MEMBER, false, Arc::new(|| {})).unwrap();
    wait_until("the cursor advances past zero", || {
        std::fs::read_to_string(&cursor).is_ok_and(|seq| seq == "2")
    });
    assert!(worker.handle.snapshot().unread.contains(ts));
    assert_eq!(
        posted(ts),
        [(format!("hex.slippy.{ts}.2"), "Drafted the reply.".into())]
    );
    worker.stop_and_join();
}

#[test]
fn restarting_from_zero_pages_past_the_recent_snapshot() {
    let dir = TempDir::new();
    let old = "991795815792.000002";
    let mut tasks = vec![
        task("991795815792.000001", "queued", 1),
        task(old, "done", 2),
    ];
    tasks.extend((3..=102).map(|seq| task(&format!("991795815792.{seq:06}"), "done", seq)));
    let history = Arc::new(Mutex::new(History { tasks }));
    let server = history_server(history);
    let auth = server.client(&dir.0);
    let cursor = auth.cursor_path(MEMBER);
    std::fs::write(&cursor, "0").unwrap();

    let worker = Worker::start(auth, MEMBER, false, Arc::new(|| {})).unwrap();
    wait_until("the cursor passes the initial limit", || {
        std::fs::read_to_string(&cursor).is_ok_and(|seq| seq == "102")
    });
    assert!(worker.handle.snapshot().unread.contains(old));
    assert_eq!(
        posted(old),
        [(format!("hex.slippy.{old}.2"), "Drafted the reply.".into())]
    );
    let requests = server.requests();
    let cursors = requests
        .iter()
        .filter_map(|request| request.query.get("since").map(String::as_str))
        .collect::<Vec<_>>();
    assert!(cursors.starts_with(&["0", "1", "101"]));
    worker.stop_and_join();
}

#[test]
fn a_connection_failure_keeps_the_workers_cursor_and_cache() {
    let dir = TempDir::new();
    let history = Arc::new(Mutex::new(History {
        tasks: vec![task("991795815793.000001", "done", 3)],
    }));
    let server = history_server(history);
    let auth = server.client(&dir.0);
    let cursor = auth.cursor_path(MEMBER);
    let cache = auth.cache_dir(MEMBER);
    let kept = cache.join("kept");
    std::fs::create_dir(&cache).unwrap();
    std::fs::write(&kept, "saved").unwrap();

    let worker = Worker::start(auth, MEMBER, false, Arc::new(|| {})).unwrap();
    wait_until("the worker loads history", || {
        worker.handle.snapshot().tasks.len() == 1
    });
    drop(server);
    worker.handle.refresh();
    wait_until("the network error", || {
        worker.handle.snapshot().error == Some(Error::Auth(AuthError::Service))
    });
    assert!(!worker.handle.snapshot().needs_reauth);
    assert_eq!(std::fs::read_to_string(&cursor).unwrap(), "3");
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "saved");
    worker.stop_and_join();
    assert!(!cursor.exists());
    assert!(!cache.exists());
}

#[test]
fn sign_out_stops_the_worker_and_clears_its_state() {
    let dir = TempDir::new();
    let ts = "991795815723.000001";
    let history = Arc::new(Mutex::new(History {
        tasks: vec![task(ts, "waiting", 1)],
    }));
    let server = history_server(history);
    let auth = server.client(&dir.0);
    let cursor = auth.cursor_path(MEMBER);
    let auth = Mutex::new(Some(auth));
    let take = || auth.lock().unwrap().take().ok_or(AuthError::Storage);
    assert!(!super::active());
    assert_eq!(super::handle().err(), Some(Error::Unavailable));
    sync::reconcile_with(Some(MEMBER), true, || {}, take);
    assert!(super::active());
    wait_until("the first load", || super::snapshot().tasks.len() == 1);
    assert!(cursor.exists());

    super::sign_out();
    assert!(!super::active());
    assert!(super::snapshot().tasks.is_empty());
    assert_eq!(super::handle().err(), Some(Error::Unavailable));
    sync::reconcile_with(None, false, || {}, || Err(AuthError::Storage));
    wait_until("the worker to stop", || !sync::stopping());
    assert!(!cursor.exists());
    // Signed out, nothing starts again.
    sync::reconcile_with(None, false, || {}, || panic!("signed out"));
    assert!(!super::active());
}

#[test]
fn a_worker_reauth_rejection_stops_offering_slippy_and_exits_promptly() {
    struct SignOutGuard;
    impl Drop for SignOutGuard {
        fn drop(&mut self) {
            super::sign_out();
            sync::reconcile_with(None, false, || {}, || Err(AuthError::Storage));
            wait_until("guard worker stop", || !sync::stopping());
        }
    }

    let _guard = SignOutGuard;
    let dir = TempDir::new();
    let ts = "991795815723.000009";
    let reject = Arc::new(AtomicBool::new(false));
    let server_reject = reject.clone();
    let server =
        Mock::start(
            move |request| match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/api/hex/tasks") if server_reject.load(Ordering::Acquire) => {
                    (401, Vec::new(), json!({}))
                }
                ("GET", "/api/hex/tasks") => (
                    200,
                    Vec::new(),
                    json!({
                        "cursor": 1,
                        "tasks": [task(ts, "done", 1)],
                    }),
                ),
                ("POST", "/token") => (400, Vec::new(), json!({"error": "invalid_grant"})),
                _ => (404, Vec::new(), json!({})),
            },
        );
    let auth = server.client(&dir.0);
    let cursor = auth.cursor_path(MEMBER);
    let cache = auth.cache_dir(MEMBER);
    std::fs::create_dir(&cache).unwrap();
    std::fs::write(cache.join("kept"), "saved").unwrap();
    let auth = Mutex::new(Some(auth));
    let take = || auth.lock().unwrap().take().ok_or(AuthError::Storage);

    sync::reconcile_with(Some(MEMBER), false, || {}, take);
    assert!(super::active());
    wait_until("the first load", || super::snapshot().tasks.len() == 1);
    assert!(cursor.exists());

    reject.store(true, Ordering::Release);
    let handle = super::handle().unwrap();
    handle.refresh();
    wait_until("reauth required", || super::snapshot().needs_reauth);

    assert!(
        !super::active(),
        "a worker needing reauth must stop offering Slippy before the window polls"
    );
    wait_until("reauth worker exits and cleans up promptly", || {
        !cursor.exists() && !cache.exists()
    });
    assert!(
        super::snapshot().needs_reauth,
        "pane::poll must still see needs_reauth so TeamAuth can transition to NeedsReauth"
    );
    assert_eq!(
        handle.dictation("follow up".into()).err(),
        Some(Error::Auth(AuthError::Refresh))
    );
}

fn png(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            rgb.extend(pixel(x, y));
        }
    }
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&rgb)
        .unwrap();
    bytes
}

fn size_of(bytes: &[u8]) -> (u32, u32) {
    let reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .unwrap();
    let info = reader.info();
    (info.width, info.height)
}

#[test]
fn a_5k_screenshot_is_shrunk_to_a_2560_long_edge() {
    let source = png(5120, 2880, |x, y| [(x / 20) as u8, (y / 12) as u8, 128]);
    let scaled = super::image::downscale(&source).unwrap();
    assert_eq!(size_of(&scaled), (2560, 1440));
    let small = png(1200, 800, |x, _| [x as u8, 0, 0]);
    assert_eq!(super::image::downscale(&small).unwrap(), small);
    assert!(super::image::downscale(b"not a png").is_err());
}

#[test]
fn a_noisy_image_is_shrunk_until_it_fits_the_upload() {
    let mut state = 0x2545_f491_u32;
    let mut noise = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state.to_le_bytes()
    };
    let mut pixels = Vec::new();
    for _ in 0..(2600 * 1600) {
        let [r, g, b, _] = noise();
        pixels.push([r, g, b]);
    }
    let source = png(2600, 1600, |x, y| pixels[(y * 2600 + x) as usize]);
    assert!(source.len() > 4 * 1024 * 1024);
    let scaled = super::image::downscale(&source).unwrap();
    assert!(scaled.len() <= 4 * 1024 * 1024);
    let (width, height) = size_of(&scaled);
    assert!(width < 2560 && height < 1600);
    // Lossless PNG downscales to stay within the 4 MiB upload cap.
    let attachment = super::image::attachment(Kind::Screenshot, &source).unwrap();
    assert!(attachment.raw.len() <= 4 * 1024 * 1024);
    assert_eq!(attachment.mime_type, "image/png");
    assert_eq!(attachment.name, "screenshot.png");
    assert!(size_of(&attachment.raw).0 < 2560);
}

#[test]
fn an_annotation_bundle_sends_its_contact_sheet_and_words() {
    let dir = TempDir::new();
    let bundle = dir.0.join("take.hexannotation");
    std::fs::create_dir(&bundle).unwrap();
    std::fs::write(
        bundle.join("sheet.png"),
        png(3000, 1000, |x, _| [x as u8, 0, 0]),
    )
    .unwrap();
    let manifest = |words: &str| -> scrawl_capture::model::ScrawlBundle {
        serde_json::from_value(json!({
            "version": 1,
            "id": "take",
            "createdAtMs": 1_700_000_000_000_u64,
            "durationMs": 1000,
            "target": {"mode": "display", "displayId": 1, "frame": {"x": 0.0, "y": 0.0, "width": 3000.0, "height": 1000.0, "scale": 1.0}},
            "transcript": {"source": "mic", "text": words, "segments": []},
            "strokes": [],
            "marks": [],
            "events": [],
            "keyframes": [],
            "contactSheet": "sheet.png",
        }))
        .unwrap()
    };
    scrawl_capture::bundle::publish(&bundle, &manifest("Fix this button")).unwrap();
    let payload = super::bundle::read(&bundle).unwrap();
    assert_eq!(payload.text, "Fix this button");
    assert_eq!(payload.attachment.name, "annotation.png");
    assert_eq!(payload.attachment.mime_type, "image/png");
    assert_eq!(size_of(&payload.attachment.raw), (2560, 853));
    assert!(payload.thread_key.is_none());

    let mut with_ctx = manifest("Change spread to +450 bps");
    with_ctx.context.insert(
        "slippy.pageUrl".into(),
        "https://deal.example.test/#slide-2".into(),
    );
    with_ctx
        .context
        .insert("slippy.pageTitle".into(), "Example Term Sheet".into());
    with_ctx
        .context
        .insert("slippy.siteRev".into(), "12".into());
    with_ctx
        .context
        .insert("slippy.targetSelector".into(), "#kpi-2".into());
    with_ctx.context.insert(
        "slippy.targetSummary".into(),
        "div \"SPREAD +500 bps\"".into(),
    );
    scrawl_capture::bundle::publish(&bundle, &with_ctx).unwrap();
    let payload = super::bundle::read(&bundle).unwrap();
    assert_eq!(
        payload.text,
        "Change spread to +450 bps\n\nContext:\nPage: https://deal.example.test/#slide-2 (v12)\nTitle: Example Term Sheet\nTarget: #kpi-2 (div \"SPREAD +500 bps\")"
    );
    assert_eq!(
        payload.thread_key.as_ref().map(|k| k.site_key.as_str()),
        Some("web:deal.example.test")
    );

    scrawl_capture::bundle::publish(&bundle, &manifest("  ")).unwrap();
    assert_eq!(super::bundle::read(&bundle).unwrap().text, "Annotation");
    std::fs::remove_file(bundle.join("sheet.png")).unwrap();
    assert_eq!(super::bundle::read(&bundle).err(), Some(Error::Image));

    let frame =
        scrawl_capture::model::RgbaFrame::new(0, 64, 32, [120, 40, 20, 255].repeat(64 * 32));
    scrawl_capture::contact_sheet::save(&frame, &bundle.join("sheet.webp")).unwrap();
    let mut webp = manifest("Fix this button");
    webp.contact_sheet = "sheet.webp".into();
    scrawl_capture::bundle::publish(&bundle, &webp).unwrap();
    let payload = super::bundle::read(&bundle).unwrap();
    assert_eq!(payload.text, "Fix this button");
    assert_eq!(payload.attachment.name, "annotation.webp");
    assert_eq!(payload.attachment.mime_type, "image/webp");
    assert_eq!(&payload.attachment.raw[..4], b"RIFF");
    assert_eq!(super::image::size(&payload.attachment.raw), Some((64, 32)));
}

#[test]
fn format_strokes_block_maps_multi_stroke_phrases_and_skips_single_stroke() {
    use scrawl_capture::model::{Stroke, WordTiming};
    let stroke = |t0, t1| Stroke {
        t0,
        t1,
        fw: 1000,
        fh: 1000,
        on: None,
        pin: None,
        laser: false,
        pts: vec![1000, 1000, 0, 2000, 2000, (t1 - t0) as i32],
    };
    let word = |t0, t1, text: &str| WordTiming {
        t0,
        t1,
        text: text.to_owned(),
    };
    assert_eq!(
        super::bundle::format_strokes_block(&[stroke(2081, 3156)], &[word(2120, 2285, "remove")]),
        None
    );
    let strokes = vec![
        stroke(2081, 3156),
        stroke(3832, 5020),
        stroke(7912, 8961),
        stroke(10021, 11215),
    ];
    let words = vec![
        word(2120, 2285, "remove"),
        word(2520, 3565, "this"),
        word(3880, 4285, "and"),
        word(4520, 5085, "cutoff"),
        word(7880, 8285, "and"),
        word(8280, 8445, "date"),
        word(9720, 10125, "and"),
        word(10120, 10520, "make"),
        word(10520, 10920, "green"),
    ];
    let block = super::bundle::format_strokes_block(&strokes, &words).unwrap();
    assert_eq!(
        block,
        "Marks (numbered in drawing order on the image):\n#1 (0:02–0:03): \"remove this\"\n#2 (0:04–0:05): \"and cutoff\"\n#3 (0:08–0:09): \"and date\"\n#4 (0:10–0:11): \"and make green\""
    );
}

#[test]
fn format_body_matches_hex_paste_timeline_without_local_paths() {
    let bundle: scrawl_capture::model::ScrawlBundle = serde_json::from_value(json!({
        "version": 1,
        "id": "multi-frame",
        "createdAtMs": 1_700_000_000_000_u64,
        "durationMs": 20_000,
        "target": {
            "mode": "display",
            "app": "Google Chrome",
            "displayId": 1,
            "frame": {"x": 0.0, "y": 0.0, "width": 1728.0, "height": 1117.0, "scale": 2.0}
        },
        "transcript": {
            "source": "hex",
            "text": "Remove these dots and update the spread",
            "segments": []
        },
        "note": "Keep the red error badge",
        "context": {
            "slippy.pageUrl": "https://deal.example.test/",
            "slippy.pageTitle": "The Winter Reserve · UBTC"
        },
        "autocrop": {
            "label": "the activity in Google Chrome",
            "fullFrames": "frames-full",
            "fullContactSheet": "contact-sheet-full.png",
            "crops": []
        },
        "strokes": [],
        "marks": [],
        "events": [],
        "keyframes": [
            {"index": 1, "t": 8000, "reason": "speech", "file": "frames/frame-01.png", "event": "spoken", "said": "Remove these dots"},
            {"index": 2, "t": 16000, "reason": "scene_change", "file": "frames/frame-02.png", "event": "scene changed"}
        ],
        "contactSheet": "contact-sheet.png"
    }))
    .unwrap();

    let body = super::bundle::format_body(&bundle);
    assert!(
        body.contains("[hex-annotate 0:20 · Google Chrome]"),
        "{body}"
    );
    assert!(body.contains("Note: Keep the red error badge"), "{body}");
    assert!(
        body.contains("Cropped to: the activity in Google Chrome"),
        "{body}"
    );
    assert!(body.contains("- #1 (0:08) “Remove these dots”"), "{body}");
    assert!(body.contains("- #2 (0:16) scene changed"), "{body}");
    assert!(!body.contains("frames-full"), "{body}");
    assert!(!body.contains("in that folder"), "{body}");
    assert!(!body.contains("slippy.pageUrl"), "{body}");
}

/// A server whose tasks the test edits, each detail answering with the
/// task's own messages.
#[derive(Default)]
struct Threads {
    tasks: Vec<Value>,
    messages: HashMap<String, Vec<Value>>,
    /// Details answer with this task state instead, as a lagging read.
    stale: Option<Value>,
    files: HashMap<String, (&'static str, Vec<u8>)>,
    /// The `ts` a create answers with.
    created: Option<String>,
}

fn threads_server(threads: Arc<Mutex<Threads>>) -> Mock {
    Mock::start(move |request| {
        let mut threads = threads.lock().unwrap();
        let path = request.path.trim_start_matches("/api/hex/tasks");
        match (
            request.method.as_str(),
            path.split('/').collect::<Vec<_>>().as_slice(),
        ) {
            ("GET", [""]) => ok(History {
                tasks: threads.tasks.clone(),
            }
            .list(request)),
            ("GET", ["", ts]) => {
                // A background detail read can race a simulated deletion.
                let Some(task) = threads.tasks.iter().find(|task| task["ts"] == *ts) else {
                    return (404, Vec::new(), json!({"error":"not_found"}));
                };
                ok(json!({
                    "task": threads.stale.as_ref().unwrap_or(task),
                    "messages": threads.messages.get(*ts).cloned().unwrap_or_default(),
                }))
            }
            // A new task under `created`: its message names each upload `U<n>`.
            ("POST", [""]) => {
                let ts = threads.created.clone().unwrap();
                let (text, files): (Value, Vec<Value>) = if request.is_multipart() {
                    let (fields, raw_files) = request.multipart();
                    let files = raw_files
                        .iter()
                        .enumerate()
                        .map(|(index, (name, mime, _))| {
                            json!({"id": format!("U{}", index + 1), "name": name, "mimeType": mime})
                        })
                        .collect();
                    (json!(fields["text"]), files)
                } else {
                    let body = request.json();
                    let files = body["files"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .map(|(index, file)| {
                            json!({"id": format!("U{}", index + 1), "name": file["name"], "mimeType": file["mimeType"]})
                        })
                        .collect();
                    (body["text"].clone(), files)
                };
                let seq = threads.tasks.len() as u64 + 1;
                let created = task(&ts, "queued", seq);
                threads.tasks.push(created.clone());
                threads.messages.insert(
                    ts.clone(),
                    vec![json!({"ts": ts, "role": "user", "text": text, "files": files})],
                );
                (
                    202,
                    Vec::new(),
                    json!({"task": created, "deduplicated": false}),
                )
            }
            ("POST", ["", ts, "messages"]) => {
                let Some(existing) = threads.tasks.iter_mut().find(|task| task["ts"] == *ts) else {
                    return (404, Vec::new(), json!({"error": "not_found"}));
                };
                existing["seq"] = json!(existing["seq"].as_u64().unwrap_or(1) + 1);
                let updated = existing.clone();
                (
                    202,
                    Vec::new(),
                    json!({"task": updated, "messageTs": format!("{ts}1"), "deduplicated": false}),
                )
            }
            ("GET", ["", _, "files", id]) => match threads.files.get(*id) {
                Some((kind, bytes)) => raw(kind, bytes),
                None => (404, Vec::new(), json!({"error": "Not found"})),
            },
            _ => (404, Vec::new(), json!({"error": "Not found"})),
        }
    })
}

fn titled(ts: &str, status: &str, seq: u64, title: &str) -> Value {
    let mut task = task(ts, status, seq);
    task["title"] = json!(title);
    task
}

fn answer(ts: &str, text: &str) -> Value {
    json!({"ts": ts, "role": "assistant", "text": text, "files": []})
}

#[test]
fn a_new_title_alone_never_notifies_again_but_a_new_answer_does() {
    let dir = TempDir::new();
    let (done, waiting) = ("991795815724.000001", "991795815724.000002");
    let threads = Arc::new(Mutex::new(Threads {
        tasks: vec![task(done, "running", 1), task(waiting, "running", 2)],
        ..Threads::default()
    }));
    let server = threads_server(threads.clone());
    let worker = Worker::start(server.client(&dir.0), MEMBER, false, Arc::new(|| {})).unwrap();
    wait_until("the first load", || {
        worker.handle.snapshot().tasks.len() == 2
    });

    // Both finish: each notifies once.
    {
        let mut threads = threads.lock().unwrap();
        threads.tasks = vec![task(done, "done", 3), task(waiting, "waiting", 4)];
        threads
            .messages
            .insert(done.into(), vec![answer("991795815724.000010", "Sent it.")]);
        threads.messages.insert(
            waiting.into(),
            vec![answer("991795815724.000011", "Which account?")],
        );
    }
    worker.handle.refresh();
    wait_until("both notifications", || {
        posted(done).len() == 1 && posted(waiting).len() == 1
    });

    // The server names the finished thread: a new seq, same status and answer.
    threads.lock().unwrap().tasks[0] = titled(done, "done", 5, "Renewal email sent");
    worker.handle.refresh();
    wait_until("the new title", || {
        worker
            .handle
            .snapshot()
            .tasks
            .iter()
            .any(|task| task.title == "Renewal email sent")
    });
    assert_eq!(posted(done).len(), 1, "a title change notified");

    // Still waiting, but Slippy asked something new: that notifies.
    {
        let mut threads = threads.lock().unwrap();
        threads.tasks[1] = task(waiting, "waiting", 6);
        threads
            .messages
            .get_mut(waiting)
            .unwrap()
            .push(answer("991795815724.000012", "And which quarter?"));
    }
    worker.handle.refresh();
    wait_until("the second question", || posted(waiting).len() == 2);
    assert_eq!(
        posted(waiting)[1],
        (
            format!("hex.slippy.{waiting}.6"),
            "And which quarter?".into()
        )
    );
    assert_eq!(posted(done).len(), 1);
    worker.stop_and_join();
}

#[test]
fn a_detail_behind_the_list_holds_the_notification_until_it_catches_up() {
    let dir = TempDir::new();
    let ts = "991795815725.000001";
    let threads = Arc::new(Mutex::new(Threads {
        tasks: vec![task(ts, "running", 1)],
        ..Threads::default()
    }));
    let server = threads_server(threads.clone());
    let auth = server.client(&dir.0);
    let cursor = auth.cursor_path(MEMBER);
    let worker = Worker::start(auth, MEMBER, false, Arc::new(|| {})).unwrap();
    wait_until("the first load", || {
        worker.handle.snapshot().tasks.len() == 1
    });
    {
        let mut threads = threads.lock().unwrap();
        threads.tasks[0] = task(ts, "done", 2);
        threads.stale = Some(task(ts, "running", 1));
        threads
            .messages
            .insert(ts.into(), vec![answer("991795815725.000010", "Done.")]);
    }
    worker.handle.refresh();
    let details = || {
        server
            .requests()
            .iter()
            .filter(|request| request.path.ends_with(ts))
            .count()
    };
    wait_until("the stale detail", || details() >= 1);
    worker.handle.refresh();
    wait_until("another stale detail", || details() >= 2);
    assert!(posted(ts).is_empty());
    assert_eq!(std::fs::read_to_string(&cursor).unwrap(), "1");
    assert_eq!(worker.handle.snapshot().tasks[0].status, Status::Running);

    threads.lock().unwrap().stale = None;
    worker.handle.refresh();
    wait_until("the notification", || posted(ts).len() == 1);
    wait_until("the cursor", || {
        std::fs::read_to_string(&cursor).is_ok_and(|seq| seq == "2")
    });
    worker.stop_and_join();
}

fn image_threads(ts: &str, png: Vec<u8>) -> Threads {
    let file = |id: &str, name: &str, kind: &str| json!({"id": id, "name": name, "mimeType": kind});
    Threads {
        tasks: vec![task(ts, "done", 1)],
        messages: HashMap::from([(
            ts.to_owned(),
            vec![json!({
                "ts": ts,
                "role": "user",
                "text": "Fix this",
                "files": [
                    file("F1", "annotation.png", "image/png"),
                    file("F2", "notes.txt", "text/plain"),
                    file("F3", "gone.png", "image/png"),
                ],
            })],
        )]),
        files: HashMap::from([
            ("F1".to_owned(), ("image/png", png)),
            ("F2".to_owned(), ("text/plain", b"notes".to_vec())),
        ]),
        ..Threads::default()
    }
}

#[test]
fn the_file_endpoint_returns_an_attachments_bytes() {
    let dir = TempDir::new();
    let image = png(4, 4, |x, y| [x as u8 * 60, y as u8 * 60, 0]);
    let server = threads_server(Arc::new(Mutex::new(image_threads(TS, image.clone()))));
    let auth = server.client(&dir.0);
    let cancel = AtomicBool::new(false);
    let client = Client {
        dispatch_cancel: None,
        auth: &auth,
        member: MEMBER,
        cancel: &cancel,
        tasks_mode: false,
    };
    assert_eq!(
        client.file(TS, "F1").unwrap(),
        ("image/png".to_owned(), image)
    );
    assert_eq!(client.file(TS, "F3").err(), Some(Error::Rejected(404)));
    // Never sent: neither names one file of one task.
    assert_eq!(client.file(TS, "../F1").err(), Some(Error::Rejected(404)));
    assert_eq!(client.file("../x", "F1").err(), Some(Error::Rejected(404)));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, format!("/api/hex/tasks/{TS}/files/F1"));
    assert_eq!(requests[0].headers["authorization"], "Bearer access-0");
}

#[test]
fn the_selected_threads_images_are_fetched_once_and_dropped_at_sign_out() {
    let dir = TempDir::new();
    let ts = "991795815726.000001";
    let image = png(4, 4, |x, _| [x as u8 * 60, 0, 0]);
    let server = threads_server(Arc::new(Mutex::new(image_threads(ts, image.clone()))));
    let auth = server.client(&dir.0);
    let cache_dir = auth.cache_dir(MEMBER);
    let auth = Mutex::new(Some(auth));
    let take = || auth.lock().unwrap().take().ok_or(AuthError::Storage);
    sync::reconcile_with(Some(MEMBER), true, || {}, take);
    wait_until("the first load", || super::snapshot().tasks.len() == 1);
    super::handle().unwrap().select(ts.into());
    let key = |id: &str| (ts.to_owned(), id.to_owned());
    wait_until("the images", || {
        let images = super::snapshot().thumbs;
        images.contains_key(&key("F1")) && images.contains_key(&key("F3"))
    });
    let images = super::snapshot().thumbs;
    // Its thumbnail: a small JPEG, the full image kept on disk.
    let thumb = images[&key("F1")].clone().unwrap();
    assert_eq!(&thumb[..2], [0xFF, 0xD8]);
    // The preview reads the full image from disk, not the server.
    super::handle().unwrap().open_preview(key("F1"));
    let opened = super::snapshot().preview_image.unwrap();
    assert_eq!((opened.0, &opened.1[..]), (key("F1"), image.as_slice()));
    super::handle().unwrap().close_preview();
    assert!(super::snapshot().preview_image.is_none());
    // Not found: the file's name shows instead, and it isn't asked again.
    assert_eq!(images[&key("F3")], None);
    // Not an image: never fetched.
    assert!(!images.contains_key(&key("F2")));
    super::handle().unwrap().refresh();
    super::handle().unwrap().refresh();
    let version = super::snapshot().version;
    wait_until("another detail", || super::snapshot().version > version);
    let fetched = |id: &str| {
        server
            .requests()
            .iter()
            .filter(|request| request.path.ends_with(&format!("/files/{id}")))
            .count()
    };
    assert_eq!((fetched("F1"), fetched("F2"), fetched("F3")), (1, 0, 1));

    super::sign_out();
    assert!(super::snapshot().thumbs.is_empty());
    sync::reconcile_with(None, false, || {}, || Err(AuthError::Storage));
    wait_until("the worker to stop", || !sync::stopping());
    // Signed out: this member's images are gone from disk too.
    assert!(!cache_dir.exists());
}

#[test]
fn the_image_cache_keeps_the_newest_attachments() {
    let mut cache = sync::ImageCache::default();
    for index in 0..sync::MAX_IMAGES + 3 {
        cache.insert(
            (TS.into(), format!("F{index}")),
            Some(Arc::from(&b"png"[..])),
        );
    }
    let entries = &cache.entries;
    assert_eq!(entries.len(), sync::MAX_IMAGES);
    assert!(!entries.contains_key(&(TS.into(), "F2".into())));
    assert!(entries.contains_key(&(TS.into(), "F3".into())));
}

/// A JPEG's pixel size, from its frame header.
fn jpeg_size(bytes: &[u8]) -> (u32, u32) {
    assert_eq!(&bytes[..2], [0xFF, 0xD8], "not a JPEG");
    let mut at = 2;
    while at + 9 < bytes.len() {
        assert_eq!(bytes[at], 0xFF);
        let marker = bytes[at + 1];
        let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
            let height = u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]);
            let width = u16::from_be_bytes([bytes[at + 7], bytes[at + 8]]);
            return (width.into(), height.into());
        }
        at += 2 + len;
    }
    panic!("no JPEG frame");
}

/// A Retina screenshot's look: a flat sidebar, lines of dark "text" on a
/// light page, and a photo-like panel of soft noise.
fn screenshot(width: u32, height: u32) -> Vec<u8> {
    let mut state = 0x9e37_79b9_u32;
    let mut noise = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state & 0x07) as u8
    };
    let mut pixels = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            let grain = noise();
            pixels.push(if x < width / 5 {
                [236, 236, 240]
            } else if x > width * 3 / 5 && y > height / 4 && y < height * 3 / 4 {
                [
                    (x * 160 / width) as u8 + grain,
                    (y * 160 / height) as u8 + grain,
                    120 + grain,
                ]
            } else if y % 32 < 10 && (x / 9) % 7 < 5 && (x + y) % 3 != 0 {
                [40, 40, 48]
            } else {
                [252, 252, 252]
            });
        }
    }
    png(width, height, |x, y| pixels[(y * width + x) as usize])
}

#[test]
fn uploads_are_lossless_pngs_at_most_2560_pixels_and_pass_through_when_in_bounds() {
    let source = screenshot(3024, 1964);
    let attachment = super::image::attachment(Kind::Screenshot, &source).unwrap();
    let png_bytes = &attachment.raw;
    assert_eq!(attachment.mime_type, "image/png");
    assert_eq!(attachment.name, "screenshot.png");
    assert_eq!(size_of(png_bytes), (2560, 1662));
    assert!(png_bytes.len() <= 4 * 1024 * 1024);
    // An in-bounds PNG passes straight through with zero re-encoding.
    let small_source = screenshot(800, 500);
    let small = super::image::attachment(Kind::Annotation, &small_source).unwrap();
    assert_eq!(small.raw, small_source);
    assert_eq!(small.name, "annotation.png");
    assert_eq!(small.mime_type, "image/png");
    // A transparent capture (a window's shadow) passes through preserving alpha.
    let mut rgba = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut rgba, 64, 32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let pixels: Vec<u8> = (0..64 * 32)
            .flat_map(|i| [10, 20, 30, (i % 256) as u8])
            .collect();
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
    let rgba_att = super::image::attachment(Kind::Screenshot, &rgba).unwrap();
    assert_eq!(rgba_att.raw, rgba);
    assert_eq!(size_of(&rgba_att.raw), (64, 32));
    // Not an image: no upload.
    assert_eq!(
        super::image::attachment(Kind::Screenshot, b"nope").err(),
        Some(Error::Image)
    );

    let thumb = super::image::thumbnail(png_bytes).unwrap();
    // Its short edge fills the 64-point square at 2x.
    assert_eq!(jpeg_size(&thumb), (198, 128));
    assert!(thumb.len() < 16 * 1024);
    assert_eq!(super::image::size(png_bytes), Some((2560, 1662)));
    // A panorama's long edge stops at 512; a tiny image keeps its size.
    let wide = super::image::thumbnail(&screenshot(4000, 400)).unwrap();
    assert_eq!(jpeg_size(&wide), (512, 51));
    let tiny = super::image::thumbnail(&png(40, 30, |_, _| [9, 9, 9])).unwrap();
    assert_eq!(jpeg_size(&tiny), (40, 30));
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn the_disk_cache_is_private_and_lets_the_least_recently_used_go() {
    assert_eq!(super::cache::CAP, 50 * 1024 * 1024);
    let dir = TempDir::new();
    let folder = dir.0.join("slippy.cache");
    let full = super::image::attachment(Kind::Screenshot, &screenshot(1200, 800))
        .unwrap()
        .raw;
    let cache = DiskCache::new(folder.clone());
    assert!(cache.full(TS, "F1").is_none());
    let thumb = cache.store(TS, "F1", &full);
    assert_eq!(jpeg_size(&thumb), (192, 128));
    let file = |id: &str, kind: &str| folder.join(format!("{}-{id}.{kind}", TS.replace('.', "_")));
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(mode(&file("F1", "img")), 0o600);
    assert_eq!(mode(&file("F1", "thumb")), 0o600);
    assert_eq!(cache.full(TS, "F1").as_deref(), Some(full.as_slice()));
    assert_eq!(cache.thumb(TS, "F1"), Some(thumb.clone()));
    // A lost thumbnail is made again from the full image.
    std::fs::remove_file(file("F1", "thumb")).unwrap();
    assert_eq!(jpeg_size(&cache.thumb(TS, "F1").unwrap()), (192, 128));
    assert!(file("F1", "thumb").exists());
    // Nothing outside the folder's names is read or written.
    assert!(cache.full("../x", "F1").is_none());
    assert!(cache.full(TS, "../F1").is_none());
    cache.store(TS, "../F9", &full);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
    // An upload waits for its id.
    cache.stage(TS, TS, 0, &full);
    assert!(cache.thumb(TS, "U1").is_none());
    assert!(cache.claim(TS, TS, 0, "U1"));
    assert!(!cache.claim(TS, TS, 0, "U1"));
    assert_eq!(cache.full(TS, "U1").as_deref(), Some(full.as_slice()));
    std::fs::remove_dir_all(&folder).unwrap();

    // Room for three and a half: the fourth lets the least recently used go.
    let pair = (full.len() + thumb.len()) as u64;
    let cache = DiskCache::with_cap(folder.clone(), pair * 7 / 2);
    for id in ["F1", "F2", "F3"] {
        cache.store(TS, id, &full);
        thread::sleep(Duration::from_millis(20));
    }
    assert!(cache.thumb(TS, "F1").is_some(), "F1 used again");
    thread::sleep(Duration::from_millis(20));
    cache.store(TS, "F4", &full);
    let kept = |id: &str| file(id, "img").exists() && file(id, "thumb").exists();
    assert!(!file("F2", "img").exists() && !file("F2", "thumb").exists());
    assert!(kept("F1") && kept("F3") && kept("F4"));
    cache.clear();
    assert!(!folder.exists());
}

/// Waits for every command sent before it to finish.
fn barrier(handle: &sync::Handle) {
    handle.barrier();
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
}

#[test]
fn an_upload_seeds_the_cache_so_its_thread_never_downloads_it() {
    let dir = TempDir::new();
    let ts = "991795815727.000001";
    let threads = Arc::new(Mutex::new(Threads {
        created: Some(ts.into()),
        ..Threads::default()
    }));
    let server = threads_server(threads.clone());
    let auth = server.client(&dir.0);
    let folder = auth.cache_dir(MEMBER);
    let worker = Worker::start(auth, MEMBER, true, Arc::new(|| {})).unwrap();
    let sent = worker
        .handle
        .image(
            Origin::Screenshot,
            screenshot(3024, 1964),
            "Fix this".into(),
        )
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    assert_eq!(sent.ts, ts);
    let post_req = server
        .requests()
        .into_iter()
        .find(|request| request.method == "POST")
        .unwrap();
    assert!(post_req.is_multipart());
    let (_, posted_files) = post_req.multipart();
    assert_eq!(posted_files[0].0, "screenshot.png");
    assert_eq!(posted_files[0].1, "image/png");

    let key = (ts.to_owned(), "U1".to_owned());
    worker.handle.select(ts.into());
    wait_until("the thumbnail", || {
        worker
            .handle
            .snapshot()
            .thumbs
            .get(&key)
            .is_some_and(Option::is_some)
    });
    let thumb = worker.handle.snapshot().thumbs[&key].clone().unwrap();
    assert_eq!(jpeg_size(&thumb), (198, 128));
    worker.handle.open_preview(key.clone());
    let (open, full) = worker.handle.snapshot().preview_image.unwrap();
    assert_eq!((open, size_of(&full)), (key.clone(), (2560, 1662)));
    worker.handle.close_preview();
    assert!(worker.handle.snapshot().preview_image.is_none());
    let downloads = || {
        server
            .requests()
            .iter()
            .filter(|request| request.path.contains("/files/"))
            .count()
    };
    barrier(&worker.handle);
    assert_eq!(downloads(), 0);

    // Hex quits (the folder stays) and starts again: selecting it populates
    // both its thread detail and thumbnail straight from disk, with zero
    // network calls for detail or files.
    let kept = dir.0.join("kept");
    copy_dir(&folder, &kept);
    worker.stop_and_join();
    assert!(!folder.exists(), "stopping (sign-out) deletes the folder");
    copy_dir(&kept, &folder);
    let details_before = server
        .requests()
        .iter()
        .filter(|request| request.path == format!("/api/hex/tasks/{ts}"))
        .count();
    let worker = Worker::start(server.client(&dir.0), MEMBER, true, Arc::new(|| {})).unwrap();
    wait_until("the reload", || worker.handle.snapshot().tasks.len() == 1);
    worker.handle.select(ts.into());
    let immediate = worker.handle.snapshot();
    assert!(
        matches!(immediate.detail, Some(Ok(ref detail)) if detail.task.ts == ts),
        "cached detail should appear synchronously on select"
    );
    assert_eq!(immediate.thumbs.get(&key), Some(&Some(thumb)));
    worker.handle.open_preview(key.clone());
    assert!(worker.handle.snapshot().preview_image.is_some());
    barrier(&worker.handle);
    assert_eq!(downloads(), 0);
    let details_after = server
        .requests()
        .iter()
        .filter(|request| request.path == format!("/api/hex/tasks/{ts}"))
        .count();
    assert_eq!(details_after, details_before);
    worker.stop_and_join();
    assert!(!folder.exists());
}

#[test]
fn a_thread_selected_again_shows_at_once_and_asks_again_only_once_it_moved() {
    let dir = TempDir::new();
    let (a, b) = ("991795815728.000001", "991795815728.000002");
    let threads = Arc::new(Mutex::new(Threads {
        tasks: vec![task(a, "done", 1), task(b, "done", 2)],
        messages: HashMap::from([
            (
                a.to_owned(),
                vec![answer("991795815728.000010", "A's answer")],
            ),
            (
                b.to_owned(),
                vec![answer("991795815728.000011", "B's answer")],
            ),
        ]),
        ..Threads::default()
    }));
    let server = threads_server(threads.clone());
    let worker = Worker::start(server.client(&dir.0), MEMBER, true, Arc::new(|| {})).unwrap();
    wait_until("the first load", || {
        worker.handle.snapshot().tasks.len() == 2
    });
    let asked = |ts: &str| {
        server
            .requests()
            .iter()
            .filter(|request| request.path == format!("/api/hex/tasks/{ts}"))
            .count()
    };
    let shown = || match worker.handle.snapshot().detail {
        Some(Ok(detail)) => Some((detail.task.ts, detail.task.seq)),
        _ => None,
    };
    worker.handle.select(a.into());
    barrier(&worker.handle);
    worker.handle.select(b.into());
    barrier(&worker.handle);
    assert_eq!((asked(a), asked(b)), (1, 1));
    assert_eq!(shown(), Some((b.to_owned(), 2)));

    // Back to A: its thread at once, no "Loading…", and no request.
    worker.handle.select(a.into());
    assert_eq!(shown(), Some((a.to_owned(), 1)));
    barrier(&worker.handle);
    worker.handle.poll_now();
    barrier(&worker.handle);
    assert_eq!(asked(a), 1);

    // A moves on: the next poll asks again.
    threads.lock().unwrap().tasks[0] = task(a, "running", 3);
    worker.handle.poll_now();
    barrier(&worker.handle);
    assert_eq!(asked(a), 2);
    assert_eq!(shown(), Some((a.to_owned(), 3)));
    // Refresh always asks.
    worker.handle.refresh();
    barrier(&worker.handle);
    assert_eq!(asked(a), 3);
    worker.stop_and_join();
}

#[test]
fn same_site_annotations_continue_existing_thread_with_image_and_fallback_on_404() {
    let dir = TempDir::new();
    let threads = Arc::new(Mutex::new(Threads {
        created: Some(TS.into()),
        ..Threads::default()
    }));
    let server = threads_server(threads.clone());
    let worker = Worker::start(server.client(&dir.0), MEMBER, true, Arc::new(|| {})).unwrap();
    let make_image = || {
        super::image::attachment(
            super::image::Kind::Annotation,
            &png(32, 32, |_, _| [12, 34, 56]),
        )
        .unwrap()
    };
    let site_a = super::thread_match::ThreadContextKey::from_page(
        Some("https://deal.example.test/"),
        Some("#kpi-spread"),
        Some("div \"SPREAD +500 bps\""),
    );
    let site_b = super::thread_match::ThreadContextKey::from_page(
        Some("https://other.example.test/"),
        Some("#hero"),
        None,
    );

    // First annotation on site A creates a thread.
    let first = worker
        .handle
        .submit_payload({
            let key = site_a.clone();
            let img = make_image();
            move || {
                Ok(super::sync::SubmitPayload {
                    origin: Origin::Annotate,
                    text: "Change spread to +450 bps".into(),
                    files: vec![img],
                    destination: crate::slippy::SubmitDestination::Recent(key),
                    idempotency_key: None,
                    encode_ms: None,
                })
            }
        })
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    assert_eq!(first.ts, TS);

    // Second annotation on site A reuses the same thread via POST /messages with attachment!
    let second = worker
        .handle
        .submit_payload({
            let key = site_a.clone();
            let img = make_image();
            move || {
                Ok(super::sync::SubmitPayload {
                    origin: Origin::Annotate,
                    text: "Make the coupon 8.99% too".into(),
                    files: vec![img],
                    destination: crate::slippy::SubmitDestination::Recent(key),
                    idempotency_key: None,
                    encode_ms: None,
                })
            }
        })
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    assert_eq!(second.ts, TS);

    // Annotation on a different site creates a fresh thread.
    threads.lock().unwrap().created = Some("991795815729.000001".into());
    let third = worker
        .handle
        .submit_payload({
            let key = site_b;
            let img = make_image();
            move || {
                Ok(super::sync::SubmitPayload {
                    origin: Origin::Annotate,
                    text: "Update hero title".into(),
                    files: vec![img],
                    destination: crate::slippy::SubmitDestination::Recent(key),
                    idempotency_key: None,
                    encode_ms: None,
                })
            }
        })
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    assert_eq!(third.ts, "991795815729.000001");

    // Removing site A's thread causes a 404 on /messages and seamless fallback to POST /tasks.
    threads.lock().unwrap().tasks.retain(|t| t["ts"] != TS);
    threads.lock().unwrap().created = Some("991795815730.000001".into());
    let fourth = worker
        .handle
        .submit_payload({
            let key = site_a;
            let img = make_image();
            move || {
                Ok(super::sync::SubmitPayload {
                    origin: Origin::Annotate,
                    text: "One more tweak after close".into(),
                    files: vec![img],
                    destination: crate::slippy::SubmitDestination::Recent(key),
                    idempotency_key: None,
                    encode_ms: None,
                })
            }
        })
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    assert_eq!(fourth.ts, "991795815730.000001");

    let requests = server.requests();
    let reply_reqs: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == format!("/api/hex/tasks/{TS}/messages"))
        .collect();
    assert_eq!(reply_reqs.len(), 2);
    assert!(reply_reqs[0].is_multipart());
    let (reply_fields, reply_files) = reply_reqs[0].multipart();
    assert_eq!(reply_fields["text"], "Make the coupon 8.99% too");
    assert_eq!(reply_files.len(), 1);
    assert_eq!(reply_files[0].0, "annotation.png");
    assert_eq!(reply_files[0].1, "image/png");

    let creates: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/hex/tasks")
        .collect();
    assert_eq!(creates.len(), 3);

    worker.stop_and_join();
}

#[test]
fn reconcile_restarts_the_worker_when_the_backend_origin_changes() {
    struct SignOutGuard;
    impl Drop for SignOutGuard {
        fn drop(&mut self) {
            super::sign_out();
            sync::reconcile_with(None, false, || {}, || Err(AuthError::Storage));
            wait_until("origin guard worker stop", || !sync::stopping());
        }
    }

    let _guard = SignOutGuard;
    let dir_a = TempDir::new();
    let dir_b = TempDir::new();
    let ts_a = "991795815740.000001";
    let ts_b = "991795815741.000001";
    let server_a = history_server(Arc::new(Mutex::new(History {
        tasks: vec![task(ts_a, "waiting", 1)],
    })));
    let server_b = history_server(Arc::new(Mutex::new(History {
        tasks: vec![task(ts_b, "waiting", 1)],
    })));

    let auth_a = server_a.client(&dir_a.0);
    let origin_a = auth_a.origin().to_owned();
    let auth_a = Mutex::new(Some(auth_a));
    sync::reconcile_for_origin(
        Some(MEMBER),
        Some(&origin_a),
        true,
        || {},
        || auth_a.lock().unwrap().take().ok_or(AuthError::Storage),
    );
    wait_until("server_a task loaded", || {
        super::snapshot().tasks.iter().any(|t| t.ts == ts_a)
    });

    let auth_b = server_b.client(&dir_b.0);
    let origin_b = auth_b.origin().to_owned();
    assert_ne!(origin_a, origin_b);
    let auth_b = Mutex::new(Some(auth_b));
    // First reconcile stops the worker pinned to origin_a.
    sync::reconcile_for_origin(
        Some(MEMBER),
        Some(&origin_b),
        true,
        || {},
        || auth_b.lock().unwrap().take().ok_or(AuthError::Storage),
    );
    wait_until("old worker stopped", || !sync::stopping());
    // Next reconcile starts a new worker pinned to origin_b with the same member.
    sync::reconcile_for_origin(
        Some(MEMBER),
        Some(&origin_b),
        true,
        || {},
        || auth_b.lock().unwrap().take().ok_or(AuthError::Storage),
    );
    wait_until("server_b task loaded", || {
        super::snapshot().tasks.iter().any(|t| t.ts == ts_b)
    });
}

#[test]
fn annotation_bundle_text_is_capped_to_the_server_limit_preserving_context() {
    let long_body = "word ".repeat(3_000) + "🎯".repeat(500).as_str();
    let marks = "Marks (numbered in drawing order on the image):\n#1 (0:01–0:02): \"fix this\"";
    let context =
        "Context:\nPage: https://crm.theslipstreamadvisors.com/deals/acme (v12)\nTarget: #hero";
    let fitted = super::bundle::fit_text_limit(&long_body, Some(marks), Some(context));
    assert!(
        fitted.encode_utf16().count() <= super::client::MAX_TEXT_UTF16,
        "utf16 len = {}",
        fitted.encode_utf16().count()
    );
    assert!(fitted.ends_with(context));
    assert!(fitted.contains('…'));
}

#[test]
fn active_selected_task_streams_sse_deltas_and_done_reply() {
    let dir = TempDir::new();
    let ts = "991795815742.000001";
    let sse = concat!(
        "event: snapshot\n",
        "data: {\"status\":\"running\",\"phase\":\"Thinking\",\"text\":\"\"}\n\n",
        "event: status\n",
        "data: {\"status\":\"running\",\"phase\":\"Searching CRM\"}\n\n",
        "event: delta\n",
        "data: {\"text\":\"Found 2 deals.\",\"delta\":\"Found 2 deals.\"}\n\n",
        "event: done\n",
        "data: {\"status\":\"done\",\"message\":{\"ts\":\"991795815742.000002\",\"role\":\"assistant\",\"text\":\"Found 2 deals.\",\"files\":[]}}\n\n",
    );
    let sse_path = format!("/api/hex/tasks/{ts}/stream");
    let detail_path = format!("/api/hex/tasks/{ts}");
    let server =
        Mock::start(
            move |request| match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/api/hex/tasks") => {
                    ok(json!({"cursor": 1, "tasks": [task(ts, "running", 1)]}))
                }
                ("GET", path) if path == detail_path => ok(json!({
                    "task": task(ts, "running", 1),
                    "messages": [{"ts": ts, "role": "user", "text": "List my deals", "files": []}],
                })),
                ("GET", path) if path == sse_path => raw("text/event-stream", sse.as_bytes()),
                _ => (404, Vec::new(), json!({"error": "Not found"})),
            },
        );
    let auth = server.client(&dir.0);
    let worker = Worker::start(auth, MEMBER, true, Arc::new(|| {})).unwrap();
    wait_until("active task listed", || {
        worker.handle.snapshot().tasks.iter().any(|t| t.ts == ts)
    });
    worker.handle.select(ts.into());
    wait_until("sse done reply applied", || {
        worker
            .handle
            .snapshot()
            .detail
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .is_some_and(|d| {
                d.task.status == Status::Done
                    && d.messages
                        .iter()
                        .any(|m| m.role == super::Role::Assistant && m.text == "Found 2 deals.")
            })
    });
    assert!(
        server
            .requests()
            .iter()
            .any(|req| req.method == "GET" && req.path == format!("/api/hex/tasks/{ts}/stream"))
    );
    worker.stop_and_join();
}

mod submission;
mod threads;
