//! Rune owns the draft. The worker retains any frozen take until retry or expiry.
use super::*;
use crate::capture_host::visual::{
    self, SessionId, StartError, Status, VisualEntry, VisualHandle, VisualOutcome, VisualStartSpec,
};
use crate::desktop::i18n::{tr, tr_fill};
use crate::slippy::{AccountEpoch, Attachment, Origin, SubmitDestination, SubmitPayload};
use scrawl_capture::visual::{Pin, motion::Event};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[path = "visual_ink.rs"]
mod visual_ink;
use visual_ink::VisualInk;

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
    Cancel,
    Send,
    Undo,
    Retry,
    Discard,
    Remove,
    Open,
    Record,
}

pub(super) struct InlineSend {
    summary: String,
    visual_writes: u64,
}

#[derive(Default)]
pub(in crate::rune_ui::labs::slippy) struct Capture {
    pub(super) target: Target,
    pub phase: InputPhase,
    pub job: SettledJob,
    pub display: Option<hud_insets::DisplayMetrics>,
    pub ribbon: std::cell::Cell<Option<[f32; 4]>>,
    pub chat: std::cell::Cell<Option<[f32; 4]>>,
    ink: Option<VisualInk>,
    pub ready: bool,
    pub elapsed: Duration,
    pub remaining: Duration,
    pub level: f32,
    pub marks: Vec<Mark>,
    pub active: Option<Mark>,
    pub view: u64,
    pub private: bool,
    pub can_send: bool,
    pub detail: String,
    pub hint: Option<(&'static str, Instant)>,
    pub staged: Option<Context>,
    pub(super) inline: Option<InlineSend>,
    id: Option<SessionId>,
    epoch: Option<AccountEpoch>,
    generation: u64,
    pub(super) handle: Option<VisualHandle>,
    t0: Option<CaptureInstant>,
    last_mark_at: Option<CaptureInstant>,
    active_ink_gen: Option<u64>,
}

impl Capture {
    pub fn sending_inline(&self) -> bool {
        self.inline.is_some() && matches!(self.job, SettledJob::Sealing | SettledJob::InFlight)
    }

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
        destination: SubmitDestination,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        self.try_submit_note(note, destination).inspect_err(|_| {
            tracing::warn!(target: "hex::slippy", "Cannot submit visual note");
        })
    }

    fn try_submit_note(
        &mut self,
        note: &str,
        destination: SubmitDestination,
    ) -> Result<Receiver<Result<Task, Error>>, Error> {
        let handle = slippy::handle()?;
        if !self.valid() || self.epoch != handle.visual_epoch() {
            return Err(Error::Unavailable);
        }
        let context = self.staged.as_mut().ok_or(Error::Unavailable)?;
        let mut payload = context.payload(note)?;
        payload.destination = destination;
        handle.submit_prepared(payload, context.cancelled.clone())
    }

    fn global(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [ox, oy, ..] = self.display.map_or([0.; 4], |d| d.frame);
        [x + ox as f32, y + oy as f32]
    }

    fn enqueue_mark(&self, handle: &VisualHandle, mark: &Mark, at: CaptureInstant) -> bool {
        let shape = match &mark.shape {
            Shape::Box(a, b) if Mark::point(*a, *b) => visual::Shape::Point(self.global(*a)),
            Shape::Box(a, b) => visual::Shape::Box(self.global(*a), self.global(*b)),
            Shape::Ink(path) => visual::Shape::Ink(path.iter().map(|&p| self.global(p)).collect()),
        };
        handle.commit_mark(mark.pin, mark.at.min(at), at, shape)
    }

    fn attach(&mut self, handle: VisualHandle, t0: CaptureInstant) {
        // A quick click can finish on the shield before after_presented.
        // Give those marks the first captured frame without backdating audio.
        for mark in &self.marks {
            if !self.enqueue_mark(&handle, mark, t0) {
                tracing::warn!(target: "hex::slippy", "Unable to enqueue initial capture mark");
            }
        }
        if !self.marks.is_empty() {
            self.last_mark_at = Some(t0);
        }
        self.t0 = Some(t0);
        self.handle = Some(handle);
    }

