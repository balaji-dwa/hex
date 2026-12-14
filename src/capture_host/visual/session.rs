use super::{
    audio::AudioCollector,
    probe::{Probe, Scene},
    views::{Geometry, ViewTracker},
    *,
};
use crate::slippy::{
    SubmitPayload,
    visual_pack::{Pack, Take, Tier},
};
use scrawl_capture::{
    capture::{current_mouse_screen, visual::SckFrameSource},
    visual::FrameSource,
};
use std::{thread, time::Instant};

const GRACE: Duration = Duration::from_secs(3);
const REVIEW: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_millis(10);

pub(super) trait Runtime {
    fn valid(&self) -> bool;
    fn now(&self) -> CaptureInstant {
        CaptureInstant::now()
    }
    fn wait(&mut self) {
        thread::sleep(TICK);
    }
    fn submit(
        &mut self,
        payload: SubmitPayload,
        cancelled: Arc<AtomicBool>,
    ) -> Result<slippy::Task, slippy::Error>;
}

struct Live {
    epoch: AccountEpoch,
    generation: u64,
}
impl Runtime for Live {
    fn valid(&self) -> bool {
        self.generation == crate::dictation::audio::visual::generation()
            && crate::labs::slippy_visual_capture_permitted()
            && account_epoch() == Some(self.epoch)
    }
    fn submit(
        &mut self,
        payload: SubmitPayload,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Task, slippy::Error> {
        let handle = slippy::handle()?;
        if handle.visual_epoch() != Some(self.epoch) || !self.valid() {
            return Err(slippy::Error::Unavailable);
        }
        let response = handle.submit_prepared(payload, cancelled.clone())?;
        loop {
            match response.recv_timeout(Duration::from_millis(50)) {
                Ok(answer) => return answer,
                Err(mpsc::RecvTimeoutError::Timeout)
                    if self.valid() && !cancelled.load(Ordering::Acquire) => {}
                _ => {
                    cancelled.store(true, Ordering::Release);
                    return Err(slippy::Error::Unavailable);
                }
            }
        }
    }
}

/// Ring eviction can encode an older slot before calling the source. Recheck
/// the stop edge immediately at the SCK boundary, and reject a changed scene
/// or a still that completed after release.
struct CheckedFrame<'a> {
    source: &'a mut SckFrameSource,
    job: &'a probe::Job,
    shared: &'a Shared,
    cap: CaptureInstant,
}
impl FrameSource for CheckedFrame<'_> {
    fn frame(&mut self, t_ms: u64) -> Option<scrawl_capture::model::RgbaFrame> {
        let live =
            || self.shared.stop.lock().unwrap().is_none() && CaptureInstant::now() < self.cap;
        if !live() {
            return None;
        }
        let frame = self.source.frame(t_ms)?;
        (live() && Scene::at(self.job.point).as_ref() == Some(&self.job.scene)).then_some(frame)
    }
}

