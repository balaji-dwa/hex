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
    fn wait(&mut self, shared: &Shared) {
        drop(
            shared
                .acted
                .wait_timeout_while(shared.action.lock().unwrap(), TICK, |a| a.is_none())
                .unwrap(),
        );
    }
    fn submit(
        &mut self,
        payload: SubmitPayload,
        cancelled: Arc<AtomicBool>,
        http: Arc<OnceLock<Duration>>,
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
        http: Arc<OnceLock<Duration>>,
    ) -> Result<Task, slippy::Error> {
        let handle = slippy::handle()?;
        if handle.visual_epoch() != Some(self.epoch) || !self.valid() {
            return Err(slippy::Error::Unavailable);
        }
        let response = handle.submit_prepared_timed(payload, cancelled.clone(), Some(http))?;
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
                tracing::warn!(target: "hex::slippy", "Visual capture no longer active");
                return;
            }
            let audio = match AudioCollector::open(spec.t0, mode) {
                Ok(audio) => audio,
                Err(e) => {
                    tracing::warn!(target: "hex::slippy", "Capture audio unavailable");
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            if tx.send(Ok(())).is_err() {
                tracing::warn!(target: "hex::slippy", "Capture startup receiver closed");
                return;
            }
            if shared.cancelled.load(Ordering::Acquire) {
                drop(audio);
                complete(&shared, VisualOutcome::Cancelled);
                return;
            }
            if !cfg!(test) {
                slippy::prewarm_connection();
            }
            let Ok(source) = SckFrameSource::new(spec.display_id) else {
                tracing::warn!(target: "hex::slippy", "Cannot initialize display source");
                drop(audio);
                complete(&shared, failed(slippy::Error::Image, None));
                return;
            };
            let geometry = Geometry {
                bounds: source.bounds(),
                size: source.size().into(),
            };
            let session = Session {
                spec,
                mode,
                source,
                audio,
                views: ViewTracker::new(geometry, mode),
            };
            let result = record(session, geometry, &shared, &inputs, &mut runtime);
            complete(&shared, result);
        })
        .map_err(|_| {
            tracing::warn!(target: "hex::slippy", "Cannot spawn capture worker");
            StartError::Busy
        })?;
    rx.recv().unwrap_or_else(|_| {
        tracing::warn!(target: "hex::slippy", "Capture worker exited during startup");
        Err(StartError::Busy)
    })
}