    fn commit(&mut self, at: CaptureInstant) {
        self.active_ink_gen = None;
        let path = self.ink.as_ref().and_then(|ink| ink.lift(at));
        let Some(mut mark) = self.active.take() else {
            return;
        };
        if let Shape::Ink(points) = &mut mark.shape {
            let Some(path) = path else { return };
            *points = path;
        }
        if let Some(handle) = &self.handle
            && !self.enqueue_mark(handle, &mark, at)
        {
            tracing::warn!(target: "hex::slippy", "Unable to enqueue capture mark");
            return;
        }
        self.last_mark_at = Some(self.last_mark_at.map_or(at, |last| last.max(at)));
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

    fn drawable(&self, [px, py]: [f32; 2]) -> bool {
        let Some(display) = self.display else {
            return false;
        };
        let [x, y, w, h] = display.frame.map(|p| p as f32);
        let (px, py) = (px - x, py - y);
        (0.0..w).contains(&px)
            && (0.0..h).contains(&py)
            && ![self.ribbon.get(), self.chat.get()]
                .into_iter()
                .flatten()
                .any(|[x, y, w, h]| (x..x + w).contains(&px) && (y..y + h).contains(&py))
    }

    fn show_tip(&mut self) {
        if self.phase == InputPhase::Walk(InkState::Down) && self.marks.len() < visual::MAX_MARKS {
            let point =
                scrawl_capture::capture::current_mouse_screen().filter(|&p| self.drawable(p));
            if let Some(ink) = &mut self.ink {
                ink.tip(point);
            }
        }
    }

    pub(super) fn drain(&mut self, through: CaptureInstant) {
        if self.handle.is_none() {
            return;
        }
        for input::QueuedSample {
            mut sample,
            ink_gen,
        } in input::samples(through)
        {
            if let Some(t0) = self.t0
                && sample.at < t0
            {
                sample.at = t0;
            }
            if sample.event == Event::Typing && gesture(|m| m.composer_focused) {
                continue;
            }
            if let Some(active_gen) = self.active_ink_gen
                && ink_gen != active_gen
            {
                self.commit(sample.at);
            }
            if !self.drawable(sample.point) {
                if ink_gen != 0
                    && let Some(ink) = &mut self.ink
                {
                    ink.tip(None);
                }
                continue;
            }
            if ink_gen != 0 && matches!(sample.event, Event::Move | Event::Drag) {
                if self.marks.len() >= visual::MAX_MARKS {
                    continue;
                }
                let Some(ink) = &mut self.ink else { continue };
                ink.draw(sample.at, sample.point);
                self.active_ink_gen = Some(ink_gen);
                self.active.get_or_insert_with(|| Mark {
                    pin: Pin(self.marks.len() as u16 + 1),
                    shape: Shape::Ink(Vec::new()),
                    at: sample.at,
                    generation: self.view,
                });
                sample.event = Event::Draw;
            } else if self.phase.shield() && matches!(sample.event, Event::Click | Event::Scroll) {
                continue;
            }
            if ink_gen != 0 && matches!(sample.event, Event::Typing | Event::Click) {
                self.commit(sample.at);
                if self.phase == InputPhase::Walk(InkState::Down) {
                    self.phase = InputPhase::Walk(InkState::UntilShiftUp);
                }
            }
            if let Some(handle) = &self.handle {
                handle.observe(sample);
            }
        }
    }
}

impl SlippyHud {
    pub(in crate::rune_ui::labs::slippy) fn pending_visual(&self) -> Option<&str> {
        let inline = self.capture.inline.as_ref()?;
        (self.mode == HudMode::Interactive
            && self.capture.target == self.snapshot.target
            && self.capture.sending_inline()
            && inline.visual_writes == self.snapshot.visual_writes)
            .then_some(inline.summary.as_str())
    }

