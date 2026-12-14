//! Rune owns the draft. The worker retains any frozen take until retry or expiry.
use super::*;
use crate::capture_host::visual::{
    self, SessionId, StartError, Status, VisualEntry, VisualHandle, VisualOutcome, VisualStartSpec,
};
use crate::slippy::{AccountEpoch, Attachment, Origin, SubmitDestination, SubmitPayload};
use scrawl_capture::visual::{Pin, motion::Event};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(in crate::rune_ui::labs::slippy) enum Shape {
    Box([f32; 2], [f32; 2]),
    Ink(Vec<[f32; 2]>),
}

pub(in crate::rune_ui::labs::slippy) struct Mark {
    pub pin: Pin,
    pub shape: Shape,
    pub at: CaptureInstant,
    pub generation: u64,
}

impl Mark {
    pub fn point(a: [f32; 2], b: [f32; 2]) -> bool {
        (b[0] - a[0]).hypot(b[1] - a[1]) < 4.
    }
}

pub(in crate::rune_ui::labs::slippy) struct Context {
    text: String,
    attachments: Vec<Attachment>,
    // Replacing the attachments creates a new Context. Within this one
    // only the note can change between attempts.
    last_send: Option<(String, String)>,
    cancelled: Arc<AtomicBool>,
}

impl Context {
    fn new(text: String, attachments: Vec<Attachment>) -> Self {
        Self {
            text,
            attachments,
            last_send: None,
            cancelled: Arc::default(),
        }
    }

