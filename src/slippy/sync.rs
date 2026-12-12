use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

mod media;

use media::{next_prewarm, preview, prewarm_one, thumbs};

use super::cache::DiskCache;
use super::client::{Attachment, Client, Detail, Error, Listed, Origin, Role, Status, Task};
use super::stream::{
    LiveStream, StreamUpdate, StreamWatcher, apply_stream_done, seed_sent_message,
};
use super::telemetry::{
    Emitter, Flow, SubmissionAck, TelemetryOrigin, TelemetryTracker, last_assistant_ts, submit_flow,
};
use super::thread_match::{RecentThreads, ThreadContextKey};
use crate::team_auth::{AuthError, Client as AuthClient};

const LIMIT: u8 = 100;
const FAST: Duration = Duration::from_secs(2);
const IDLE: Duration = Duration::from_secs(60);
/// Thumbnails kept in memory at once; the oldest goes first.
pub(super) const MAX_IMAGES: usize = 64;
/// Thread details kept in memory, so selecting a thread again shows it at
/// once and asks again only once its `seq` moves.
pub(super) const MAX_DETAILS: usize = 64;
/// Newest tasks pre-warmed into the disk cache while the Slippy pane is open.
const PREWARM_LIMIT: usize = 12;
/// Polls a finished task waits for its detail to catch up with the list
/// before it notifies with what the detail has.
const LAG_RETRIES: u8 = 3;
static ACTIVE: AtomicBool = AtomicBool::new(false);
static HUD_WAKE: OnceLock<fn()> = OnceLock::new();
static SERVICE: Mutex<Service> = Mutex::new(Service {
    worker: None,
    stopping: None,
});

pub(super) type Wake = Arc<dyn Fn() + Send + Sync>;
/// A task's `ts` and one of its attachment ids.
pub(crate) type FileKey = (String, String);
/// Attachments' thumbnails: the bytes, or `None` when the fetch failed for
/// good (not found, not an image, too large). Absent while it loads.
pub(crate) type Images = HashMap<FileKey, Option<Arc<[u8]>>>;
pub(super) struct SubmitPayload {
    pub origin: Origin,
    pub text: String,
    pub files: Vec<Attachment>,
    pub thread_key: Option<ThreadContextKey>,
    pub encode_ms: Option<f64>,
}

impl SubmitPayload {
    fn plain(origin: Origin, text: String, files: Vec<Attachment>, encode_ms: Option<f64>) -> Self {
        Self {
            origin,
            text,
            files,
            thread_key: None,
            encode_ms,
        }
    }
}

type Payload = Box<dyn FnOnce() -> Result<SubmitPayload, Error> + Send>;
type Answer = Sender<Result<Task, Error>>;

#[derive(Default)]
struct Service {
    worker: Option<Worker>,
    stopping: Option<Receiver<()>>,
}

pub(super) struct Worker {
    member: String,
    origin: String,
    tasks_mode: bool,
    pub(super) handle: Handle,
    thread: JoinHandle<()>,
}

#[derive(Clone)]
pub(crate) struct Handle {
    pub(super) shared: Arc<Shared>,
    commands: Sender<Command>,
}

pub(super) type ChangeListener = Box<dyn Fn() -> bool + Send>;

pub(super) struct Shared {
    pub(super) auth: Arc<AuthClient>,
    pub(super) member: String,
    pub(super) tasks_mode: bool,
    pub(super) cancelled: AtomicBool,
    pub(super) reauth: AtomicBool,
    pane: AtomicBool,
    hud_open: AtomicBool,
    pub(super) state: Mutex<State>,
    waiters: Mutex<Vec<ChangeListener>>,
    wake: Wake,
    pub(super) cache: DiskCache,
}

#[derive(Default)]
pub(super) struct State {
    version: u64,
    pub(super) tasks: HashMap<String, Task>,
    unread: HashSet<String>,
    pub(super) selection: Option<String>,
    pub(super) detail: Option<Result<Detail, Error>>,
    error: Option<Error>,
    needs_reauth: bool,
    /// The newest assistant message `ts` each notification checked, so a
    /// title-only change never notifies again and a new answer does.
    pub(super) replies: HashMap<String, String>,
    thumbs: ImageCache,
    /// Each thread's newest detail, by `ts`.
    pub(super) details: HashMap<String, Detail>,
    /// The attachment the preview shows, and its full bytes once loaded.
    preview: Option<(FileKey, Option<Arc<[u8]>>)>,
    /// Recent annotation threads keyed by normalized site + target context.
    recent_threads: RecentThreads,
    /// Live SSE streaming state for the currently watched active task.
    pub(super) live_stream: Option<LiveStream>,
}

#[derive(Default)]
pub(super) struct ImageCache {
    pub(super) entries: Images,
    order: VecDeque<FileKey>,
}