fn record(
    mut session: Session<SckFrameSource>,
    geometry: Geometry,
    shared: &Shared,
    inputs: &InputQueue,
    runtime: &mut Live,
) -> VisualOutcome {
    let probe = Probe::start()
        .inspect_err(|_| {
            tracing::warn!(target: "hex::slippy", "Continuing without metadata probe");
        })
        .ok();
    let mut next_scene = Instant::now();
    let mut next_frame = next_scene;
    let mut last_permission = next_scene;
    let mut last_hud = next_scene;
    let mut generation = 0;
    let (stop, capped) = loop {
        let now = runtime.now();
        if !runtime.valid()
            || !slippy::active()
            || (last_permission.elapsed() >= Duration::from_millis(500) && {
                last_permission = Instant::now();
                !permissions() || geometry.bounds != session.source.bounds()
            })
        {
            tracing::warn!(target: "hex::slippy", "Capture permission, display or session changed");
            shared.discard();
        }
        let mut signal = shared.stop.lock().unwrap().clone();
        if let Some(stop) = &mut signal {
            stop.wake = now.duration_since(stop.cutoff);
        }
        let through = signal.as_ref().map_or(now, |s| s.cutoff);
        let batch = inputs.drain(through);
        let onset = session.drain_audio(&batch);
        let t = session.ms(through);
        if signal.is_none() && (onset || Instant::now() >= next_scene) {
            next_scene = Instant::now() + Duration::from_millis(200);
            let point = current_mouse_screen().filter(|p| probe::contains(geometry.bounds, *p));
            session.views.change(t, point.and_then(Scene::at));
            if let Some(probe) = &probe
                && let Some(p) = point
                && let Some(job) = session.views.job(p, None, false)
            {
                probe.request(job);
            }
        }
        if let Some(probe) = &probe {
            for ready in probe.ready.try_iter() {
                if ready.at.elapsed() <= Duration::from_millis(200)
                    && signal.as_ref().is_none_or(|s| ready.finished <= s.cutoff)
                {
                    session.views.accept(ready, t);
                }
            }
        }
        if signal.is_none()
            && (generation != session.views.generation || onset || Instant::now() >= next_frame)
            && session.cap().is_none_or(|cap| now < cap)
        {
            if !session.views.private && shared.stop.lock().unwrap().is_none() {
                session.views.sample(&mut session.source, t);
            }
            generation = session.views.generation;
            next_frame = Instant::now() + Duration::from_millis(350);
        }
        if onset {
            session.views.activate();
        }
        if !shared.cancelled.load(Ordering::Acquire) {
            for input in batch {
                session.input(input, through, &mut |job| {
                    if signal.is_none()
                        && let Some(probe) = &probe
                    {
                        probe.request(job);
                    }
                });
            }
        }
        let cap = session.cap();
        if signal.is_some() || cap.is_some_and(|cap| now >= cap) {
            let mut stop = signal.unwrap_or_else(|| StopSignal {
                cutoff: now,
                wake: Duration::ZERO,
                cancelled: shared.cancelled.clone(),
                undo: None,
            });
            let capped = cap.is_some_and(|cap| stop.cutoff >= cap);
            if let Some(cap) = cap {
                stop.cutoff = stop.cutoff.min(cap);
            }
            break (stop, capped);
        }
        if shared.stop.lock().unwrap().is_none() {
            session.views.warm();
        }
        if last_hud.elapsed() >= Duration::from_millis(50) {
            last_hud = Instant::now();
            let mut hud = shared.hud.lock().unwrap();
            hud.mode = session.mode;
            hud.ready = cap.is_none();
            hud.elapsed = Duration::from_millis(session.ms(now));
            hud.remaining = limit(session.mode).saturating_sub(hud.elapsed);
            hud.level = if hud.ready { 0. } else { session.audio.level() };
            hud.marks = session.views.marks();
            hud.private = session.views.private;
            hud.view_generation = session.views.generation;
        }
        shared.wait_for_stop(TICK);
    };
    // Consume only already delivered evidence. Never join the AX/bridge worker.
    for ready in probe.iter().flat_map(|p| p.ready.try_iter()) {
        if ready.job.target.is_some() && ready.finished <= stop.cutoff {
            session.views.accept(ready, session.ms(stop.cutoff));
        }
    }
    drop(probe);
    session.settle(stop, capped, shared, runtime)
}

fn failed(error: slippy::Error, retryable_payload: Option<SessionId>) -> VisualOutcome {
    tracing::warn!(target: "hex::slippy", retryable = retryable_payload.is_some(), "Visual capture failed");
    VisualOutcome::Failed {
        message: error.message(),
        retryable_payload,
    }
}
fn complete(shared: &Shared, result: VisualOutcome) {
    *shared.outcome.lock().unwrap() = Some(result);
    shared.transition(Status::Done, |_| {});
}

pub(super) struct Session<F: FrameSource> {
    pub spec: VisualStartSpec,
    pub mode: Mode,
    pub source: F,
    pub audio: AudioCollector,
    pub views: ViewTracker,
}

