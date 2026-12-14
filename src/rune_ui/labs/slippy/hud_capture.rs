//! Rune owns the draft. The worker retains any frozen take until retry or expiry.
use super::*;
use crate::capture_host::visual::{
    self, SessionId, StartError, Status, VisualEntry, VisualHandle, VisualOutcome, VisualStartSpec,
};
use crate::rune_ui::capture_capsule::ink::{INK_FADE_MS, INK_HOLD_MS};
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
    pub ended_at: Option<Instant>,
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
}

#[derive(Default)]
pub(in crate::rune_ui::labs::slippy) struct Capture {
    pub enabled: bool,
    pub phase: InputPhase,
    pub job: SettledJob,
    pub display: Option<hud_insets::DisplayMetrics>,
    pub ribbon: std::cell::Cell<Option<[f32; 4]>>,
    pub chat: std::cell::Cell<Option<[f32; 4]>>,
    pub pointer: Option<[f32; 2]>,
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
    id: Option<SessionId>,
    epoch: Option<AccountEpoch>,
    generation: u64,
    handle: Option<VisualHandle>,
    last_mark_at: Option<CaptureInstant>,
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
        self.try_submit_note(note).inspect_err(|_| {
            tracing::warn!(target: "hex::slippy", "Cannot submit visual note");
        })
    }

    fn try_submit_note(&mut self, note: &str) -> Result<Receiver<Result<Task, Error>>, Error> {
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
        self.handle = Some(handle);
    }

    fn commit(&mut self, at: CaptureInstant) {
        self.pointer = None;
        let Some(mut mark) = self.active.take() else {
            return;
        };
        if let Some(handle) = &self.handle
            && !self.enqueue_mark(handle, &mark, at)
        {
            tracing::warn!(target: "hex::slippy", "Unable to enqueue capture mark");
            return;
        }
        if matches!(mark.shape, Shape::Ink(_)) {
            mark.ended_at = Some(Instant::now());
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
                ended_at: None,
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
            if sample.event == Event::Typing && gesture(|m| m.composer_focused) {
                continue;
            }
            let point = [sample.point[0] - x, sample.point[1] - y];
            let on_hud = [self.ribbon.get(), self.chat.get()]
                .into_iter()
                .flatten()
                .any(|[x, y, w, h]| {
                    (x..x + w).contains(&point[0]) && (y..y + h).contains(&point[1])
                });
            if on_hud || !(0.0..w).contains(&point[0]) || !(0.0..h).contains(&point[1]) {
                self.pointer = None;
                continue;
            }
            if self.phase == InputPhase::Walk(InkState::Down)
                && matches!(sample.event, Event::Move | Event::Drag)
            {
                self.pointer = Some(point);
                if self.marks.len() >= visual::MAX_MARKS {
                    continue;
                }
                let mark = self.active.get_or_insert_with(|| Mark {
                    pin: Pin(self.marks.len() as u16 + 1),
                    shape: Shape::Ink(Vec::new()),
                    at: sample.at,
                    ended_at: None,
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
                    && !h.escalate(at)
                {
                    tracing::warn!(target: "hex::slippy", "Cannot escalate capture");
                }
                self.capture.phase = phase;
                if phase == InputPhase::Walk(InkState::Down)
                    && let Some(display) = self.capture.display
                    && let Some([x, y]) = scrawl_capture::capture::current_mouse_screen()
                {
                    self.capture.pointer =
                        Some([x - display.frame[0] as f32, y - display.frame[1] as f32]);
                }
                if self.capture.handle.is_some() {
                    input::listen(Some(phase));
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
                self.capture.phase = InputPhase::Idle;
                self.capture.job = SettledJob::Sealing;
                if let Some(h) = &self.capture.handle {
                    if cancel {
                        h.cancel(at, Some(Duration::from_secs(3)));
                    } else {
                        h.stop_and_send(at.max(self.capture.last_mark_at.unwrap_or(at)));
                        self.present(HudMode::Capture, tx);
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

    /// Drops a walkthrough started from the chat at once, with no undo
    /// window, and keeps the chat open to read or type in.
    pub(super) fn discard_walkthrough(&mut self, tx: &mut Tx) {
        if self.fixture {
            self.capture = Capture {
                enabled: self.capture.enabled,
                ..Default::default()
            };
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
        let id = SessionId::next();
        self.capture = Capture {
            id: Some(id),
            phase,
            ready: matches!(phase, InputPhase::Walk(_)),
            enabled: true,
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
                destination: SubmitDestination::Primary,
            };
            match visual::begin(spec) {
                Ok(handle) => {
                    input::set_display(display.frame);
                    if !hud.capture.ready && phase != InputPhase::Hold && !handle.escalate(CaptureInstant::now()) {
                        tracing::warn!(target: "hex::slippy", "Cannot escalate during capture startup");
                    }
                    hud.capture.attach(handle,t0);
                    input::listen(Some(phase));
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
                Control::Cancel if self.mode == HudMode::Interactive => {
                    self.discard_walkthrough(tx);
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
            tracing::warn!(target: "hex::slippy", "Capture no longer valid");
            self.finish_capture(None, tx);
            return true;
        }
        if self.capture.phase == InputPhase::Unlocking
            && let Some(action) = gesture(|m| m.tick(CaptureInstant::now()))
        {
            self.apply_action(action, tx);
        }
        let drawing = self.capture.phase == InputPhase::Walk(InkState::Down);
        let fading = self.capture.marks.iter().any(|m| {
            m.ended_at
                .is_some_and(|at| at.elapsed() < Duration::from_millis(INK_HOLD_MS + INK_FADE_MS))
        });
        tx.wake_after(if drawing || fading {
            Duration::from_micros(16_667)
        } else if self.capture.staged.is_some() {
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
            tracing::warn!(target: "hex::slippy", "Capture display changed");
            self.finish_capture(None, tx);
            return true;
        }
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
                    tracing::warn!(target: "hex::slippy", can_send, "Visual capture paused for review");
                    self.capture.can_send = can_send;
                    self.capture.detail = speech;
                }
                VisualOutcome::Failed {
                    message,
                    retryable_payload: Some(_),
                } => {
                    tracing::warn!(target: "hex::slippy", "Visual submission can be retried");
                    self.capture.detail = message.into();
                }
                VisualOutcome::Failed { message, .. } => {
                    tracing::warn!(target: "hex::slippy", "Visual submission failed");
                    self.finish_capture(Some(message), tx);
                }
                VisualOutcome::Sent => self.finish_capture(Some("Sent to Slippy"), tx),
                VisualOutcome::Cancelled | VisualOutcome::DroppedEmpty => {
                    self.finish_capture(None, tx)
                }
            }
        }
        true
    }
}

pub(in crate::rune_ui) fn capture_fixture(scene: &str) -> SlippyHud {
    let mut hud = fixture(false);
    hud.single_conversation = true;
    hud.capture.enabled = true;
    // A 14-inch MacBook Pro's notch and menu bar, except the ribbon,
    // which records a flat external display.
    let (notch, bar) = if scene == "mac-slippy-ribbon" {
        (None, 24.)
    } else {
        (Some([185., 32.]), 32.)
    };
    let frame = [0., 0., 980., 760.];
    hud.capture.display = Some(hud_insets::DisplayMetrics {
        id: 1,
        frame,
        visible: [0., f64::from(bar), 980., 760. - f64::from(bar)],
        notch,
        bar_height: bar,
    });
    hud.insets.top = bar;
    // A tap from the chat records in its composer; the rest use the pill.
    if scene != "mac-slippy-chat-show" {
        hud.mode = HudMode::Capture;
    }
    let c = &mut hud.capture;
    c.elapsed = Duration::from_secs(12);
    c.level = 0.86;
    c.phase = match scene {
        "mac-slippy-hold" => InputPhase::Hold,
        "mac-slippy-ribbon" | "mac-slippy-chat-show" => InputPhase::Walk(InkState::Off),
        "mac-slippy-inking" => InputPhase::Walk(InkState::Down),
        "mac-slippy-undo" => {
            c.job = SettledJob::Grace;
            c.remaining = Duration::from_millis(2050);
            return hud;
        }
        _ => unreachable!(),
    };
    c.view = 1;
    let mark = |pin, shape, generation| Mark {
        pin: scrawl_capture::visual::Pin(pin),
        shape,
        at: CaptureInstant::ZERO,
        ended_at: None,
        generation,
    };
    match c.phase {
        InputPhase::Hold => {
            c.marks
                .push(mark(1, Shape::Box([114., 156.], [356., 244.]), 1));
            c.marks
                .push(mark(2, Shape::Box([288., 335.], [478., 397.]), 1));
            c.marks
                .push(mark(3, Shape::Box([180., 434.], [180., 434.]), 1));
        }
        InputPhase::Walk(InkState::Down) => {
            let path: Vec<[f32; 2]> = (0..88)
                .map(|i| {
                    let angle = i as f32 * 0.08;
                    [
                        438. + 116. * angle.cos() + i as f32 * 0.22,
                        342. + 54. * angle.sin() - i as f32 * 0.18,
                    ]
                })
                .collect();
            c.pointer = path.last().copied();
            c.active = Some(mark(1, Shape::Ink(path), 1));
        }
        // A highlight from an earlier view, dimmed.
        _ => c
            .marks
            .push(mark(1, Shape::Box([114., 156.], [356., 244.]), 0)),
    }
    hud
}

#[cfg(test)]
#[path = "hud_capture_tests.rs"]
mod tests;