impl ImageCache {
    pub(super) fn insert(&mut self, key: FileKey, bytes: Option<Arc<[u8]>>) {
        if self.entries.insert(key.clone(), bytes).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > MAX_IMAGES {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Snapshot {
    pub version: u64,
    pub tasks: Vec<Task>,
    pub unread: HashSet<String>,
    pub selection: Option<String>,
    pub detail: Option<Result<Detail, Error>>,
    pub error: Option<Error>,
    pub needs_reauth: bool,
    pub thumbs: Images,
    /// The open preview's full-size image, once loaded.
    pub preview_image: Option<(FileKey, Arc<[u8]>)>,
    /// Live streaming status and partial answer text for the active task.
    pub live_stream: Option<LiveStream>,
}

enum Command {
    Stop,
    /// A timed poll: the selected thread is asked again only once it moved.
    Poll,
    ViewerClosed,
    /// The Refresh button: the selected thread is asked again regardless.
    Refresh,
    Select,
    Preview,
    Submit(Payload, Instant, Answer),
    Reply(String, String, Instant, Answer),
    #[cfg(test)]
    Barrier(Sender<()>),
}

pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

fn deactivate() {
    ACTIVE.store(false, Ordering::Release);
    crate::rune_ui::labs::slippy::hud::revoke();
    #[cfg(all(target_os = "macos", not(test)))]
    super::stop_shared();
}

pub(crate) fn watch_hud(wake: fn()) {
    let _ = HUD_WAKE.set(wake);
}

pub(crate) fn set_hud_open(open: bool) {
    if let Ok(handle) = handle() {
        handle.set_view_open(&handle.shared.hud_open, open);
    }
}

pub(crate) fn handle() -> Result<Handle, Error> {
    SERVICE
        .lock()
        .unwrap()
        .worker
        .as_ref()
        .map(|worker| worker.handle.clone())
        .ok_or(Error::Unavailable)
}

pub(crate) fn snapshot() -> Snapshot {
    handle().map(|handle| handle.snapshot()).unwrap_or_default()
}

pub(crate) fn sign_out() {
    SERVICE.lock().unwrap().stop();
}

/// Starts the worker for `member`, or stops it when there is none (signed
/// out, the lab off, another account, switched backend origin, or toggled
/// Slippy Tasks mode).
pub(crate) fn reconcile(member: Option<&str>, pane: bool, wake: impl Fn() + Send + Sync + 'static) {
    let origin = crate::team_auth::effective_origin_normalized();
    let tasks_mode = crate::labs::slippy_tasks_enabled();
    reconcile_for_origin_and_mode(
        member,
        origin.as_deref(),
        tasks_mode,
        pane,
        wake,
        AuthClient::configured,
    );
}

#[cfg(test)]
pub(super) fn reconcile_with(
    member: Option<&str>,
    pane: bool,
    wake: impl Fn() + Send + Sync + 'static,
    auth: impl FnOnce() -> Result<AuthClient, AuthError>,
) {
    reconcile_for_origin_and_mode(member, None, false, pane, wake, auth);
}

#[cfg(test)]
pub(super) fn reconcile_for_origin(
    member: Option<&str>,
    expected_origin: Option<&str>,
    pane: bool,
    wake: impl Fn() + Send + Sync + 'static,
    auth: impl FnOnce() -> Result<AuthClient, AuthError>,
) {
    reconcile_for_origin_and_mode(member, expected_origin, false, pane, wake, auth);
}

pub(super) fn reconcile_for_origin_and_mode(
    member: Option<&str>,
    expected_origin: Option<&str>,
    tasks_mode: bool,
    pane: bool,
    wake: impl Fn() + Send + Sync + 'static,
    auth: impl FnOnce() -> Result<AuthClient, AuthError>,
) {
    let mut service = SERVICE.lock().unwrap();
    if service.worker.as_ref().is_some_and(|worker| {
        Some(worker.member.as_str()) != member
            || expected_origin.is_some_and(|origin| worker.origin != origin)
            || worker.tasks_mode != tasks_mode
    }) {
        service.stop();
    }
    if service
        .stopping
        .as_ref()
        .is_some_and(|done| matches!(done.try_recv(), Err(mpsc::TryRecvError::Empty)))
    {
        return;
    }
    service.stopping = None;
    let Some(member) = member else {
        return;
    };
    if service.worker.is_none()
        && let Ok(auth) = auth()
    {
        ACTIVE.store(true, Ordering::Release);
        match Worker::start_for_mode(auth, member, pane, tasks_mode, Arc::new(wake)) {
            Ok(worker) => {
                service.worker = Some(worker);
                #[cfg(all(target_os = "macos", not(test)))]
                let _ = thread::Builder::new()
                    .name("hex-chrome-bridge-init".into())
                    .spawn(super::start_shared);
            }
            Err(_) => deactivate(),
        }
    }
    if let Some(worker) = &service.worker {
        worker
            .handle
            .set_view_open(&worker.handle.shared.pane, pane);
    }
}

impl Service {
    fn stop(&mut self) {
        deactivate();
        if let Some(worker) = self.worker.take() {
            let shared = worker.handle.shared;
            shared.cancelled.store(true, Ordering::Release);
            *shared.state.lock().unwrap() = State::default();
            shared.notify_waiters();
            let _ = worker.handle.commands.send(Command::Stop);
            // ureq can be in an upload. Revoke access now and join outside the UI.
            let wake = shared.wake.clone();
            let (joined, done) = mpsc::channel();
            self.stopping = Some(done);
            thread::spawn(move || {
                let _ = worker.thread.join();
                let _ = joined.send(());
                wake();
            });
        }
    }
}

impl Handle {
    fn set_view_open(&self, viewer: &AtomicBool, open: bool) {
        if viewer.swap(open, Ordering::AcqRel) == open {
            return;
        }
        if open {
            if self.shared.hud_open.load(Ordering::Acquire) {
                self.shared.update(|_| {});
            }
            let _ = self.send(Command::Poll);
        } else if !self.shared.viewed() {
            let _ = self.send(Command::ViewerClosed);
        }
    }

    pub(super) fn snapshot(&self) -> Snapshot {
        let state = self.shared.state.lock().unwrap();
        let mut tasks: Vec<_> = state.tasks.values().cloned().collect();
        tasks.sort_by(|a, b| (&b.updated_at, &b.ts).cmp(&(&a.updated_at, &a.ts)));
        Snapshot {
            version: state.version,
            tasks,
            unread: state.unread.clone(),
            selection: state.selection.clone(),
            detail: state.detail.clone(),
            error: state.error,
            needs_reauth: state.needs_reauth,
            thumbs: state.thumbs.entries.clone(),
            preview_image: state
                .preview
                .as_ref()
                .and_then(|(key, bytes)| Some((key.clone(), bytes.clone()?))),
            live_stream: state.live_stream.clone(),
        }
    }

    pub(crate) fn dictation(&self, text: String) -> Result<Receiver<Result<Task, Error>>, Error> {
        self.submit(move || Ok((Origin::Dictation, text, Vec::new())))
    }

    pub(crate) fn image(
        &self,
        origin: Origin,
        bytes: Vec<u8>,
        words: String,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        self.submit_payload(move || {
            let (kind, fallback) = if origin == Origin::Screenshot {
                (super::image::Kind::Screenshot, "Screenshot")
            } else {
                (super::image::Kind::Annotation, "Annotation")
            };
            let text = if words.trim().is_empty() {
                fallback.into()
            } else {
                words
            };
            let (file, ms) = super::image::attachment_timed(kind, &bytes)?;
            Ok(SubmitPayload::plain(origin, text, vec![file], Some(ms)))
        })
    }

    pub(super) fn submit(
        &self,
        prepare: impl FnOnce() -> Result<(Origin, String, Vec<Attachment>), Error> + Send + 'static,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        self.submit_payload(move || {
            let (origin, text, files) = prepare()?;
            Ok(SubmitPayload::plain(origin, text, files, None))
        })
    }

    pub(super) fn submit_payload(
        &self,
        prepare: impl FnOnce() -> Result<SubmitPayload, Error> + Send + 'static,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        let (sender, receiver) = mpsc::channel();
        self.send(Command::Submit(Box::new(prepare), Instant::now(), sender))?;
        Ok(receiver)
    }

    pub(crate) fn reply(
        &self,
        ts: String,
        text: String,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        let (sender, receiver) = mpsc::channel();
        self.send(Command::Reply(ts, text, Instant::now(), sender))?;
        Ok(receiver)
    }

    /// Selects thread `ts`, showing its cached detail and thumbnails at once
    /// (from memory or disk) without waiting behind a network poll.
    pub(crate) fn select(&self, ts: String) {
        let started = Instant::now();
        let cached = {
            let state = self.shared.state.lock().unwrap();
            state.details.get(&ts).cloned()
        }
        .or_else(|| self.shared.cache.detail(&ts));
        let local_thumbs = cached
            .as_ref()
            .map(|detail| self.shared.cache.local_thumbs(detail))
            .unwrap_or_default();
        let detail_cached = cached.is_some();
        let thumbs_cached = local_thumbs.len();
        self.shared.update(|state| {
            state.unread.remove(&ts);
            if let Some(detail) = &cached {
                remember(state, detail.clone());
            }
            for (key, thumb) in local_thumbs {
                state.thumbs.insert(key, Some(thumb));
            }
            let same = state.selection.as_deref() == Some(&ts);
            if !same {
                state.detail = state.details.get(&ts).cloned().map(Ok);
                state.selection = Some(ts.clone());
                state.preview = None;
            } else if state.detail.is_none()
                && let Some(detail) = state.details.get(&ts).cloned()
            {
                state.detail = Some(Ok(detail));
            }
        });
        tracing::info!(
            target: "hex::slippy",
            ts = %ts,
            detail_cached,
            thumbs_cached,
            ms = started.elapsed().as_millis() as u64,
            "Slippy select"
        );
        let _ = self.send(Command::Select);
    }

    /// Opens attachment `key` full-size: from this Mac's cache at once, or
    /// downloaded by the worker.
    pub(crate) fn open_preview(&self, key: FileKey) {
        let started = Instant::now();
        let bytes = self.shared.cache.full(&key.0, &key.1);
        let size = bytes.as_ref().map_or(0, |data| data.len());
        let missing = bytes.is_none();
        tracing::info!(
            target: "hex::slippy",
            ts = %key.0,
            file = %key.1,
            source = if missing { "download" } else { "disk" },
            bytes = size,
            ms = started.elapsed().as_millis() as u64,
            "Slippy preview open"
        );
        self.shared
            .update(|state| state.preview = Some((key, bytes)));
        if missing {
            let _ = self.send(Command::Preview);
        }
    }

    /// Lets the preview's full-size bytes go.
    pub(crate) fn close_preview(&self) {
        if self.shared.state.lock().unwrap().preview.is_some() {
            self.shared.update(|state| state.preview = None);
        }
    }

    pub(crate) fn refresh(&self) {
        let _ = self.send(Command::Refresh);
    }

    /// Triggers a poll on the Slippy worker thread.
    pub(super) fn poll_now(&self) {
        let _ = self.send(Command::Poll);
    }

    fn send(&self, command: Command) -> Result<(), Error> {
        if self.shared.reauth.load(Ordering::Acquire) {
            return Err(Error::Auth(AuthError::Refresh));
        }
        if self.shared.cancelled.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        self.commands.send(command).map_err(|_| {
            if self.shared.reauth.load(Ordering::Acquire) {
                Error::Auth(AuthError::Refresh)
            } else {
                Error::Unavailable
            }
        })
    }
}

impl Shared {
    pub(super) fn on_change(&self, listener: ChangeListener) {
        self.waiters.lock().unwrap().push(listener);
    }