impl<F: FrameSource> Session<F> {
    pub(super) fn drain_audio(&mut self, batch: &VecDeque<Input>) -> bool {
        if self.onset().is_some() {
            self.audio.drain();
            return false;
        }
        let first_draw = batch
            .iter()
            .filter_map(|input| match input {
                Input::Observe(i) if i.event == Event::Draw => Some(i.at),
                Input::Mark(_, at, _, _) => Some(*at),
                _ => None,
            })
            .filter(|at| *at >= self.spec.t0)
            .min();
        self.audio
            .drain_for(first_draw.map(|at| at.duration_since(self.spec.t0).as_millis() as u64));
        self.onset().is_some()
    }
    fn onset(&self) -> Option<CaptureInstant> {
        Some(self.spec.t0 + Duration::from_millis(self.audio.onset_ms()?))
    }
    pub(super) fn cap(&self) -> Option<CaptureInstant> {
        Some(self.onset()? + limit(self.mode))
    }
    fn ms(&self, at: CaptureInstant) -> u64 {
        self.onset()
            .map_or(0, |start| at.duration_since(start).as_millis() as u64)
    }
    pub fn input(
        &mut self,
        input: Input,
        through: CaptureInstant,
        send: &mut impl FnMut(probe::Job),
    ) {
        let Some(onset) = self.onset() else { return };
        let valid = |at| at >= onset && at <= through && at < onset + limit(self.mode);
        let job = match input {
            Input::Escalate(at) if valid(at) && self.mode == Mode::Hold => {
                self.mode = Mode::Walk;
                self.audio.escalate();
                self.views.escalate();
                None
            }
            Input::Observe(i) if valid(i.at) => self.views.observe(self.ms(i.at), i),
            Input::Mark(pin, a, b, shape) if valid(b) => {
                let (start, end) = (self.ms(a), self.ms(b));
                self.views.mark(&mut self.source, pin, start, end, shape)
            }
            _ => None,
        };
        if let Some(job) = job {
            send(job)
        }
    }