    pub(super) fn apply_action(&mut self, action: HudAction, tx: &mut Tx) -> bool {
        match action {
            HudAction::Begin(phase) => self.begin_capture(phase, tx),
            HudAction::Change(phase, at) => {
                if !self.capture.phase.live() {
                    return false;
                }
                self.capture.drain(at);
                if self.capture.active.as_ref().is_none_or(|m| m.at <= at) {
                    self.capture.commit(at);
                }
                if phase == InputPhase::Unlocking
                    && let Some(h) = &self.capture.handle
                    && !h.escalate(at)
                {
                    tracing::warn!(target: "hex::slippy", "Cannot escalate capture");
                }
                self.capture.phase = phase;
                self.capture.show_tip();
                input::listen(Some(phase));
                if phase == InputPhase::Walk(InkState::Down) {
                    self.capture.drain(CaptureInstant::now());
                }
                tx.wake_after(Duration::ZERO);
            }
            HudAction::Stop { at, cancel } => {
                if cancel && matches!(self.capture.phase, InputPhase::Walk(_)) {
                    self.finish_capture(None, tx);
                    return true;
                }
                self.capture.drain(at);
                input::listen(None);
                self.capture.commit(at);
                self.capture.ink = None;
                self.capture.phase = InputPhase::Idle;
                self.capture.job = SettledJob::Sealing;
                if let Some(h) = &self.capture.handle {
                    if cancel {
                        h.cancel(at, Some(Duration::from_secs(3)));
                    } else {
                        h.stop_and_send(at.max(self.capture.last_mark_at.unwrap_or(at)));
                        if self.mode == HudMode::Interactive {
                            self.float_into_chat(tx);
                        } else {
                            self.present(HudMode::Capture, tx);
                        }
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

    fn float_into_chat(&mut self, tx: &mut Tx) {
        let c = &mut self.capture;
        let seconds = c.elapsed.as_secs();
        let mut summary = format!(
            "{} · {:02}:{:02}",
            tr("Screen recording"),
            seconds / 60,
            seconds % 60
        );
        if !c.marks.is_empty() {
            summary = format!(
                "{summary} · {}",
                tr_fill("Marks {}", &c.marks.len().to_string())
            );
        }
        c.inline = Some(InlineSend {
            summary,
            visual_writes: self.snapshot.visual_writes,
        });
        if !self.fixture {
            gesture(HudGestureMachine::promote);
            if let Some(overlay) = OVERLAY.get() {
                overlay.request_keys();
            }
        }
        tx.focus(COMPOSER, false);
    }

    /// Drops a walkthrough started from the chat at once, with no undo
    /// window, and keeps the chat open to read or type in.
    pub(super) fn discard_walkthrough(&mut self, tx: &mut Tx) {
        if self.fixture {
            self.capture = Capture::default();
            return;
        }
        gesture(|m| {
            m.settle(SettledJob::None);
            m.promote();
        });
        self.finish_capture(None, tx);
        if let Some(overlay) = OVERLAY.get() {
            overlay.request_keys();
        }
        tx.focus(COMPOSER, false);
    }

    fn begin_capture(&mut self, phase: InputPhase, tx: &mut Tx) {
        if !input::enabled() || !gesture(|m| m.phase.live()) {
            tracing::warn!(target: "hex::slippy", "Capture gesture no longer armed");
            self.finish_capture(None, tx);
            return;
        }
        self.prepare_capture_target(tx);
        let id = SessionId::next();
        self.capture = Capture {
            target: self.snapshot.target.clone(),
            id: Some(id),
            phase,
            ready: matches!(phase, InputPhase::Walk(_)),
            epoch: visual::account_epoch(),
            generation: crate::dictation::audio::visual::generation(),
            display: hud_insets::display_for_pointer(),
            ..Default::default()
        };
        self.present(gesture(|m| m.mode()), tx);
        let Some(overlay) = OVERLAY.get() else {
            tracing::warn!(target: "hex::slippy", "Capture overlay missing");
            self.finish_capture(None, tx);
            return;
        };
        if let Some(display) = self.capture.display {
            input::set_display(display.frame);
            input::listen(Some(phase));
            overlay.set_display(DisplayTarget::Native(rune::NativeDisplayId::MacOS(
                display.id,
            )));
        }
        overlay.after_presented(move |hud, outcome, tx| {
            if hud.capture.id != Some(id) {
                return;
            }
            let phase = gesture(|m| m.phase);
            // tick checked for held buttons before showing the shield.
            // A button down now can already belong to the first box.
            let ready = outcome.is_presented() && hud.capture.valid() && phase.live();
            if !ready {
                tracing::warn!(target: "hex::slippy", "Capture indicator not ready");
                hud.finish_capture(None, tx);
                return;
            }
            let (Some(display), Some(epoch)) = (hud.capture.display, hud.capture.epoch) else {
                tracing::warn!(target: "hex::slippy", "Missing capture display or account");
                hud.finish_capture(Some("Capture unavailable"), tx);
                return;
            };
            let t0=CaptureInstant::now();
            let spec = VisualStartSpec {
                id,
                epoch,
                display_id: display.id,
                t0,
                entry: if !hud.capture.ready {
                    VisualEntry::Hold
                } else {
                    VisualEntry::Chat
                },
                destination: hud.capture.target.destination(),
            };
            match visual::begin(spec) {
                Ok(handle) => {
                    input::set_display(display.frame);
                    if !hud.capture.ready && phase != InputPhase::Hold && !handle.escalate(CaptureInstant::now()) {
                        tracing::warn!(target: "hex::slippy", "Cannot escalate during capture startup");
                    }
                    hud.capture.attach(handle, t0);
                    hud.capture.ink = Some(VisualInk::new(display.frame, t0));
                    hud.capture.show_tip();
                    input::listen(Some(phase));
                    hud.capture.drain(CaptureInstant::now());
                    if let Some(active_gen) = hud.capture.active_ink_gen
                        && active_gen != input::ink_gen()
                    {
                        hud.capture.commit(t0);
                    }
                    tx.wake_after(Duration::ZERO);
                }
                Err(e) => {
                    tracing::warn!(target: "hex::slippy", reason = ?e, "HUD capture startup failed");
                    let hint = match e {
                        StartError::AnnotateRecording => "Annotate is recording",
                        StartError::PermissionDenied => "Permissions needed",
                        _ => "Capture unavailable",
                    };
                    hud.finish_capture(Some(hint), tx);
                }
            }
        });
    }

    fn finish_capture(&mut self, hint: Option<&'static str>, tx: &mut Tx) {
        input::listen(None);
        self.capture = Capture::default();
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
        self.capture = Capture::default();
        if !self.fixture {
            gesture(|m| m.settle(SettledJob::None));
        }
    }

    /// Whether the open chat offers Record: the Lab is on and no take is
    /// live, settling, staged, or floating into the thread.
    pub(in crate::rune_ui::labs::slippy) fn can_record(&self) -> bool {
        let c = &self.capture;
        self.mode == HudMode::Interactive
            && (if self.fixture {
                self.fixture_capture
            } else {
                input::enabled()
            })
            && !c.phase.live()
            && !super::super::capture_view::visible(c)
            && !c.sending_inline()
            && c.staged.is_none()
    }

    /// Record in the open chat starts a fresh walkthrough under it, as a
    /// tap of the chord does. No session exists yet, so it skips `valid`.
    fn record(&mut self, tx: &mut Tx) {
        if !self.can_record() || self.sending() {
            return;
        }
        if self.fixture {
            let c = &mut self.capture;
            c.target = self.snapshot.target.clone();
            c.phase = InputPhase::Walk(InkState::Off);
            c.job = SettledJob::None;
            c.ready = true;
            c.inline = None;
            c.marks.clear();
            c.active = None;
            return;
        }
        let Some(action) = gesture(HudGestureMachine::start_walkthrough) else {
            return;
        };
        // Record starts inside an already open chat. Return keys to the
        // narrated app until the user clicks back into the composer.
        self.had_keys = false;
        input::set_focused(false);
        self.blur_draft();
        tx.blur();
        if let Some(overlay) = OVERLAY.get() {
            overlay.release_keys();
        }
        self.apply_action(action, tx);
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
        if matches!(control, Control::Record) {
            self.record(tx);
            return;
        }
        if self.fixture {
            match control {
                Control::Cancel if self.mode == HudMode::Interactive => {
                    self.discard_walkthrough(tx);
                }
                Control::Send if self.mode == HudMode::Interactive && self.capture.phase.live() => {
                    self.capture.phase = InputPhase::Idle;
                    self.capture.active = None;
                    self.capture.job = SettledJob::InFlight;
                    self.float_into_chat(tx);
                }
                Control::Cancel | Control::Discard => {
                    self.capture.job = SettledJob::None;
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
        if !self.capture.valid() {
            tracing::warn!(target: "hex::slippy", "Capture no longer valid");
            self.finish_capture(None, tx);
            return;
        }
        if matches!(control, Control::Cancel)
            && self.mode == HudMode::Interactive
            && matches!(self.capture.phase, InputPhase::Walk(_))
        {
            self.discard_walkthrough(tx);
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
            Control::Discard => {
                h.discard_paused();
                gesture(HudGestureMachine::hide);
                self.finish_capture(None, tx);
            }
            _ => {}
        }
    }

    pub(super) fn poll_capture(&mut self, tx: &mut Tx) -> bool {
        if let Some((_, until)) = self.capture.hint {
            if !input::enabled() || Instant::now() >= until {
                self.finish_capture(None, tx);
                return true;
            }
            tx.wake_after(until.saturating_duration_since(Instant::now()));
        }
        if self.capture.id.is_none() {
            return false;
        }
        if !self.capture.valid() {
            tracing::warn!(target: "hex::slippy", "Capture no longer valid");
            self.finish_capture(None, tx);
            return true;
        }
        if self.capture.phase == InputPhase::Unlocking
            && let Some(action) = gesture(|m| m.tick(CaptureInstant::now()))
        {
            self.apply_action(action, tx);
        }
        if self.capture.active.is_some() {
            tx.instant();
        }
        tx.wake_after(if self.capture.staged.is_some() {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(50)
        });
        // Display changes refresh through hud_insets::on_change, and the
        // session validates its source bounds, so no per-tick screen scan.
        let Some(handle) = self.capture.handle.as_ref() else {
            return false;
        };
        let snap = handle.snapshot();
        let outcome = handle.take_outcome();
        self.capture.ready = snap.ready;
        self.capture.elapsed = snap.elapsed;
        self.capture.remaining = snap.remaining;
        self.capture.level = snap.level;
        self.capture.view = snap.view_generation;
        self.capture.private = snap.private;
        if snap.status == Status::Recording && self.capture.phase.live() {
            self.capture.drain(CaptureInstant::now());
        } else if snap.status != Status::Recording {
            input::listen(None);
            self.capture.ink = None;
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
                    self.capture.inline = None;
                    self.capture.job = SettledJob::Ready;
                    self.capture.staged = Some(Context::new(text_context, attachments));
                    gesture(|m| {
                        m.settle(SettledJob::Ready);
                        m.promote();
                    });
                    self.present(HudMode::Interactive, tx);
                }
                VisualOutcome::PausedForReview { can_send, speech } => {
                    tracing::warn!(target: "hex::slippy", can_send, "Visual capture paused for review");
                    self.capture.can_send = can_send;
                    self.capture.detail = speech;
                    self.capture.inline = None;
                }
                VisualOutcome::Failed {
                    message,
                    retryable_payload: Some(_),
                } => {
                    tracing::warn!(target: "hex::slippy", "Visual submission can be retried");
                    self.capture.detail = message.into();
                    self.capture.inline = None;
                }
                VisualOutcome::Failed { message, .. } => {
                    tracing::warn!(target: "hex::slippy", "Visual submission failed");
                    self.finish_capture(Some(message), tx);
                }
                VisualOutcome::Sent(ts) => {
                    self.promote_draft(&self.capture.target.clone(), &ts);
                    self.finish_capture(
                        (self.mode != HudMode::Interactive).then_some("Sent to Slippy"),
                        tx,
                    );
                }
                VisualOutcome::Cancelled | VisualOutcome::DroppedEmpty => {
                    self.finish_capture(None, tx)
                }
            }
        }
        true
    }
}

#[path = "hud_capture_fixture.rs"]
mod scenes;
pub(in crate::rune_ui) use scenes::capture_fixture;

#[cfg(test)]
#[path = "hud_capture_tests.rs"]
mod tests;