    fn notify_waiters(&self) {
        let mut waiters = self.waiters.lock().unwrap();
        waiters.retain(|listener| listener());
    }

    pub(super) fn update(&self, f: impl FnOnce(&mut State)) {
        let mut state = self.state.lock().unwrap();
        if !self.cancelled.load(Ordering::Acquire) {
            f(&mut state);
            if self.hud_open.load(Ordering::Acquire)
                && state.selection.is_none()
                && let Some(ts) = state
                    .tasks
                    .values()
                    .max_by_key(|task| (task.status.working(), task.updated_at, &task.ts))
                    .map(|task| task.ts.clone())
            {
                state.detail = state.details.get(&ts).cloned().map(Ok);
                state.selection = Some(ts);
            }
            state.version = state.version.wrapping_add(1);
            drop(state);
            self.notify_waiters();
            self.wake_views();
        }
    }

    fn wake_views(&self) {
        (self.wake)();
        if let Some(wake) = HUD_WAKE.get() {
            wake();
        }
    }

    fn viewed(&self) -> bool {
        self.pane.load(Ordering::Acquire) || self.hud_open.load(Ordering::Acquire)
    }

    fn interval(&self) -> Duration {
        if self.viewed() || has_active_tasks(&self.state.lock().unwrap()) {
            FAST
        } else {
            IDLE
        }
    }
}

fn has_active_tasks(state: &State) -> bool {
    state
        .tasks
        .values()
        .any(|task| task.status.active() || !task.active_tasks.is_empty())
        || state
            .detail
            .as_ref()
            .and_then(|res| res.as_ref().ok())
            .is_some_and(|detail| {
                !detail.active_tasks.is_empty() || !detail.task.active_tasks.is_empty()
            })
        || state
            .live_stream
            .as_ref()
            .is_some_and(|live| !live.active_tasks.is_empty())
}

fn selected_has_active_tasks(shared: &Shared) -> bool {
    let state = shared.state.lock().unwrap();
    let Some(ts) = state.selection.as_deref() else {
        return false;
    };
    state
        .tasks
        .get(ts)
        .is_some_and(|task| !task.active_tasks.is_empty())
        || state.details.get(ts).is_some_and(|detail| {
            !detail.active_tasks.is_empty() || !detail.task.active_tasks.is_empty()
        })
        || state
            .live_stream
            .as_ref()
            .is_some_and(|live| live.ts == ts && !live.active_tasks.is_empty())
}

impl Worker {
    #[cfg(test)]
    pub(super) fn start(
        auth: AuthClient,
        member: &str,
        pane: bool,
        wake: Wake,
    ) -> std::io::Result<Self> {
        Self::start_for_mode(auth, member, pane, false, wake)
    }