pub(super) fn start(
    spec: VisualStartSpec,
    shared: Arc<Shared>,
    inputs: Arc<InputQueue>,
) -> Result<(), StartError> {
    let (tx, rx) = mpsc::sync_channel(1);
    let mut runtime = Live {
        epoch: spec.epoch,
        generation: crate::dictation::audio::visual::generation(),
    };
    thread::Builder::new()
        .name("hex-slippy-capture".into())
        .spawn(move || {
            let mode = shared.hud.lock().unwrap().mode;
            if !runtime.valid() || !slippy::active() {
                return;
            }
            let audio = match AudioCollector::open(spec.t0, mode) {
                Ok(audio) => audio,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            if tx.send(Ok(())).is_err() {
                return;
            }
            if shared.cancelled.load(Ordering::Acquire) {
                complete(&shared, VisualOutcome::Cancelled);
                return;
            }
            let windows = super::super::OWN_WINDOWS
                .lock()
                .unwrap()
                .excluded_for_slippy();
            let Ok(source) = SckFrameSource::new(spec.display_id, &windows) else {
                complete(&shared, failed(slippy::Error::Image, None));
                return;
            };
            let geometry = Geometry {
                bounds: source.bounds(),
                size: source.size().into(),
            };
            let mut session = Session {
                spec,
                mode,
                source,
                audio,
                views: ViewTracker::new(geometry, mode),
            };
            let Ok(probe) = Probe::start() else {
                complete(&shared, failed(slippy::Error::Unavailable, None));
                return;
            };
            let mut next = Instant::now();
            let mut last_permission = next;
            let mut last_hud = next;
            let mut failed_frames = 0;
            let (stop, capped) = loop {
                let now = runtime.now();
                if !runtime.valid()
                    || !slippy::active()
                    || (last_permission.elapsed() >= Duration::from_millis(500) && {
                        last_permission = Instant::now();
                        !permissions()
                            || windows
                                != super::super::OWN_WINDOWS
                                    .lock()
                                    .unwrap()
                                    .excluded_for_slippy()
                            || geometry.bounds != session.source.bounds()
                    })
                {
                    shared.discard();
                }
                let signal = shared.stop.lock().unwrap().clone();
                let through = signal.as_ref().map_or(now, |s| s.cutoff);
                let mut input_job = |job| {
                    if signal.is_none() {
                        probe.request(job);
                    }
                };
                for input in inputs.drain() {
                    session.input(input, through, &mut input_job);
                }
                let cap = session.spec.t0 + limit(session.mode);
                if signal.is_some() || now >= cap {
                    let mut stop = signal.unwrap_or_else(|| StopSignal {
                        cutoff: cap,
                        cancelled: shared.cancelled.clone(),
                        undo: None,
                    });
                    let capped = stop.cutoff >= cap;
                    stop.cutoff = stop.cutoff.min(cap);
                    break (stop, capped);
                }
                session.audio.drain();
                let t = session.ms(now);
                if Instant::now() >= next {
                    next = Instant::now() + Duration::from_millis(200);
                    let point =
                        current_mouse_screen().filter(|p| probe::contains(geometry.bounds, *p));
                    session.views.change(t, point.and_then(Scene::at));
                    if let Some(p) = point
                        && let Some(job) = session.views.job(p, None, false)
                    {
                        probe.request(job);
                    }
                }
                for ready in probe.ready.try_iter() {
                    if ready.at.elapsed() > Duration::from_millis(200)
                        || Scene::at(ready.job.point).as_ref() != Some(&ready.job.scene)
                    {
                        continue;
                    }
                    let secure = ready.secure.clone();
                    let sample_job = ready.job.clone();
                    if session.views.accept(ready, t)
                        && shared.stop.lock().unwrap().is_none()
                        && runtime.now() < cap
                    {
                        let sample_ms = session.ms(runtime.now());
                        let sampled = session.views.sample(
                            &mut CheckedFrame {
                                source: &mut session.source,
                                job: &sample_job,
                                shared: &shared,
                                cap,
                            },
                            sample_ms,
                            &secure,
                        );
                        failed_frames = if sampled { 0 } else { failed_frames + 1 };
                        if failed_frames >= 2 {
                            shared.discard();
                        }
                    }
                }
                if shared.stop.lock().unwrap().is_none() {
                    session.views.warm();
                }
                if last_hud.elapsed() >= Duration::from_millis(50) {
                    last_hud = Instant::now();
                    let mut hud = shared.hud.lock().unwrap();
                    hud.mode = session.mode;
                    hud.elapsed = now.duration_since(session.spec.t0);
                    hud.remaining = cap.duration_since(now);
                    hud.level = session.audio.level();
                    hud.marks = session.views.marks();
                    hud.private = session.views.private;
                    hud.view_generation = session.views.generation;
                }
                thread::sleep(TICK);
            };
            // Consume only already delivered evidence. Never join the AX/bridge worker.
            for ready in probe.ready.try_iter() {
                if ready.job.target.is_some() && ready.finished <= stop.cutoff {
                    session.views.accept(ready, session.ms(stop.cutoff));
                }
            }
            drop(probe);
            inputs.drain();
            let result = session.settle(stop, capped, &shared, &mut runtime);
            complete(&shared, result);
        })
        .map_err(|_| StartError::Busy)?;
    rx.recv().unwrap_or(Err(StartError::Busy))
}

fn failed(error: slippy::Error, retryable_payload: Option<SessionId>) -> VisualOutcome {
    VisualOutcome::Failed {
        message: error.message(),
        retryable_payload,
    }
}
fn complete(shared: &Shared, result: VisualOutcome) {
    *shared.outcome.lock().unwrap() = Some(result);
    shared.hud.lock().unwrap().status = Status::Done;
}

pub(super) struct Session<F: FrameSource> {
    pub spec: VisualStartSpec,
    pub mode: Mode,
    pub source: F,
    pub audio: AudioCollector,
    pub views: ViewTracker,
}

impl<F: FrameSource> Session<F> {
    fn ms(&self, at: CaptureInstant) -> u64 {
        at.duration_since(self.spec.t0).as_millis() as u64
    }
    pub fn input(
        &mut self,
        input: Input,
        through: CaptureInstant,
        send: &mut impl FnMut(probe::Job),
    ) {
        let valid =
            |at| at >= self.spec.t0 && at <= through && at < self.spec.t0 + limit(self.mode);
        let job = match input {
            Input::Escalate(at) if valid(at) && self.mode == Mode::Hold => {
                self.mode = Mode::Walk;
                self.audio.escalate();
                self.views.escalate();
                None
            }
            Input::Observe(i) if valid(i.at) => self.views.observe(self.ms(i.at), i),
            Input::Mark(a, b, shape) if valid(b) => self.views.mark(self.ms(a), self.ms(b), shape),
            _ => None,
        };
        if let Some(job) = job {
            send(job)
        }
    }

    pub fn settle(
        self,
        stop: StopSignal,
        capped: bool,
        shared: &Shared,
        runtime: &mut impl Runtime,
    ) -> VisualOutcome {
        let duration = self.ms(stop.cutoff);
        let Self {
            spec,
            mode,
            mut audio,
            views,
            source,
        } = self;
        drop(source);
        let marks = views.marks();
        let cancelled = stop.cancelled.load(Ordering::Acquire);
        {
            let mut hud = shared.hud.lock().unwrap();
            hud.status = Status::Sealing;
            hud.elapsed = stop.cutoff.duration_since(spec.t0);
            hud.marks = marks;
            hud.mode = mode;
            hud.level = 0.;
        }
        let mut review = capped;
        if cancelled {
            audio.freeze(stop.cutoff, true);
            let grace = stop.undo.unwrap_or_default().min(GRACE);
            if duration <= 5000
                || grace.is_zero()
                || !wait_action(
                    runtime,
                    shared,
                    Status::Grace,
                    stop.cutoff + grace,
                    Action::Undo,
                )
            {
                return VisualOutcome::Cancelled;
            }
            stop.cancelled.store(false, Ordering::Release);
            review = true;
        }
        if !runtime.valid() || shared.action.lock().unwrap().as_ref() == Some(&Action::Discard) {
            return VisualOutcome::Cancelled;
        }
        let (heard, rendered) = thread::scope(|scope| {
            let branch = scope.spawn(move || {
                if !cancelled {
                    audio.freeze(stop.cutoff, false);
                }
                let voiced = audio.voiced();
                let omitted = omissions(&audio);
                (voiced, omitted, audio.finish())
            });
            let rendered = views.render(duration);
            (branch.join().unwrap(), rendered)
        });
        let (voiced, mut omitted, transcript) = heard;
        if !runtime.valid() || stop.cancelled.load(Ordering::Acquire) {
            return VisualOutcome::Cancelled;
        }
        if !review && mode == Mode::Hold && marks == 0 && !voiced {
            return VisualOutcome::DroppedEmpty;
        }
        let speech = transcript
            .as_ref()
            .map_or(String::new(), |t| t.text.trim().to_owned());
        let phrases = transcript
            .as_ref()
            .map(|t| rendered.phrases(t))
            .unwrap_or_default();
        if rendered.private {
            omitted.push("private view".into());
        }
        if rendered.missed > 0 {
            omitted.push(format!("{} unavailable marks", rendered.missed));
        }
        let take = Take {
            mode,
            duration,
            views: rendered.views,
            speech: phrases,
            omitted,
        };
        let pack = slippy::idempotency_key()
            .ok()
            .and_then(|key| take.build(spec.destination, key).ok());
        review |= pack.is_none() || rendered.missed > 0 || (voiced && speech.is_empty());
        if review {
            *shared.outcome.lock().unwrap() = Some(VisualOutcome::PausedForReview {
                can_send: pack.is_some(),
                speech,
                marks,
            });
            if !wait_action(
                runtime,
                shared,
                Status::Paused,
                runtime.now() + REVIEW,
                Action::Send,
            ) {
                return VisualOutcome::Cancelled;
            }
        }
        let Some(pack) = pack else {
            return failed(slippy::Error::Image, None);
        };
        if !review && mode == Mode::Hold && !voiced {
            let payload = pack.payload;
            return VisualOutcome::SilentBoxesToComposer {
                text_context: payload.text,
                attachments: payload.files,
                preview_png: None,
            };
        }
        dispatch(runtime, shared, pack, duration, marks)
    }
}

fn omissions(audio: &AudioCollector) -> Vec<String> {
    let mut notes = vec![];
    for (name, spans) in [("dictation", &audio.dictation), ("audio gap", &audio.gaps)] {
        for (start, end) in spans {
            notes.push(format!("{name} {start}-{end} ms"));
        }
    }
    notes
}

fn wait_action(
    runtime: &mut impl Runtime,
    shared: &Shared,
    status: Status,
    until: CaptureInstant,
    expected: Action,
) -> bool {
    loop {
        let remaining = until.duration_since(runtime.now());
        if remaining.is_zero() || !runtime.valid() {
            return false;
        }
        {
            let mut hud = shared.hud.lock().unwrap();
            hud.status = status;
            hud.remaining = remaining;
        }
        if let Some(action) = shared.action.lock().unwrap().take() {
            return action == expected;
        }
        runtime.wait();
    }
}

struct Metrics {
    duration_ms: u64,
    marks: usize,
    files: usize,
    bytes: usize,
    tier: Tier,
}

impl Metrics {
    fn new(pack: &Pack, duration_ms: u64, marks: usize) -> Self {
        Self {
            duration_ms,
            marks,
            files: pack.payload.files.len(),
            bytes: pack.payload.files.iter().map(|f| f.raw.len()).sum(),
            tier: pack.tier,
        }
    }
    fn record(&self, ok: bool) {
        tracing::info!(
            duration_ms = self.duration_ms,
            marks = self.marks,
            files = self.files,
            bytes = self.bytes,
            tier = ?self.tier,
            ok,
            "Slippy visual capture"
        );
    }
}

fn dispatch(
    runtime: &mut impl Runtime,
    shared: &Shared,
    pack: Pack,
    duration: u64,
    marks: usize,
) -> VisualOutcome {
    let metrics = Metrics::new(&pack, duration, marks);
    let mut expiry = None;
    loop {
        if !runtime.valid() || shared.cancelled.load(Ordering::Acquire) {
            return VisualOutcome::Cancelled;
        }
        shared.hud.lock().unwrap().status = Status::Sending;
        let answer = runtime.submit(pack.payload.clone(), shared.cancelled.clone());
        metrics.record(answer.is_ok());
        if !runtime.valid() || shared.cancelled.load(Ordering::Acquire) {
            return VisualOutcome::Cancelled;
        }
        match answer {
            Ok(task) => return VisualOutcome::Sent(task),
            Err(
                error @ (slippy::Error::Text
                | slippy::Error::Image
                | slippy::Error::Rejected(404 | 409)),
            ) => return failed(error, None),
            Err(error) => {
                let until = *expiry.get_or_insert_with(|| runtime.now() + REVIEW);
                let id = shared.hud.lock().unwrap().id;
                *shared.outcome.lock().unwrap() = Some(failed(error, Some(id)));
                if !wait_action(runtime, shared, Status::Failed, until, Action::Retry) {
                    return VisualOutcome::Cancelled;
                }
            }
        }
    }
}