    pub fn settle(
        mut self,
        stop: StopSignal,
        capped: bool,
        shared: &Shared,
        runtime: &mut impl Runtime,
    ) -> VisualOutcome {
        let seal_start = Instant::now();
        let stop_wake = stop.wake;
        let cancelled = stop.cancelled.load(Ordering::Acquire);
        // A last audio packet can establish Walk onset. Cancellation must
        // release the lease before we offer Undo.
        let frozen = if cancelled || self.audio.onset_ms().is_none() {
            self.audio.freeze(stop.cutoff, cancelled);
            Some(seal_start.elapsed())
        } else {
            None
        };
        if self.audio.onset_ms().is_none() {
            return if cancelled {
                VisualOutcome::Cancelled
            } else {
                VisualOutcome::DroppedEmpty
            };
        }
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
        let released = || {
            shared.transition(Status::Sealing, |hud| {
                hud.ready = false;
                hud.elapsed = Duration::from_millis(duration);
                hud.marks = marks;
                hud.mode = mode;
                hud.level = 0.;
            })
        };
        if frozen.is_some() {
            released();
        }
        let mut review = capped;
        if cancelled {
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
        if !runtime.valid() {
            tracing::warn!(target: "hex::slippy", "Capture session expired before rendering");
            return VisualOutcome::Cancelled;
        }
        if shared.action.lock().unwrap().as_ref() == Some(&Action::Discard) {
            return VisualOutcome::Cancelled;
        }
        let (heard, rendered, encode) = thread::scope(|scope| {
            let branch = scope.spawn(move || {
                let freeze = frozen.unwrap_or_else(|| {
                    let start = Instant::now();
                    audio.freeze(stop.cutoff, false);
                    let elapsed = start.elapsed();
                    released();
                    elapsed
                });
                let start = Instant::now();
                let voiced = audio.voiced();
                let omitted = omissions(&audio);
                let transcript = if voiced { audio.finish_voiced() } else { None };
                (voiced, omitted, transcript, freeze, start.elapsed())
            });
            let start = Instant::now();
            let rendered = views.render(duration);
            let encode = start.elapsed();
            (branch.join().unwrap(), rendered, encode)
        });
        let (voiced, mut omitted, transcript, freeze, asr) = heard;
        if !runtime.valid() || stop.cancelled.load(Ordering::Acquire) {
            tracing::warn!(target: "hex::slippy", "Capture revoked during rendering");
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
        let seal = seal_start.elapsed();
        if pack.is_none() || rendered.missed > 0 || (voiced && speech.is_empty()) {
            tracing::warn!(target: "hex::slippy", packed = pack.is_some(), missed = rendered.missed, transcription_missing = voiced && speech.is_empty(), "Visual take needs review");
            review = true;
        }
        if review {
            *shared.outcome.lock().unwrap() = Some(VisualOutcome::PausedForReview {
                can_send: pack.is_some(),
                speech,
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
        let Some(mut pack) = pack else {
            return failed(slippy::Error::Image, None);
        };
        if shared.stage.load(Ordering::Acquire) || (mode == Mode::Hold && marks > 0 && !voiced) {
            let payload = pack.payload;
            return VisualOutcome::SilentBoxesToComposer {
                text_context: payload.text,
                attachments: payload.files,
            };
        }
        let pack_ms = pack.include_render_time(encode);
        let metrics = Metrics {
            duration_ms: duration,
            marks,
            files: pack.payload.files.len(),
            bytes: pack.payload.files.iter().map(|f| f.raw.len()).sum(),
            tier: pack.tier,
            stop_wake,
            freeze,
            asr,
            encode,
            pack_ms,
            seal,
            encode_hits: rendered.encode_hits,
            encode_misses: rendered.encode_misses,
        };
        pack.payload.destination = shared.destination.lock().unwrap().clone();
        dispatch(runtime, shared, pack, metrics)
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
        shared.transition(status, |hud| hud.remaining = remaining);
        if let Some(action) = shared.action.lock().unwrap().take() {
            return action == expected;
        }
        runtime.wait(shared);
    }
}

struct Metrics {
    duration_ms: u64,
    marks: usize,
    files: usize,
    bytes: usize,
    tier: Tier,
    stop_wake: Duration,
    freeze: Duration,
    asr: Duration,
    encode: Duration,
    pack_ms: f64,
    seal: Duration,
    encode_hits: usize,
    encode_misses: usize,
}

impl Metrics {
    fn record(&self, ok: bool, http: Duration) {
        tracing::info!(
            duration_ms = self.duration_ms,
            marks = self.marks,
            files = self.files,
            bytes = self.bytes,
            tier = ?self.tier,
            stop_wake_ms = self.stop_wake.as_millis() as u64,
            freeze_ms = self.freeze.as_millis() as u64,
            asr_ms = self.asr.as_millis() as u64,
            encode_ms = self.encode.as_millis() as u64,
            pack_ms = self.pack_ms as u64,
            seal_ms = self.seal.as_millis() as u64,
            http_ms = http.as_millis() as u64,
            encode_hits = self.encode_hits,
            encode_misses = self.encode_misses,
            ok,
            "Slippy visual capture"
        );
    }
}

fn dispatch(
    runtime: &mut impl Runtime,
    shared: &Shared,
    pack: Pack,
    metrics: Metrics,
) -> VisualOutcome {
    let mut expiry = None;
    loop {
        if !runtime.valid() || shared.cancelled.load(Ordering::Acquire) {
            return VisualOutcome::Cancelled;
        }
        shared.transition(Status::Sending, |_| {});
        let http = Arc::new(OnceLock::new());
        let answer = runtime.submit(pack.payload.clone(), shared.cancelled.clone(), http.clone());
        metrics.record(answer.is_ok(), http.get().copied().unwrap_or_default());
        if !runtime.valid() || shared.cancelled.load(Ordering::Acquire) {
            return VisualOutcome::Cancelled;
        }
        match answer {
            Ok(task) => return VisualOutcome::Sent(task.ts),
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