    pub(super) fn start_for_mode(
        auth: AuthClient,
        member: &str,
        pane: bool,
        tasks_mode: bool,
        wake: Wake,
    ) -> std::io::Result<Self> {
        Self::spawn_worker(
            auth,
            member,
            pane,
            tasks_mode,
            wake,
            Emitter::default_runtime(),
        )
    }

    fn spawn_worker(
        auth: AuthClient,
        member: &str,
        pane: bool,
        tasks_mode: bool,
        wake: Wake,
        telemetry: Emitter,
    ) -> std::io::Result<Self> {
        let origin = auth.origin().to_owned();
        let cache = DiskCache::new(auth.cache_dir(member));
        let auth = Arc::new(auth);
        let shared = Arc::new(Shared {
            auth: Arc::clone(&auth),
            member: member.to_owned(),
            tasks_mode,
            cancelled: AtomicBool::new(false),
            reauth: AtomicBool::new(false),
            pane: AtomicBool::new(pane),
            hud_open: AtomicBool::new(false),
            state: Mutex::default(),
            waiters: Mutex::default(),
            wake,
            cache,
        });
        let (commands, receiver) = mpsc::channel();
        let stream_commands = commands.clone();
        let worker_member = member.to_owned();
        let worker_shared = shared.clone();
        let thread = thread::Builder::new()
            .name("hex-slippy".into())
            .spawn(move || {
                let client = Client {
                    auth: &auth,
                    member: &worker_member,
                    cancel: &worker_shared.cancelled,
                    tasks_mode,
                };
                let cursor_path = auth.cursor_path(&worker_member);
                run(
                    &worker_shared,
                    &auth,
                    &client,
                    &cursor_path,
                    receiver,
                    &stream_commands,
                    &telemetry,
                );
                // Signed out, the lab off, or another account: nothing of
                // this member's stays behind. Quitting Hex keeps both.
                let _ = std::fs::remove_file(cursor_path);
                worker_shared.cache.clear();
            })?;
        Ok(Self {
            member: member.into(),
            origin,
            tasks_mode,
            handle: Handle { shared, commands },
            thread,
        })
    }
}

fn last_reply_ts(state: &State, ts: &str) -> Option<String> {
    state.replies.get(ts).cloned().or_else(|| {
        state
            .details
            .get(ts)
            .and_then(|d| last_assistant_ts(&d.messages))
    })
}

fn should_stop(shared: &Shared) -> bool {
    shared.cancelled.load(Ordering::Acquire) || shared.reauth.load(Ordering::Acquire)
}

fn drain_on_exit(shared: &Shared, pending: &mut VecDeque<Command>, commands: &Receiver<Command>) {
    let error = if shared.reauth.load(Ordering::Acquire) {
        Error::Auth(AuthError::Refresh)
    } else {
        Error::Unavailable
    };
    while let Ok(command) = commands.try_recv() {
        pending.push_back(command);
    }
    for command in pending.drain(..) {
        match command {
            Command::Submit(_, _, answer) | Command::Reply(_, _, _, answer) => {
                let _ = answer.send(Err(error));
            }
            _ => {}
        }
    }
}

fn run(
    shared: &Arc<Shared>,
    auth: &Arc<AuthClient>,
    client: &Client,
    path: &Path,
    commands: Receiver<Command>,
    stream_commands: &Sender<Command>,
    tel: &Emitter,
) {
    // Ask now, not at the first send: a two-second answer would otherwise
    // post before the permission prompt was answered.
    super::notify::authorize();
    tracing::info!(
        target: "hex::slippy",
        origin = client.auth.origin(),
        "Slippy worker started"
    );
    let mut prewarmed: HashSet<(String, u64)> = HashSet::new();
    let mut pending: VecDeque<Command> = VecDeque::new();
    let mut watcher = StreamWatcher::default();
    let mut state = SyncState {
        path,
        cursor: Cursor::load(path),
        tel: TelemetryTracker::new(tel),
    };
    poll(shared, client, &mut state);
    let mut reason = "stop";
    while !should_stop(shared) {
        sync_stream(shared, &mut watcher, auth, client.member, stream_commands);
        while let Ok(command) = commands.try_recv() {
            enqueue(&mut pending, command);
        }
        let command = match pending.pop_front() {
            Some(command) => command,
            None => {
                if let Some((ts, seq)) = next_prewarm(shared, &prewarmed) {
                    prewarmed.insert((ts.clone(), seq));
                    prewarm_one(shared, client, &ts, &commands, &mut pending);
                    continue;
                }
                match commands.recv_timeout(shared.interval()) {
                    Ok(Command::Stop) => {
                        reason = "stop";
                        break;
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        reason = "disconnected";
                        break;
                    }
                    Ok(command) => {
                        enqueue(&mut pending, command);
                        while let Ok(more) = commands.try_recv() {
                            enqueue(&mut pending, more);
                        }
                        match pending.pop_front() {
                            Some(next) => next,
                            None => continue,
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => Command::Poll,
                }
            }
        };
        if should_stop(shared) {
            pending.push_front(command);
            break;
        }
        match command {
            Command::Stop => {
                reason = "stop";
                break;
            }
            Command::Poll | Command::Refresh => {
                poll(shared, client, &mut state);
                let force =
                    matches!(command, Command::Refresh) || selected_has_active_tasks(shared);
                detail(shared, client, force);
            }
            Command::ViewerClosed => {}
            #[cfg(test)]
            Command::Barrier(done) => {
                let _ = done.send(());
            }
            Command::Select => detail(shared, client, false),
            Command::Preview => preview(shared, client),
            Command::Submit(prepare, enqueued_at, answer) => {
                let started = Instant::now();
                let mut sent = Vec::new();
                let mut origin_kind = None;
                let mut encode_ms_val = None;
                let mut continued_thread = false;
                let mut prev_reply_ts = None;
                let mut payload_bytes = 0;
                let result = prepare().and_then(|payload| {
                    let SubmitPayload {
                        origin,
                        text,
                        files,
                        thread_key,
                        encode_ms,
                    } = payload;
                    origin_kind = Some(origin);
                    encode_ms_val = encode_ms;
                    if shared.cancelled.load(Ordering::Acquire) {
                        return Err(Error::Unavailable);
                    }
                    let matched = thread_key.as_ref().and_then(|key| {
                        let mut state = shared.state.lock().unwrap();
                        let tasks = state.tasks.clone();
                        let ts = state
                            .recent_threads
                            .match_thread(key, &tasks, Instant::now())?;
                        Some((ts.clone(), last_reply_ts(&state, &ts)))
                    });
                    let task = if let Some((ts, prev)) = matched {
                        prev_reply_ts = prev;
                        match client.reply(&ts, &text, &files) {
                            Ok(replied) => {
                                continued_thread = true;
                                payload_bytes = replied.payload_bytes;
                                replied.task
                            }
                            Err(Error::Rejected(404 | 409)) => {
                                shared.state.lock().unwrap().recent_threads.remove(&ts);
                                prev_reply_ts = None;
                                let created = client.create(origin, &text, &files)?;
                                payload_bytes = created.payload_bytes;
                                created.task
                            }
                            Err(error) => return Err(error),
                        }
                    } else {
                        let created = client.create(origin, &text, &files)?;
                        payload_bytes = created.payload_bytes;
                        let task = created.task;
                        let optimistic_ts = if client.tasks_mode {
                            let now_micros = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_micros();
                            format!("{}.{:06}", now_micros / 1_000_000, now_micros % 1_000_000)
                        } else {
                            task.ts.clone()
                        };
                        shared.update(|s| {
                            seed_sent_message(
                                &mut s.details,
                                &mut s.detail,
                                s.selection.as_deref(),
                                &task,
                                optimistic_ts,
                                text.clone(),
                                !files.is_empty(),
                            );
                        });
                        task
                    };
                    if let Some(key) = thread_key.as_ref() {
                        shared.state.lock().unwrap().recent_threads.record(
                            key,
                            task.ts.clone(),
                            Instant::now(),
                        );
                    }
                    sent = files
                        .into_iter()
                        .filter(|f| f.mime_type.starts_with("image/"))
                        .map(|f| f.raw)
                        .collect();
                    Ok(task)
                });
                let ms = started.elapsed().as_millis() as u64;
                match &result {
                    Ok(task) => {
                        if let Some(o) = origin_kind {
                            state.tel.record_ack(
                                client.member,
                                SubmissionAck {
                                    flow: submit_flow(o),
                                    origin: Some(TelemetryOrigin::from(o)),
                                    ts: task.ts.clone(),
                                    encode_ms: encode_ms_val,
                                    enqueued_at,
                                    started,
                                    payload_bytes,
                                    prev_reply_ts,
                                },
                            );
                        }
                        let bytes: usize = sent.iter().map(Vec::len).sum();
                        tracing::info!(
                            target: "hex::slippy", origin = ?origin_kind, ts = %task.ts,
                            continued = continued_thread, images = sent.len(), bytes, ms,
                            "Slippy task submitted"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(
                            target: "hex::slippy", origin = ?origin_kind,
                            backend = client.auth.origin(), error = ?error, ms,
                            "Slippy task submit failed"
                        );
                    }
                }
                let ts = result.as_ref().ok().map(|task| task.ts.clone());
                finish(shared, result, answer);
                // What this Mac sent never downloads again.
                if let Some(ts) = ts {
                    for (index, bytes) in sent.iter().enumerate() {
                        shared.cache.stage(&ts, index, bytes);
                    }
                }
                if !should_stop(shared) {
                    poll(shared, client, &mut state);
                    if continued_thread {
                        detail(shared, client, false);
                    }
                }
            }
            Command::Reply(ts, text, enqueued_at, answer) => {
                let started = Instant::now();
                let prev = last_reply_ts(&shared.state.lock().unwrap(), &ts).or_else(|| {
                    shared
                        .cache
                        .detail(&ts)
                        .and_then(|d| last_assistant_ts(&d.messages))
                });
                let replied = client.reply(&ts, &text, &[]);
                if let Ok(r) = &replied {
                    shared.update(|s| {
                        seed_sent_message(
                            &mut s.details,
                            &mut s.detail,
                            s.selection.as_deref(),
                            &r.task,
                            r.message_ts.clone(),
                            text.clone(),
                            false,
                        );
                    });
                    state.tel.record_ack(
                        client.member,
                        SubmissionAck {
                            flow: Flow::Followup,
                            origin: Some(TelemetryOrigin::from(r.task.origin)),
                            ts: r.task.ts.clone(),
                            encode_ms: None,
                            enqueued_at,
                            started,
                            payload_bytes: r.payload_bytes,
                            prev_reply_ts: prev,
                        },
                    );
                }
                let result = replied.map(|reply| reply.task);
                let ms = started.elapsed().as_millis() as u64;
                match &result {
                    Ok(_) => {
                        tracing::info!(target: "hex::slippy", ts = %ts, ms, "Slippy reply sent")
                    }
                    Err(error) => {
                        tracing::warn!(target: "hex::slippy", ts = %ts, error = ?error, ms, "Slippy reply failed")
                    }
                }
                finish(shared, result, answer);
                if !should_stop(shared) {
                    poll(shared, client, &mut state);
                    detail(shared, client, false);
                }
            }
        }
    }
    watcher.stop();
    if shared.reauth.load(Ordering::Acquire) {
        reason = "needs_reauth";
    } else if shared.cancelled.load(Ordering::Acquire) {
        reason = "cancelled";
    }
    drain_on_exit(shared, &mut pending, &commands);
    tracing::info!(target: "hex::slippy", reason, "Slippy worker stopped");
}

fn sync_stream(
    shared: &Arc<Shared>,
    watcher: &mut StreamWatcher,
    auth: &Arc<AuthClient>,
    member: &str,
    commands: &Sender<Command>,
) {
    let (target, had_stream) = {
        let s = shared.state.lock().unwrap();
        let t = s
            .selection
            .as_ref()
            .filter(|ts| s.tasks.get(*ts).is_some_and(|t| t.status.active()))
            .cloned();
        (t, s.live_stream.is_some())
    };
    if target.is_none() && had_stream {
        shared.update(|s| {
            s.live_stream = None;
        });
    }
    let s_stop = Arc::clone(shared);
    let s_cb = Arc::clone(shared);
    let tx = commands.clone();
    watcher.sync(
        target.as_deref(),
        auth,
        member,
        shared.tasks_mode,
        move || should_stop(&s_stop),
        move |update| match update {
            StreamUpdate::Live(live) => s_cb.update(|s| {
                if let Some(task) = s.tasks.get_mut(&live.ts)
                    && task.active_tasks != live.active_tasks
                {
                    task.active_tasks = live.active_tasks.clone();
                }
                if let Some(entry) = s.details.get_mut(&live.ts)
                    && (entry.active_tasks != live.active_tasks
                        || entry.task.active_tasks != live.active_tasks)
                {
                    entry.task.active_tasks = live.active_tasks.clone();
                    entry.active_tasks = live.active_tasks.clone();
                    if s.selection.as_deref() == Some(live.ts.as_str()) {
                        s.detail = Some(Ok(entry.clone()));
                    }
                }
                s.live_stream = Some(live);
            }),
            StreamUpdate::Done {
                ts,
                status,
                message,
                active_tasks,
            } => {
                s_cb.update(|s| {
                    if s.live_stream.as_ref().is_some_and(|l| l.ts == ts) {
                        s.live_stream = None;
                    }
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
                let _ = tx.send(Command::Refresh);
            }
        },
    );
}

/// Keeps user actions (`Select`, `Preview`, `Submit`, `Reply`) ahead of
/// background `Poll`s and collapses redundant queued `Poll`/`Select` commands.
fn enqueue(pending: &mut VecDeque<Command>, command: Command) {
    match command {
        Command::Stop => pending.push_front(Command::Stop),
        Command::Submit(..) | Command::Reply(..) => {
            let pos = pending
                .iter()
                .position(|queued| {
                    !matches!(
                        queued,
                        Command::Stop | Command::Submit(..) | Command::Reply(..)
                    )
                })
                .unwrap_or(pending.len());
            pending.insert(pos, command);
        }
        Command::Poll => {
            if !pending
                .iter()
                .any(|queued| matches!(queued, Command::Poll | Command::Refresh))
            {
                pending.push_back(Command::Poll);
            }
        }
        Command::Select => {
            if pending
                .iter()
                .any(|queued| matches!(queued, Command::Select))
            {
                return;
            }
            let pos = pending
                .iter()
                .position(|queued| matches!(queued, Command::Poll))
                .unwrap_or(pending.len());
            pending.insert(pos, Command::Select);
        }
        Command::Preview => {
            let pos = pending
                .iter()
                .position(|queued| matches!(queued, Command::Poll))
                .unwrap_or(pending.len());
            pending.insert(pos, Command::Preview);
        }
        other => pending.push_back(other),
    }
}

fn finish(shared: &Shared, result: Result<Task, Error>, answer: Answer) {
    match &result {
        Ok(task) => shared.update(|state| upsert(state, task.clone())),
        Err(error) => report(shared, *error),
    }
    let _ = answer.send(result);
    shared.wake_views();
}

pub(super) fn report(shared: &Shared, error: Error) {
    let needs_reauth = matches!(error, Error::Auth(auth) if auth.requires_reauth());
    if needs_reauth {
        shared.reauth.store(true, Ordering::Release);
        deactivate();
    }
    let mut should_log = needs_reauth;
    shared.update(|state| {
        should_log |= state.error != Some(error);
        state.error = Some(error);
        state.needs_reauth |= needs_reauth;
    });
    if should_log {
        tracing::warn!(
            target: "hex::slippy",
            error = ?error,
            needs_reauth,
            "Slippy sync error"
        );
    }
}

/// Shows the selected thread: its kept detail while that is as new as the
/// list's task (unless `force`), else a fresh one. A transient failure
/// keeps the kept detail on screen.
fn detail(shared: &Shared, client: &Client, force: bool) {
    if !shared.viewed() {
        return;
    }
    let (ts, kept) = {
        let state = shared.state.lock().unwrap();
        let Some(ts) = state.selection.clone() else {
            return;
        };
        let kept = (!force).then(|| current(&state, &ts)).flatten();
        (ts, kept)
    };
    let loaded = match kept {
        Some(detail) => {
            let shown = matches!(
                &shared.state.lock().unwrap().detail,
                Some(Ok(shown)) if *shown == detail
            );
            if !shown {
                shared.update(|state| {
                    if state.selection.as_deref() == Some(&ts) {
                        state.detail = Some(Ok(detail.clone()));
                    }
                });
            }
            Some(detail)
        }
        None => {
            let started = Instant::now();
            let result = client.detail(&ts);
            tracing::info!(
                target: "hex::slippy",
                ts = %ts,
                ok = result.is_ok(),
                ms = started.elapsed().as_millis() as u64,
                "Slippy detail fetched"
            );
            if result == Err(Error::Auth(AuthError::Refresh)) {
                report(shared, Error::Auth(AuthError::Refresh));
            }
            let loaded = result.as_ref().ok().cloned();
            if let Some(detail) = &loaded {
                shared.cache.store_detail(detail);
            }
            shared.update(|state| {
                if let Ok(detail) = &result {
                    remember(state, detail.clone());
                    if let Some(task) = state.tasks.get_mut(&detail.task.ts)
                        && detail.task.seq >= task.seq
                    {
                        task.active_tasks = if !detail.active_tasks.is_empty() {
                            detail.active_tasks.clone()
                        } else {
                            detail.task.active_tasks.clone()
                        };
                    }
                }
                if state.selection.as_deref() != Some(&ts) {
                    return;
                }
                let keep = matches!(result, Err(error) if error != Error::Rejected(404))
                    && matches!(&state.detail, Some(Ok(shown)) if shown.task.ts == ts);
                if !keep {
                    state.detail = Some(result);
                }
            });
            loaded
        }
    };
    if let Some(detail) = loaded {
        thumbs(shared, client, &detail);
    }
}

/// The kept detail of `ts`, if no older than the list's task.
fn current(state: &State, ts: &str) -> Option<Detail> {
    let detail = state.details.get(ts)?;
    state
        .tasks
        .get(ts)
        .is_none_or(|task| detail.task.seq >= task.seq)
        .then(|| detail.clone())
}

/// Keeps `detail` unless an equally new one is kept, letting the
/// least recently updated thread go past [`MAX_DETAILS`].
pub(super) fn remember(state: &mut State, detail: Detail) {
    if state
        .details
        .get(&detail.task.ts)
        .is_some_and(|kept| kept.task.seq > detail.task.seq)
    {
        return;
    }
    state.details.insert(detail.task.ts.clone(), detail);
    while state.details.len() > MAX_DETAILS {
        let oldest = state
            .details
            .values()
            .filter(|kept| state.selection.as_deref() != Some(&kept.task.ts))
            .min_by_key(|kept| (kept.task.updated_at, kept.task.seq))
            .map(|kept| kept.task.ts.clone());
        match oldest {
            Some(ts) => state.details.remove(&ts),
            None => break,
        };
    }
}

pub(super) fn upsert(state: &mut State, task: Task) {
    if state
        .tasks
        .get(&task.ts)
        .is_none_or(|previous| task.seq >= previous.seq)
    {
        state.tasks.insert(task.ts.clone(), task);
    }
}

enum Cursor {
    Unseeded,
    Saved(Progress),
    Steady(Progress),
}

impl Cursor {
    fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path)
            .ok()
            .and_then(|value| value.trim().parse().ok())
        {
            Some(seq) => Self::Saved(Progress::new(seq)),
            None => Self::Unseeded,
        }
    }
}

#[derive(Clone, Copy)]
struct Progress {
    seq: u64,
    /// The finished task whose detail lagged the list, and how many polls.
    lagging: Option<(u64, u8)>,
}

impl Progress {
    fn new(seq: u64) -> Self {
        Self { seq, lagging: None }
    }

    /// Whether to wait another poll for `seq`'s detail to catch up.
    fn wait_for(&mut self, seq: u64) -> bool {
        let tries = match self.lagging {
            Some((lagging, tries)) if lagging == seq => tries.saturating_add(1),
            _ => 1,
        };
        self.lagging = Some((seq, tries));
        tries <= LAG_RETRIES
    }

    fn save(&mut self, path: &Path, seq: u64) -> Result<(), Error> {
        crate::durable::write_private_cached(path, seq.to_string().as_bytes())
            .map_err(|_| Error::Unavailable)?;
        self.seq = seq;
        Ok(())
    }
}

struct SyncState<'a> {
    path: &'a Path,
    cursor: Cursor,
    tel: TelemetryTracker<'a>,
}

fn poll(shared: &Shared, client: &Client, state: &mut SyncState<'_>) {
    if shared.cancelled.load(Ordering::Acquire) || shared.state.lock().unwrap().needs_reauth {
        return;
    }
    if let Err(error) = sync(shared, client, state) {
        report(shared, error);
    }
}

fn sync(shared: &Shared, client: &Client, state: &mut SyncState<'_>) -> Result<(), Error> {
    let SyncState { path, cursor, tel } = state;
    let progress = match cursor {
        Cursor::Unseeded => {
            let full = client.list(0, LIMIT)?;
            let mut progress = Progress::new(full.cursor);
            progress.save(path, full.cursor)?;
            load_history(shared, full.tasks);
            progress
        }
        Cursor::Saved(progress) => {
            let full = client.list(0, LIMIT)?;
            if progress.seq == full.cursor {
                load_history(shared, full.tasks);
            } else if progress.seq == 0 {
                delta(shared, client, path, progress, Some(full), tel)?;
            } else {
                delta(shared, client, path, progress, None, tel)?;
                // Leave changes deferred by delta out of the initial history.
                let seen = progress.seq;
                load_history(
                    shared,
                    full.tasks.into_iter().filter(|task| task.seq <= seen),
                );
            }
            *progress
        }
        Cursor::Steady(progress) => return delta(shared, client, path, progress, None, tel),
    };
    *cursor = Cursor::Steady(progress);
    Ok(())
}

fn load_history(shared: &Shared, tasks: impl IntoIterator<Item = Task>) {
    shared.update(|state| {
        for task in tasks {
            upsert(state, task);
        }
        state.error = None;
    });
}

fn delta(
    shared: &Shared,
    client: &Client,
    path: &Path,
    progress: &mut Progress,
    mut snapshot: Option<Listed>,
    tracker: &mut TelemetryTracker<'_>,
) -> Result<(), Error> {
    loop {
        let mut since = progress.seq;
        let mut page = match snapshot.take() {
            Some(page) => page,
            None => client.list(since, LIMIT)?,
        };
        if since == 0 && page.tasks.len() == usize::from(LIMIT) {
            // Since zero serves a capped snapshot. Sequence 1 can only be
            // the first queued task, so start the paginated scan after it.
            since = 1;
            let first_task = page.tasks.into_iter().find(|task| task.seq == since);
            page = client.list(since, LIMIT)?;
            if let Some(task) = first_task {
                shared.update(|state| upsert(state, task));
            }
        }
        let more = since > 0 && page.tasks.len() == usize::from(LIMIT) && page.cursor > since;
        page.tasks.sort_by_key(|task| task.seq);
        for task in page.tasks {
            let finished = task.seq > since && !task.status.active();
            if finished && settle(shared, client, progress, &task, tracker)? == Settled::Lagging {
                // Neither the task nor the cursor moves: the next poll
                // sees the same change again.
                return Ok(());
            }
            let seq = task.seq;
            shared.update(|state| upsert(state, task));
            if finished {
                progress.save(path, seq)?;
            }
        }
        if page.cursor > progress.seq {
            progress.save(path, page.cursor)?;
        }
        shared.update(|state| state.error = None);
        if !more {
            return Ok(());
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Settled {
    Handled,
    Lagging,
}

/// Notifies for a finished (or waiting) `task` the list returned with a
/// newer `seq`: when its status changed, or when Slippy answered again. A
/// change to the title alone (the server naming the thread) notifies
/// nothing.
fn settle(
    shared: &Shared,
    client: &Client,
    progress: &mut Progress,
    task: &Task,
    tracker: &mut TelemetryTracker<'_>,
) -> Result<Settled, Error> {
    let previous = shared.state.lock().unwrap().tasks.get(&task.ts).cloned();
    if previous
        .as_ref()
        .is_some_and(|previous| previous.seq >= task.seq)
    {
        return Ok(Settled::Handled);
    }
    let detail = match client.detail(&task.ts) {
        Ok(detail) => detail,
        Err(Error::Rejected(404)) => return Ok(Settled::Handled),
        Err(error) => return Err(error),
    };
    if shared.cancelled.load(Ordering::Acquire) {
        return Err(Error::Unavailable);
    }
    if detail.task.seq < task.seq && progress.wait_for(task.seq) {
        return Ok(Settled::Lagging);
    }
    if detail.task.seq > task.seq && detail.task.status != task.status {
        // Already moved on: that change's own seq notifies.
        return Ok(Settled::Handled);
    }
    let reply = detail
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant);
    let status_changed = previous
        .as_ref()
        .is_none_or(|previous| previous.status != task.status);
    shared.cache.store_detail(&detail);
    let local_thumbs = shared.cache.local_thumbs(&detail);
    let mut notify = status_changed;
    shared.update(|state| {
        remember(state, detail.clone());
        for (key, thumb) in local_thumbs {
            state.thumbs.insert(key, Some(thumb));
        }
        if let Some(reply) = reply {
            let answered = match state.replies.get(&task.ts) {
                Some(seen) => *seen != reply.ts,
                // Not checked since this sign-in: skip a title-only rename on an
                // already-loaded task; otherwise treat an unseen reply as new.
                None => previous
                    .as_ref()
                    .is_none_or(|previous| previous.title == task.title),
            };
            notify |= answered;
            state.replies.insert(task.ts.clone(), reply.ts.clone());
        }
        if !notify {
            return;
        }
        if state.selection.as_deref() != Some(&task.ts) || !shared.viewed() {
            state.unread.insert(task.ts.clone());
        }
    });
    let failed = task.status == Status::Failed;
    let r = reply.map(|m| m.ts.as_str());
    tracker.on_settle(client.member, &task.ts, r, failed);
    if notify {
        let body = reply
            .map(|message| message.text.chars().take(180).collect::<String>())
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| crate::desktop::i18n::tr(task.status.label()).into());
        tracing::info!(
            target: "hex::slippy",
            ts = %task.ts,
            seq = task.seq,
            status = task.status.label(),
            "posting Slippy notification"
        );
        super::notify::post(&task.ts, task.seq, "Slippy", &body);
    }
    progress.lagging = None;
    Ok(Settled::Handled)
}

#[cfg(test)]
impl Handle {
    pub(super) fn barrier(&self) {
        let (done, wait) = mpsc::channel();
        let _ = self.send(Command::Barrier(done));
        let _ = wait.recv();
    }
}

#[cfg(test)]
#[test]
fn enqueue_prioritizes_submit_and_reply_ahead_of_poll_and_refresh() {
    let (tx1, _rx1) = mpsc::channel();
    let (tx2, _rx2) = mpsc::channel();
    let mut pending = VecDeque::new();
    enqueue(&mut pending, Command::Poll);
    enqueue(&mut pending, Command::Refresh);
    enqueue(&mut pending, Command::Select);
    enqueue(
        &mut pending,
        Command::Submit(Box::new(|| Err(Error::Text)), Instant::now(), tx1),
    );
    enqueue(
        &mut pending,
        Command::Reply("ts".into(), "hi".into(), Instant::now(), tx2),
    );
    enqueue(&mut pending, Command::Stop);
    let kinds: Vec<&str> = pending
        .iter()
        .map(|cmd| match cmd {
            Command::Stop => "stop",
            Command::Submit(..) => "submit",
            Command::Reply(..) => "reply",
            Command::Select => "select",
            Command::Refresh => "refresh",
            Command::Poll => "poll",
            Command::Preview => "preview",
            Command::ViewerClosed => "closed",
            Command::Barrier(..) => "barrier",
        })
        .collect();
    assert_eq!(
        kinds,
        ["stop", "submit", "reply", "select", "poll", "refresh"]
    );
}

#[cfg(test)]
#[test]
fn has_active_tasks_tracks_background_activity_even_when_conversation_done() {
    use super::client::ActiveTaskStatusItem;

    let mut state = State::default();
    assert!(!has_active_tasks(&state));

    let ts = "1796000001.000001".to_owned();
    state.tasks.insert(
        ts.clone(),
        Task {
            ts: ts.clone(),
            origin: Origin::Dictation,
            title: "Main".into(),
            status: Status::Done,
            seq: 2,
            created_at: 1000,
            updated_at: 2000,
            active_tasks: vec![ActiveTaskStatusItem {
                task_id: "bg-1".into(),
                label: "Draft memo".into(),
                phase: Some("Gathering notes".into()),
                status: "running".into(),
                updated_at: 2000,
            }],
        },
    );
    assert!(has_active_tasks(&state));

    state.tasks.get_mut(&ts).unwrap().active_tasks.clear();
    assert!(!has_active_tasks(&state));

    state.detail = Some(Ok(Detail {
        task: state.tasks.get(&ts).unwrap().clone(),
        messages: Vec::new(),
        active_tasks: vec![ActiveTaskStatusItem {
            task_id: "bg-2".into(),
            label: "Sync CRM".into(),
            phase: None,
            status: "queued".into(),
            updated_at: 2100,
        }],
    }));
    assert!(has_active_tasks(&state));
}

#[cfg(test)]
impl Worker {
    pub(super) fn start_with_telemetry(
        auth: AuthClient,
        member: &str,
        pane: bool,
        wake: Wake,
        telemetry: Emitter,
    ) -> std::io::Result<Self> {
        Self::spawn_worker(auth, member, pane, false, wake, telemetry)
    }

    /// Stops the worker as sign-out does and waits for its thread.
    pub(super) fn stop_and_join(self) {
        self.handle.shared.cancelled.store(true, Ordering::Release);
        let _ = self.handle.commands.send(Command::Stop);
        self.thread.join().unwrap();
    }
}

#[cfg(test)]
pub(super) fn stopping() -> bool {
    let service = SERVICE.lock().unwrap();
    service.worker.is_some()
        || service
            .stopping
            .as_ref()
            .is_some_and(|done| matches!(done.try_recv(), Err(mpsc::TryRecvError::Empty)))
}
