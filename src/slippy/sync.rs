use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

mod active;
mod threads;
pub(crate) use threads::{DEFAULT_TS, Target};
mod media;
mod polling;
mod submission;
use polling::{current, enqueue, run};
pub(super) use polling::{remember, upsert};
pub(crate) use submission::{Receipt, SubmitDestination, SubmitPayload};

use active::{has_active_tasks, selected_has_active_tasks};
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
    writes: submission::Queue,
}

pub(super) type ChangeListener = Box<dyn Fn() -> bool + Send>;

/// Each replacement worker gets a fresh identity, even for the same member.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AccountEpoch(pub(crate) u64);

impl Handle {
    pub(crate) fn visual_epoch(&self) -> Option<AccountEpoch> {
        (self.shared.tasks_mode && !self.shared.cancelled.load(Ordering::Acquire))
            .then_some(self.shared.epoch)
    }
}

pub(super) struct Shared {
    epoch: AccountEpoch,
    telemetry: Mutex<TelemetryTracker>,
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
    target: Target,
    selection_generation: u64,
    threads_capable: bool,
    progress: threads::Progress,
    stream_cancel: Option<Arc<AtomicBool>>,
    version: u64,
    visual_writes: u64,
    /// The first locally acknowledged write can precede the initial GET.
    first_write_seq: Option<u64>,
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
    pub target: Target,
    pub selection_generation: u64,
    pub threads_capable: bool,
    pub version: u64,
    /// The HUD can see the acknowledged write before the capture worker sees its reply.
    pub visual_writes: u64,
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
    Persist,
    Patch(String, u64, super::client::Patch),
    Preview,
    AfterWrite {
        refresh_detail: bool,
    },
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

    pub(crate) fn snapshot(&self) -> Snapshot {
        let state = self.shared.state.lock().unwrap();
        let mut tasks: Vec<_> = state.tasks.values().cloned().collect();
        tasks.sort_by(|a, b| (&b.updated_at, &b.ts).cmp(&(&a.updated_at, &a.ts)));
        Snapshot {
            target: state.target.clone(),
            selection_generation: state.selection_generation,
            threads_capable: state.threads_capable,
            version: state.version,
            visual_writes: state.visual_writes,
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
            if !self.shared.tasks_mode {
                state.unread.remove(&ts);
            }
            if let Some(detail) = &cached {
                remember(state, detail.clone());
            }
            for (key, thumb) in local_thumbs {
                state.thumbs.insert(key, Some(thumb));
            }
            let same = state.selection.as_deref() == Some(&ts);
            if !same {
                state.switch(Target::server(&ts), Some(ts.clone()));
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
                && !state.threads_capable
                && state.selection.is_none()
                && let Some(ts) = state
                    .tasks
                    .values()
                    .max_by_key(|task| (task.status.working(), task.updated_at, &task.ts))
                    .map(|task| task.ts.clone())
            {
                state.switch(Target::server(&ts), Some(ts));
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
        use std::sync::atomic::AtomicU64;
        static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);
        let shared = Arc::new(Shared {
            epoch: AccountEpoch(NEXT_EPOCH.fetch_add(1, Ordering::Relaxed)),
            auth: Arc::clone(&auth),
            telemetry: Mutex::new(TelemetryTracker::new(telemetry)),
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
        let (writes, writer) = submission::start(shared.clone(), commands.clone())?;
        let shutdown = writes.clone();
        let stream_commands = commands.clone();
        let worker_member = member.to_owned();
        let worker_shared = shared.clone();
        let thread = thread::Builder::new()
            .name("hex-slippy".into())
            .spawn(move || {
                let client = Client::reader(&worker_shared);
                let cursor_path = auth.cursor_path(&worker_member);
                run(
                    &worker_shared,
                    &auth,
                    &client,
                    &cursor_path,
                    receiver,
                    &stream_commands,
                );
                shutdown.close();
                let _ = writer.join();
                // Signed out, the lab off, or another account: nothing of
                // this member's stays behind. Quitting Hex keeps both.
                let _ = std::fs::remove_file(threads::path(&cursor_path));
                let _ = std::fs::remove_file(cursor_path);
                worker_shared.cache.clear();
            })?;
        Ok(Self {
            member: member.into(),
            origin,
            tasks_mode,
            handle: Handle {
                shared,
                commands,
                writes,
            },
            thread,
        })
    }
}

fn should_stop(shared: &Shared) -> bool {
    shared.cancelled.load(Ordering::Acquire) || shared.reauth.load(Ordering::Acquire)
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

#[cfg(test)]
impl Handle {
    pub(super) fn barrier(&self) {
        let (done, wait) = mpsc::channel();
        let _ = self.send(Command::Barrier(done));
        let _ = wait.recv();
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enqueue_prioritizes_selection_ahead_of_background_polls() {
        let mut pending = VecDeque::new();
        enqueue(&mut pending, Command::Poll);
        enqueue(&mut pending, Command::Refresh);
        enqueue(&mut pending, Command::Select);
        enqueue(&mut pending, Command::Stop);
        assert!(matches!(
            pending.make_contiguous(),
            [
                Command::Stop,
                Command::Select,
                Command::Poll,
                Command::Refresh
            ]
        ));
    }

    #[test]
    fn has_active_tasks_tracks_background_activity_even_when_conversation_done() {
        use super::super::client::ActiveTaskStatusItem;

        let mut state = State::default();
        assert!(!has_active_tasks(&state));

        let ts = "1796000001.000001".to_owned();
        state.tasks.insert(
            ts.clone(),
            Task {
                change_seq: 0,
                meta_version: 0,
                archived: false,
                attention_seq: None,
                latest_assistant_seq: None,
                title_source: None,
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
}
