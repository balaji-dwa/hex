//! Slippy's single, RAM-only take. Call begin only after the gesture has
//! committed and its indicator is visible. All points are global macOS
//! points (top-left origin), on the same clock as the audio owner.
mod audio;
mod probe;
mod session;
#[cfg(test)]
mod tests;
mod views;

use crate::audio::CaptureInstant;
pub(crate) use crate::slippy::AccountEpoch;
use crate::slippy::{self, Attachment, SubmitDestination, Task};
use scrawl_capture::visual::{Mode, Pin, motion::Event};
use std::collections::VecDeque;
use std::sync::{
    Arc, Condvar, Mutex, OnceLock, Weak,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SessionId(pub u64);

impl SessionId {
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

pub(crate) fn account_epoch() -> Option<AccountEpoch> {
    slippy::handle().ok()?.visual_epoch()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VisualEntry {
    Hold,
    Chat,
}

pub(crate) struct VisualStartSpec {
    pub id: SessionId,
    pub epoch: AccountEpoch,
    pub entry: VisualEntry,
    pub t0: CaptureInstant,
    pub display_id: u32,
    pub destination: SubmitDestination,
}

#[derive(Clone, Copy)]
pub(crate) struct TimedInput {
    pub at: CaptureInstant,
    pub point: [f32; 2],
    pub event: Event,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Status {
    Recording,
    Sealing,
    Grace,
    Paused,
    Sending,
    Failed,
    Done,
}

#[derive(Clone, Copy)]
pub(crate) struct VisualHudSnapshot {
    pub id: SessionId,
    pub mode: Mode,
    pub ready: bool,
    pub elapsed: Duration,
    pub remaining: Duration,
    pub level: f32,
    pub marks: usize,
    pub status: Status,
    pub private: bool,
    pub view_generation: u64,
}

pub(crate) enum VisualOutcome {
    Sent(String),
    SilentBoxesToComposer {
        text_context: String,
        attachments: Vec<Attachment>,
    },
    DroppedEmpty,
    PausedForReview {
        can_send: bool,
        speech: String,
    },
    Cancelled,
    // A capability for the retained pack. Bytes never escape the expiry timer.
    Failed {
        message: &'static str,
        retryable_payload: Option<SessionId>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartError {
    LabOff,
    AnnotateRecording,
    AudioUnavailable,
    PermissionDenied,
    Busy,
}

// Only deliberate marks consume pin IDs.
pub(crate) const MAX_MARKS: usize = 128;

pub(crate) enum Shape {
    Box([f32; 2], [f32; 2]),
    Point([f32; 2]),
    Ink(Vec<[f32; 2]>),
}
enum Input {
    Observe(TimedInput),
    Mark(Pin, CaptureInstant, CaptureInstant, Shape),
    Escalate(CaptureInstant),
}

#[derive(Default)]
struct InputQueue(Mutex<VecDeque<Input>>);
impl InputQueue {
    fn push(&self, input: Input) -> bool {
        let mut queue = self.0.lock().unwrap();
        if queue.len() == 256 {
            if matches!(input, Input::Observe(_)) {
                return false;
            }
            let Some(i) = queue.iter().position(|i| matches!(i, Input::Observe(_))) else {
                return false;
            };
            queue.remove(i);
        }
        queue.push_back(input);
        true
    }
    fn drain(&self, through: CaptureInstant) -> VecDeque<Input> {
        drain_through(&self.0, through, |input| match input {
            Input::Observe(sample) => sample.at,
            Input::Mark(_, _, end, _) | Input::Escalate(end) => *end,
        })
    }
}

pub(crate) fn drain_through<T>(
    queue: &Mutex<VecDeque<T>>,
    through: CaptureInstant,
    timestamp: impl Fn(&T) -> CaptureInstant,
) -> VecDeque<T> {
    let mut queue = queue.lock().unwrap();
    let (ready, future) = std::mem::take(&mut *queue)
        .into_iter()
        .partition(|event| timestamp(event) <= through);
    *queue = future;
    ready
}

#[derive(Clone)]
struct StopSignal {
    cutoff: CaptureInstant,
    wake: Duration,
    cancelled: Arc<AtomicBool>,
    undo: Option<Duration>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Action {
    Undo,
    Send,
    Retry,
    Discard,
}

static HUD_WAKER: OnceLock<Arc<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Installed once by the overlay host. Callbacks run outside capture locks.
pub(crate) fn set_hud_waker(wake: Arc<dyn Fn() + Send + Sync>) {
    let _ = HUD_WAKER.set(wake);
}

struct Shared {
    destination: Mutex<SubmitDestination>,
    stop: Mutex<Option<StopSignal>>,
    cancelled: Arc<AtomicBool>,
    hud: Mutex<VisualHudSnapshot>,
    released: Condvar,
    stopped: Condvar,
    acted: Condvar,
    stage: AtomicBool,
    action: Mutex<Option<Action>>,
    outcome: Mutex<Option<VisualOutcome>>,
}

impl Shared {
    fn new(spec: &VisualStartSpec) -> Self {
        let mode = match spec.entry {
            VisualEntry::Hold => Mode::Hold,
            VisualEntry::Chat => Mode::Walk,
        };
        Self {
            destination: Mutex::new(spec.destination.clone()),
            stop: Mutex::default(),
            cancelled: Arc::default(),
            released: Default::default(),
            stopped: Default::default(),
            acted: Default::default(),
            hud: Mutex::new(VisualHudSnapshot {
                id: spec.id,
                mode,
                ready: spec.entry == VisualEntry::Chat,
                elapsed: Duration::ZERO,
                remaining: limit(mode),
                level: 0.,
                marks: 0,
                status: Status::Recording,
                private: false,
                view_generation: 0,
            }),
            stage: AtomicBool::new(false),
            action: Mutex::default(),
            outcome: Mutex::default(),
        }
    }

    fn transition(&self, status: Status, update: impl FnOnce(&mut VisualHudSnapshot)) {
        let changed = {
            let mut hud = self.hud.lock().unwrap();
            update(&mut hud);
            std::mem::replace(&mut hud.status, status) != status
        };
        if changed {
            self.released.notify_all();
            if let Some(wake) = HUD_WAKER.get() {
                wake();
            }
        }
    }

    fn wait_for_stop(&self, tick: Duration) {
        drop(
            self.stopped
                .wait_timeout_while(self.stop.lock().unwrap(), tick, |s| s.is_none())
                .unwrap(),
        );
    }

    fn stop(&self, cutoff: CaptureInstant, cancel: bool, undo: Option<Duration>) {
        let mut slot = self.stop.lock().unwrap();
        if cancel {
            self.cancelled.store(true, Ordering::Release);
            if slot.is_some() {
                *self.action.lock().unwrap() = Some(Action::Discard);
            }
        }
        slot.get_or_insert_with(|| StopSignal {
            cutoff,
            wake: Duration::ZERO,
            cancelled: self.cancelled.clone(),
            undo,
        });
        drop(slot);
        self.stopped.notify_one();
        self.acted.notify_one();
    }

    fn retire(&self) -> Result<(), StartError> {
        let status = self.hud.lock().unwrap().status;
        if !self.cancelled.load(Ordering::Acquire)
            && !matches!(
                status,
                Status::Grace | Status::Paused | Status::Failed | Status::Done
            )
        {
            return Err(StartError::Busy);
        }
        self.discard();
        // Recording owns the lease until freeze completes. A cancelled
        // worker may still be inside a synchronous SCK call.
        let (hud, _) = self
            .released
            .wait_timeout_while(
                self.hud.lock().unwrap(),
                Duration::from_millis(300),
                |hud| hud.status == Status::Recording,
            )
            .unwrap();
        if hud.status == Status::Recording {
            return Err(StartError::Busy);
        }
        Ok(())
    }

    fn discard(&self) {
        self.stop(CaptureInstant::now(), true, None);
        *self.action.lock().unwrap() = Some(Action::Discard);
        self.acted.notify_one();
        self.outcome.lock().unwrap().take();
    }
}

fn limit(mode: Mode) -> Duration {
    Duration::from_secs(if mode == Mode::Hold { 30 } else { 120 })
}

pub(crate) struct VisualHandle {
    shared: Arc<Shared>,
    inputs: Arc<InputQueue>,
    epoch: AccountEpoch,
}

impl VisualHandle {
    pub fn retarget(&self, destination: SubmitDestination) {
        let mut target = self.shared.destination.lock().unwrap();
        if matches!(
            self.snapshot().status,
            Status::Recording | Status::Paused | Status::Grace
        ) {
            *target = destination;
        }
    }
    fn enqueue(&self, input: Input) -> bool {
        self.shared.stop.lock().unwrap().is_none()
            && self.snapshot().status == Status::Recording
            && self.inputs.push(input)
    }

    /// Deliberate marks and escalation evict motion first under pressure.
    pub fn observe(&self, input: TimedInput) -> bool {
        self.enqueue(Input::Observe(input))
    }

    pub fn commit_mark(
        &self,
        pin: Pin,
        start: CaptureInstant,
        end: CaptureInstant,
        shape: Shape,
    ) -> bool {
        (1..=MAX_MARKS).contains(&usize::from(pin.0))
            && !matches!(&shape, Shape::Ink(points) if points.is_empty() || points.len() > 8192)
            && self.enqueue(Input::Mark(pin, start, end, shape))
    }

    pub fn escalate(&self, at: CaptureInstant) -> bool {
        self.enqueue(Input::Escalate(at))
    }

    /// Walk calls this only on explicit Send. Chord-up after escalation is
    /// owned by the gesture reducer and never calls this method.
    pub fn stop_and_send(&self, at: CaptureInstant) {
        self.shared.stop(at, false, None);
    }
    pub fn cancel(&self, at: CaptureInstant, undo_window: Option<Duration>) {
        self.shared.stop(at, true, undo_window);
    }
    pub fn confirm_paused_send(&self) {
        self.act(Status::Paused, Action::Send);
    }
    pub fn discard_paused(&self) {
        self.shared.discard();
    }
    pub fn undo(&self) {
        self.act(Status::Grace, Action::Undo);
    }
    pub fn retry(&self) {
        self.act(Status::Failed, Action::Retry);
    }
    fn act(&self, status: Status, action: Action) {
        if self.snapshot().status == status {
            self.shared.action.lock().unwrap().get_or_insert(action);
            self.shared.acted.notify_one();
        }
    }
    pub fn snapshot(&self) -> VisualHudSnapshot {
        *self.shared.hud.lock().unwrap()
    }
    pub fn take_outcome(&self) -> Option<VisualOutcome> {
        let result = self.shared.outcome.lock().unwrap().take()?;
        Some(if account_epoch() == Some(self.epoch) {
            result
        } else {
            VisualOutcome::Cancelled
        })
    }
}

impl Drop for VisualHandle {
    fn drop(&mut self) {
        self.shared.discard();
    }
}

fn permissions() -> bool {
    use crate::desktop::onboarding::{PermissionState, microphone_state};
    use scrawl_capture::capture::screen_capture_usable;
    screen_capture_usable(true) && microphone_state() == PermissionState::Ready
}

static CURRENT: Mutex<Weak<Shared>> = Mutex::new(Weak::new());

pub(crate) fn begin(spec: VisualStartSpec) -> Result<VisualHandle, StartError> {
    try_begin(spec).inspect_err(|reason| {
        tracing::warn!(target: "hex::slippy", ?reason, "Cannot begin visual capture");
    })
}

fn try_begin(spec: VisualStartSpec) -> Result<VisualHandle, StartError> {
    if !crate::labs::slippy_visual_capture_enabled() {
        return Err(StartError::LabOff);
    }
    if super::snapshot().recording.is_some() {
        return Err(StartError::AnnotateRecording);
    }
    if account_epoch() != Some(spec.epoch)
        || matches!(spec.destination, SubmitDestination::Recent(_))
    {
        return Err(StartError::Busy);
    }
    if !permissions() {
        return Err(StartError::PermissionDenied);
    }
    let shared = Arc::new(Shared::new(&spec));
    {
        let mut current = CURRENT.lock().unwrap();
        if let Some(prev) = current.upgrade() {
            prev.retire()?;
        }
        *current = Arc::downgrade(&shared);
    }
    let inputs = Arc::<InputQueue>::default();
    let epoch = spec.epoch;
    session::start(spec, shared.clone(), inputs.clone())?;
    Ok(VisualHandle {
        shared,
        inputs,
        epoch,
    })
}