    fn payload(&mut self, note: &str) -> Result<SubmitPayload, Error> {
        let text = format!("{}\n\n{}", note.trim(), self.text);
        if note.trim().is_empty() || text.encode_utf16().count() > 12_000 {
            return Err(Error::Text);
        }
        if self.attachments.is_empty() {
            return Err(Error::Image);
        }
        let key = match &self.last_send {
            Some((previous, key)) if previous == &text => key.clone(),
            _ => {
                let key = slippy::idempotency_key()?;
                self.last_send = Some((text.clone(), key.clone()));
                key
            }
        };
        Ok(SubmitPayload {
            origin: Origin::Annotate,
            destination: SubmitDestination::Primary,
            text,
            files: self.attachments.clone(),
            idempotency_key: Some(key),
            encode_ms: None,
        })
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
pub(in crate::rune_ui::labs::slippy) enum Control {
    Show,
    Cancel,
    Send,
    Undo,
    Retry,
    Discard,
    Keep,
    Confirm,
    Remove,
    Open,
}

#[derive(Default)]
pub(in crate::rune_ui::labs::slippy) struct Capture {
    pub enabled: bool,
    pub phase: InputPhase,
    pub job: SettledJob,
    pub display: Option<hud_insets::DisplayMetrics>,
    pub ribbon: std::cell::Cell<Option<[f32; 4]>>,
    pub elapsed: Duration,
    pub remaining: Duration,
    pub level: f32,
    pub marks: Vec<Mark>,
    pub active: Option<Mark>,
    pub view: u64,
    pub private: bool,
    pub confirm: bool,
    pub can_send: bool,
    pub detail: String,
    pub hint: Option<(&'static str, Instant)>,
    pub staged: Option<Context>,
    id: Option<SessionId>,
    epoch: Option<AccountEpoch>,
    generation: u64,
    handle: Option<VisualHandle>,
}

impl Capture {
    fn valid_for(&self, epoch: Option<AccountEpoch>, generation: u64) -> bool {
        self.epoch.is_some() && self.epoch == epoch && self.generation == generation
    }

    fn valid(&self) -> bool {
        input::enabled()
            && self.valid_for(
                visual::account_epoch(),
                crate::dictation::audio::visual::generation(),
            )
    }

    pub(super) fn submit_note(
        &mut self,
        note: &str,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        let handle = slippy::handle()?;
        if !self.valid() || self.epoch != handle.visual_epoch() {
            return Err(Error::Unavailable);
        }
        let context = self.staged.as_mut().ok_or(Error::Unavailable)?;
        handle.submit_prepared(context.payload(note)?, context.cancelled.clone())
    }

    fn global(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [ox, oy, ..] = self.display.map_or([0.; 4], |d| d.frame);
        [x + ox as f32, y + oy as f32]
    }

    fn commit(&mut self, at: CaptureInstant) {
        let Some(mark) = self.active.take() else {
            return;
        };
        if let Some(handle) = &self.handle {
            let shape = match &mark.shape {
                Shape::Box(a, b) if Mark::point(*a, *b) => visual::Shape::Point(self.global(*a)),
                Shape::Box(a, b) => visual::Shape::Box(self.global(*a), self.global(*b)),
                Shape::Ink(path) => {
                    visual::Shape::Ink(path.iter().map(|&p| self.global(p)).collect())
                }
            };
            if !handle.commit_mark(mark.pin, mark.at.min(at), at, shape) {
                return;
            }
        }
        self.marks.push(mark);
    }

    pub fn drag(&mut self, drag: &rune::Drag) {
        if self.phase != InputPhase::Hold || self.marks.len() >= visual::MAX_MARKS {
            return;
        }
        let at = CaptureInstant::now();
        let point = [
            drag.x.clamp(0., (drag.w - 1.).max(0.)),
            drag.y.clamp(0., (drag.h - 1.).max(0.)),
        ];
        if drag.phase == rune::Phase::Down {
            self.active = Some(Mark {
                pin: Pin(self.marks.len() as u16 + 1),
                shape: Shape::Box(point, point),
                at,
                generation: self.view,
            });
        }
        if let Some(Mark {
            shape: Shape::Box(_, b),
            ..
        }) = &mut self.active
        {
            *b = point;
        }
        if drag.phase == rune::Phase::Up {
            if drag.cancelled() {
                self.active = None;
            } else {
                self.commit(at);
            }
        }
    }

    fn drain(&mut self, through: CaptureInstant) {
        if self.handle.is_none() {
            return;
        }
        let Some(display) = self.display else {
            return;
        };
        let [x, y, w, h] = display.frame.map(|p| p as f32);
        for mut sample in input::samples(through) {
            let point = [sample.point[0] - x, sample.point[1] - y];
            let on_bar = self.ribbon.get().is_some_and(|[x, y, w, h]| {
                (x..x + w).contains(&point[0]) && (y..y + h).contains(&point[1])
            });
            if on_bar || !(0.0..w).contains(&point[0]) || !(0.0..h).contains(&point[1]) {
                continue;
            }
            if self.phase == InputPhase::Walk(InkState::Down)
                && matches!(sample.event, Event::Move | Event::Drag)
            {
                if self.marks.len() >= visual::MAX_MARKS {
                    continue;
                }
                let mark = self.active.get_or_insert_with(|| Mark {
                    pin: Pin(self.marks.len() as u16 + 1),
                    shape: Shape::Ink(Vec::new()),
                    at: sample.at,
                    generation: self.view,
                });
                if let Shape::Ink(path) = &mut mark.shape
                    && path.len() < 8192
                {
                    path.push(point);
                }
                sample.event = Event::Draw;
            } else if self.phase.shield() && matches!(sample.event, Event::Click | Event::Scroll) {
                continue;
            }
            // The key or click that lifts ink can already be queued by
            // the time Rune applies the phase change.
            if self.phase == InputPhase::Walk(InkState::Down)
                && matches!(sample.event, Event::Typing | Event::Click)
            {
                self.commit(sample.at);
                self.phase = InputPhase::Walk(InkState::UntilShiftUp);
            }
            if let Some(handle) = &self.handle {
                handle.observe(sample);
            }
        }
    }
}

impl SlippyHud {
    pub(super) fn apply_action(&mut self, action: HudAction, tx: &mut Tx) -> bool {
        match action {
            HudAction::Begin(phase) => self.begin_capture(phase, tx),
            HudAction::Change(phase, at) => {
                if !self.capture.phase.live() {
                    return false;
                }
                self.capture.drain(at);
                self.capture.commit(at);
                if phase == InputPhase::Unlocking
                    && let Some(h) = &self.capture.handle
                {
                    h.escalate(at);
                }
                self.capture.phase = phase;
                if self.capture.handle.is_some() {
                    input::listen(Some(phase));
                }
                tx.wake_after(Duration::ZERO);
            }
            HudAction::Stop { at, cancel } => {
                self.capture.drain(at);
                input::listen(None);
                self.capture.commit(at);
                self.capture.phase = InputPhase::Idle;
                self.capture.job = SettledJob::Sealing;
                if let Some(h) = &self.capture.handle {
                    if cancel {
                        h.cancel(at, Some(Duration::from_secs(3)));
                    } else {
                        h.stop_and_send(at);
                    }
                } else {
                    self.finish_capture(None, tx);
                }
            }
            HudAction::Revoke => self.finish_capture(None, tx),
            _ => {
                self.present(gesture(|m| m.mode()), tx);
            }
        }
        true
    }

    fn begin_capture(&mut self, phase: InputPhase, tx: &mut Tx) {
        if !input::enabled() || !gesture(|m| m.phase.live()) {
            self.finish_capture(None, tx);
            return;
        }
        let id = SessionId::next();
        self.capture = Capture {
            id: Some(id),
            phase,
            enabled: true,
            epoch: visual::account_epoch(),
            generation: crate::dictation::audio::visual::generation(),
            display: hud_insets::display_for_pointer(),
            ..Default::default()
        };
        self.present(HudMode::Capture, tx);
        let Some(overlay) = OVERLAY.get() else {
            return;
        };
        if let Some(display) = self.capture.display {
            overlay.set_display(DisplayTarget::Native(rune::NativeDisplayId::MacOS(
                display.id,
            )));
        }
        overlay.after_presented(move |hud, outcome, tx| {
            if hud.capture.id != Some(id) {
                return;
            }
            let phase = gesture(|m| m.phase);
            let ready = outcome.is_presented()
                && hud.capture.valid()
                && phase.live()
                && (phase != InputPhase::Hold
                    || (gesture(|m| m.clean_arm())
                        && objc2_app_kit::NSEvent::pressedMouseButtons() == 0));
            if !ready {
                hud.finish_capture(None, tx);
                return;
            }
            let (Some(display), Some(epoch)) = (hud.capture.display, hud.capture.epoch) else {
                hud.finish_capture(Some("Capture unavailable"), tx);
                return;
            };
            let spec = VisualStartSpec {
                id,
                epoch,
                display_id: display.id,
                t0: CaptureInstant::now(),
                entry: if phase == InputPhase::Hold {
                    VisualEntry::Hold
                } else {
                    VisualEntry::Chat
                },
                destination: SubmitDestination::Primary,
            };
            match visual::begin(spec) {
                Ok(handle) => {
                    input::set_display(display.frame);
                    hud.capture.handle = Some(handle);
                    input::listen(Some(phase));
                    tx.wake_after(Duration::ZERO);
                }
                Err(e) => hud.finish_capture(
                    Some(match e {
                        StartError::AnnotateRecording => "Annotate is recording",
                        StartError::PermissionDenied => "Permissions needed",
                        _ => "Capture unavailable",
                    }),
                    tx,
                ),
            }
        });
    }

    fn finish_capture(&mut self, hint: Option<&'static str>, tx: &mut Tx) {
        input::listen(None);
        self.capture = Capture {
            enabled: input::enabled(),
            ..Default::default()
        };
        self.capture.hint = hint.map(|s| (s, Instant::now() + Duration::from_millis(1200)));
        let mode = gesture(|m| {
            m.settle(SettledJob::None);
            m.mode()
        });
        if hint.is_some() && mode == HudMode::Hidden {
            self.present(HudMode::Capture, tx);
            tx.wake_after(Duration::from_millis(1200));
        } else {
            self.present(mode, tx);
        }
    }

    pub(super) fn remove_context(&mut self) {
        self.capture = Capture {
            enabled: self.capture.enabled,
            ..Default::default()
        };
        if !self.fixture {
            gesture(|m| m.settle(SettledJob::None));
        }
    }

    pub(in crate::rune_ui::labs::slippy) fn control(&mut self, control: Control, tx: &mut Tx) {
        if matches!(control, Control::Remove) && !self.sending() {
            self.remove_context();
            return;
        }
        if matches!(control, Control::Open) {
            self.open(tx);
            return;
        }
        if self.fixture {
            match control {
                Control::Show => {
                    self.mode = HudMode::Capture;
                    self.capture.phase = InputPhase::Walk(InkState::Off);
                }
                Control::Cancel => {
                    self.mode = HudMode::Hidden;
                    self.capture.phase = InputPhase::Idle;
                }
                Control::Undo => {
                    self.capture.job = SettledJob::Paused;
                    self.capture.can_send = true;
                }
                _ => {}
            }
            return;
        }
        if matches!(control, Control::Show) {
            if let Some(action) = gesture(|m| {
                m.capture_enabled = input::enabled();
                m.walkthrough()
            }) {
                self.apply_action(action, tx);
            }
            return;
        }
        if !self.capture.valid() {
            self.finish_capture(None, tx);
            return;
        }
        if self.capture.phase.live() && matches!(control, Control::Cancel | Control::Send) {
            if let Some(action) =
                gesture(|m| m.stop(CaptureInstant::now(), matches!(control, Control::Cancel)))
            {
                self.apply_action(action, tx);
            }
            return;
        }
        let Some(h) = self.capture.handle.as_ref() else {
            return;
        };
        match control {
            Control::Send if self.capture.can_send => h.confirm_paused_send(),
            Control::Undo => h.undo(),
            Control::Retry => h.retry(),
            Control::Keep => self.capture.confirm = false,
            Control::Discard => self.capture.confirm = true,
            Control::Confirm => {
                h.discard_paused();
                self.finish_capture(None, tx);
            }
            _ => {}
        }
    }

    pub(super) fn poll_capture(&mut self, tx: &mut Tx) -> bool {
        let enabled = input::enabled();
        let changed = self.capture.enabled != enabled;
        self.capture.enabled = enabled;
        if let Some((_, until)) = self.capture.hint {
            if !enabled || Instant::now() >= until {
                self.finish_capture(None, tx);
                return true;
            }
            tx.wake_after(until.saturating_duration_since(Instant::now()));
        }
        if self.capture.id.is_none() {
            return changed;
        }
        if !self.capture.valid() {
            self.finish_capture(None, tx);
            return true;
        }
        if self.capture.phase == InputPhase::Unlocking
            && let Some(action) = gesture(|m| m.tick(CaptureInstant::now()))
        {
            self.apply_action(action, tx);
        }
        tx.wake_after(if self.capture.staged.is_some() {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(50)
        });
        let Some(handle) = self.capture.handle.as_ref() else {
            return changed;
        };
        if self.capture.display.is_some_and(|display| {
            hud_insets::display_by_id(display.id)
                .is_none_or(|d| d.id != display.id || d.frame != display.frame)
        }) {
            self.finish_capture(None, tx);
            return true;
        }
        let snap = handle.snapshot();
        let outcome = handle.take_outcome();
        self.capture.elapsed = snap.elapsed;
        self.capture.remaining = snap.remaining;
        self.capture.level = snap.level;
        self.capture.view = snap.view_generation;
        self.capture.private = snap.private;
        if snap.status == Status::Recording && self.capture.phase.live() {
            self.capture.drain(CaptureInstant::now());
        } else if snap.status != Status::Recording {
            input::listen(None);
            self.capture.phase = InputPhase::Idle;
            let job = match snap.status {
                Status::Grace => SettledJob::Grace,
                Status::Paused => SettledJob::Paused,
                Status::Sending => SettledJob::InFlight,
                Status::Failed => SettledJob::Failed,
                _ => SettledJob::Sealing,
            };
            self.capture.job = job;
            gesture(|m| m.settle(job));
        }
        if let Some(outcome) = outcome {
            match outcome {
                VisualOutcome::SilentBoxesToComposer {
                    text_context,
                    attachments,
                } => {
                    input::listen(None);
                    self.capture.handle = None;
                    self.capture.marks.clear();
                    self.capture.job = SettledJob::Ready;
                    self.capture.staged = Some(Context::new(text_context, attachments));
                    gesture(|m| {
                        m.settle(SettledJob::Ready);
                        m.promote();
                    });
                    self.present(HudMode::Interactive, tx);
                }
                VisualOutcome::PausedForReview { can_send, speech } => {
                    self.capture.can_send = can_send;
                    self.capture.detail = speech;
                }
                VisualOutcome::Failed {
                    message,
                    retryable_payload: Some(_),
                } => self.capture.detail = message.into(),
                VisualOutcome::Failed { message, .. } => self.finish_capture(Some(message), tx),
                VisualOutcome::Sent => self.finish_capture(Some("Sent to Slippy"), tx),
                VisualOutcome::Cancelled | VisualOutcome::DroppedEmpty => {
                    self.finish_capture(None, tx)
                }
            }
        }
        true
    }
}

#[cfg(test)]
#[path = "hud_capture_tests.rs"]
mod tests;
