use super::{
    audio::AudioCollector,
    probe::Scene,
    session::{Runtime, Session},
    views::{Geometry, ViewTracker},
    *,
};
use crate::{capture_host::CaptureAudio, slippy::SubmitPayload};
use scrawl_capture::{
    model::{RgbaFrame, TranscriptData, WordTiming},
    visual::FrameSource,
};
use std::{collections::VecDeque, sync::atomic::AtomicUsize};

fn t(ms: u64) -> CaptureInstant {
    CaptureInstant::from_nanos(ms * 1_000_000)
}

fn spec() -> VisualStartSpec {
    VisualStartSpec {
        id: SessionId(17),
        epoch: AccountEpoch(3),
        entry: VisualEntry::Hold,
        t0: t(0),
        display_id: 1,
        destination: SubmitDestination::Primary,
    }
}
#[test]
fn off_before_any_sensor_or_account_lookup() {
    use crate::{
        labs::Feature,
        policy::{Lock, Policy},
    };
    let mut settings = crate::app_settings::AppSettings::default();
    let feature = Feature::SlippyVisualCapture;
    assert!(!feature.on(&settings));
    assert_eq!(feature.settings_key(), "labs.slippy_visual_capture");
    crate::labs::apply(&settings.labs);
    assert!(matches!(begin(spec()), Err(StartError::LabOff)));
    assert!(CURRENT.lock().unwrap().upgrade().is_none());
    feature.set(&mut settings, true);
    assert!(feature.enabled_under(&settings, Policy::default()));
    assert!(!feature.enabled_under(&settings, Policy::default().with(Lock::Annotate)));
}

#[derive(Default)]
struct Frames {
    calls: AtomicUsize,
    stopped: Arc<AtomicBool>,
}
impl FrameSource for Frames {
    fn frame(&mut self, ms: u64) -> Option<RgbaFrame> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Some(RgbaFrame::new(ms, 800, 400, vec![255; 800 * 400 * 4]))
    }
}
impl Drop for Frames {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

pub(super) fn scene(app: &str) -> Scene {
    Scene {
        pid: 42,
        window: 1,
        app: app.into(),
        bundle: "org.example".into(),
        bounds: [-400., 0., 400., 200.],
        covered: vec![],
    }
}

struct Fake {
    now: CaptureInstant,
    shared: Arc<Shared>,
    stopped: Arc<AtomicBool>,
    actions: VecDeque<Action>,
    seen: Vec<Status>,
    sent: Vec<SubmitPayload>,
    fail: bool,
    epoch: AccountEpoch,
    sign_out: bool,
}
impl Runtime for Fake {
    fn now(&self) -> CaptureInstant {
        self.now
    }
    fn valid(&self) -> bool {
        self.epoch == AccountEpoch(3)
    }
    fn wait(&mut self, _: &Shared) {
        assert!(self.stopped.load(Ordering::Acquire));
        let hud = *self.shared.hud.lock().unwrap();
        self.seen.push(hud.status);
        if hud.status == Status::Grace {
            assert!(hud.remaining <= Duration::from_secs(3));
        }
        if hud.status == Status::Paused {
            assert!(matches!(
                *self.shared.outcome.lock().unwrap(),
                Some(VisualOutcome::PausedForReview { .. })
            ));
        }
        if hud.status == Status::Failed {
            assert!(matches!(
                *self.shared.outcome.lock().unwrap(),
                Some(VisualOutcome::Failed {
                    retryable_payload: Some(SessionId(17)),
                    ..
                })
            ));
        }
        if self.sign_out {
            self.epoch = AccountEpoch(4);
        }
        self.now = self.now + Duration::from_secs(1);
        *self.shared.action.lock().unwrap() = self.actions.pop_front();
    }
    fn submit(
        &mut self,
        payload: SubmitPayload,
        cancelled: Arc<AtomicBool>,
        http: Arc<OnceLock<Duration>>,
    ) -> Result<Task, slippy::Error> {
        assert!(!cancelled.load(Ordering::Acquire));
        http.set(Duration::from_millis(137)).unwrap();
        self.sent.push(payload);
        if std::mem::take(&mut self.fail) {
            return Err(slippy::Error::Unavailable);
        }
        Ok(Task {
            change_seq: 0,
            meta_version: 0,
            archived: false,
            attention_seq: None,
            latest_assistant_seq: None,
            title_source: None,
            ts: "1700000000.000001".into(),
            origin: slippy::Origin::Annotate,
            title: String::new(),
            status: slippy::Status::Queued,
            seq: 1,
            created_at: 0,
            updated_at: 0,
            active_tasks: vec![],
        })
    }
}

fn fixture(voice: bool, boxes: usize) -> (Session<Frames>, Fake) {
    let (tx, rx) = mpsc::sync_channel(2);
    let mut audio = AudioCollector::new(t(0), rx, Mode::Hold);
    let samples = vec![if voice { 0.15 } else { 0. }; 16_000];
    tx.send(CaptureAudio::Samples {
        samples,
        sample_rate: 16_000,
        captured_through: t(1000),
    })
    .unwrap();
    audio.transcript = Some(TranscriptData {
        text: "move this and this".into(),
        words: ["move", "this", "and", "this"]
            .into_iter()
            .enumerate()
            .map(|(i, w)| WordTiming {
                t0: 200 * i as u64 + 100,
                t1: 200 * i as u64 + 200,
                text: w.into(),
            })
            .collect(),
        ..Default::default()
    });
    let source = Frames::default();
    let runtime = Fake {
        now: t(0),
        stopped: source.stopped.clone(),
        shared: Arc::new(Shared::new(&spec())),
        actions: VecDeque::new(),
        seen: vec![],
        sent: vec![],
        fail: false,
        epoch: AccountEpoch(3),
        sign_out: false,
    };
    let mut session = Session {
        spec: spec(),
        mode: Mode::Hold,
        source,
        audio,
        views: ViewTracker::new(
            Geometry {
                bounds: [-400., 0., 400., 200.],
                size: [800, 400],
            },
            Mode::Hold,
        ),
    };
    session.views.change(0, Some(scene("Example")));
    assert!(session.views.accept(
        probe::Ready {
            job: session.views.job([-380., 10.], None, false).unwrap(),
            at: std::time::Instant::now(),
            finished: t(20),
            secure: vec![[-380., 10., 10., 20.]],
            page: None,
            element: None,
            changed: false,
        },
        20
    ));
    assert!(session.views.sample(&mut session.source, 40));
    for i in 0..boxes {
        let x = -330. + 180. * i as f32;
        let at = 200 + i as u64 * 400;
        session.input(
            Input::Mark(
                Pin(i as u16 + 1),
                t(at - 50),
                t(at),
                Shape::Box([x, 30.], [x + 32., 60.]),
            ),
            t(1000),
            &mut |_| {},
        );
        session.views.warm();
    }
    (session, runtime)
}
fn finish(session: Session<Frames>, rt: &mut Fake, ms: u64, cancel: bool) -> VisualOutcome {
    rt.now = t(ms);
    let shared = rt.shared.clone();
    shared.stop(t(ms), cancel, cancel.then_some(Duration::from_secs(5)));
    let stop = shared.stop.lock().unwrap().clone().unwrap();
    let capped = session.cap().is_some_and(|cap| stop.cutoff >= cap);
    session.settle(stop, capped, &shared, rt)
}

#[test]
fn voiced_boxes_submit_one_ordered_ctx_pack_without_disk() {
    let (session, mut rt) = fixture(true, 2);
    assert!(matches!(
        finish(session, &mut rt, 1000, false),
        VisualOutcome::Sent(_)
    ));
    let [pack] = rt.sent.as_slice() else {
        panic!("expected one submission")
    };
    assert!(pack.text.contains("ctx 1"));
    assert!(
        pack.text.contains("\"move this [#1] and this [#2]\""),
        "{}",
        pack.text
    );
    assert_eq!(pack.files[0].name, "01.webp");
    assert!((2..=4).contains(&pack.files.len()));
    assert!(pack.files.iter().map(|f| f.raw.len()).sum::<usize>() <= 8 << 20);
    assert!(matches!(pack.destination, SubmitDestination::Primary));
    for source in [
        include_str!("session.rs"),
        include_str!("audio.rs"),
        include_str!("views.rs"),
        include_str!("probe.rs"),
    ] {
        for forbidden in [
            "std::fs",
            "File::",
            "scrawl-helper",
            "audio.wav",
            "recording.mp4",
            "bundle::",
        ] {
            assert!(!source.contains(forbidden));
        }
    }
}

#[test]
fn silence_with_boxes_only_enters_composer() {
    let (session, mut rt) = fixture(false, 2);
    let VisualOutcome::SilentBoxesToComposer {
        text_context,
        attachments,
        ..
    } = finish(session, &mut rt, 1000, false)
    else {
        panic!("missing draft")
    };
    assert!(text_context.contains("[#2]"));
    assert!(!text_context.contains("move this"));
    assert!(attachments.len() >= 2);
    assert!(rt.sent.is_empty());
}

#[test]
fn short_silent_hold_disappears() {
    let (session, mut rt) = fixture(false, 0);
    assert!(matches!(
        finish(session, &mut rt, 620, false),
        VisualOutcome::DroppedEmpty
    ));
    assert!(rt.sent.is_empty());
}

#[test]
fn escalation_preserves_audio_and_identity_until_explicit_send() {
    let (mut session, mut rt) = fixture(true, 1);
    session.audio.drain();
    assert_eq!(session.audio.frames(), 16000);
    session.input(Input::Escalate(t(900)), t(1000), &mut |_| {});
    assert_eq!(session.mode, Mode::Walk);
    assert_eq!(session.spec.id, SessionId(17));
    assert_eq!(session.audio.frames(), 16000);
    assert!(rt.sent.is_empty());
    assert!(matches!(
        finish(session, &mut rt, 1000, false),
        VisualOutcome::Sent(_)
    ));
    assert!(rt.sent[0].text.contains("Walk"));
}

#[test]
fn stop_and_deliberate_marks_survive_motion_saturation() {
    let handle = VisualHandle::fixture();
    let movement = TimedInput {
        at: t(200),
        point: [10., 25.],
        event: Event::Move,
    };
    for _ in 0..256 {
        assert!(handle.observe(movement));
    }
    assert!(!handle.observe(movement));
    assert!(handle.commit_mark(Pin(1), t(300), t(300), Shape::Point([-240., 40.])));
    handle.stop_and_send(t(540));
    handle.stop_and_send(t(610));
    handle.cancel(t(630), None);
    let stop = handle.shared.stop.lock().unwrap().clone().unwrap();
    assert_eq!(stop.cutoff, t(540));
    assert!(stop.cancelled.load(Ordering::Acquire));
}

#[test]
fn long_cancel_freezes_sensors_and_undo_only_opens_review() {
    let (session, mut rt) = fixture(true, 1);
    rt.actions.extend([Action::Undo, Action::Discard]);
    assert!(matches!(
        finish(session, &mut rt, 6000, true),
        VisualOutcome::Cancelled
    ));
    assert_eq!(rt.seen, [Status::Grace, Status::Paused]);
    assert!(rt.sent.is_empty());
}

#[test]
fn grace_expires_in_three_seconds_or_on_account_change() {
    for sign_out in [true, false] {
        let (session, mut rt) = fixture(true, 1);
        rt.sign_out = sign_out;
        assert!(matches!(
            finish(session, &mut rt, 6000, true),
            VisualOutcome::Cancelled
        ));
        assert_eq!(rt.seen, vec![Status::Grace; if sign_out { 1 } else { 3 }]);
        assert!(rt.sent.is_empty());
    }
}

#[test]
fn capped_or_failed_speech_is_never_automatic() {
    for ms in [1000, 30000, 120000] {
        let (mut session, mut rt) = fixture(true, 1);
        if ms == 1000 {
            session.audio.transcript = None;
        }
        if ms == 120000 {
            session.input(Input::Escalate(t(500)), t(1000), &mut |_| {});
        }
        rt.actions.push_back(Action::Discard);
        assert!(matches!(
            finish(session, &mut rt, ms, false),
            VisualOutcome::Cancelled
        ));
        assert_eq!(rt.seen, [Status::Paused]);
        assert!(rt.sent.is_empty());
    }
}

#[test]
fn retry_reuses_identical_pack_and_expires_with_account_or_timer() {
    for choice in 0..3 {
        let (session, mut rt) = fixture(true, 1);
        rt.fail = true;
        rt.sign_out = choice == 1;
        if choice != 2 {
            rt.actions.push_back(Action::Retry);
        }
        let outcome = finish(session, &mut rt, 1000, false);
        if choice == 0 {
            assert!(matches!(outcome, VisualOutcome::Sent(_)));
            let [a, b] = rt.sent.as_slice() else { panic!() };
            assert_eq!(a.idempotency_key, b.idempotency_key);
            assert_eq!(a.text, b.text);
            assert_eq!(a.files[0].raw, b.files[0].raw);
        } else {
            assert!(matches!(outcome, VisualOutcome::Cancelled));
            assert_eq!(rt.sent.len(), 1);
            assert_eq!(rt.seen.len(), if choice == 1 { 1 } else { 60 });
        }
    }
}

#[test]
fn private_views_cannot_request_probes_or_pixels() {
    let (mut session, _) = fixture(false, 0);
    for name in ["1Password", "Bitwarden", "Keychain Access"] {
        session.views.change(100, Some(scene(name)));
        assert!(session.views.private);
        assert!(session.views.job([-50., 50.], None, false).is_none());
        assert!(!session.views.sample(&mut session.source, 200));
    }
    assert_eq!(session.source.calls.load(Ordering::Acquire), 1);
}

#[test]
fn secure_fields_mask_native_pixels_before_eager_encode() {
    let (session, _) = fixture(false, 1);
    let rendered = session.views.render(1000);
    let crop = rendered.views[0].frame.images.crops[0].1.decode().unwrap();
    let pixel = |x: usize, y: usize| &crop.rgba[(y * 800 + x) * 4..(y * 800 + x + 1) * 4];
    assert!(pixel(45, 32)[..3].iter().all(|&v| v < 10));
    assert!(pixel(65, 32)[..3].iter().all(|&v| v > 245));
}

#[test]
fn telemetry_has_no_words_urls_selectors_labels_or_paths() {
    use std::io::Write;
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl Write for Log {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Log::default();
    let sink = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(move || sink.clone())
        .finish();
    let (mut session, mut rt) = fixture(true, 1);
    session.audio.transcript.as_mut().unwrap().text =
        "confidential https://example.org #selector /fixtures/path".into();
    tracing::subscriber::with_default(subscriber, || {
        finish(session, &mut rt, 1000, false);
    });
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("Slippy visual capture") && text.contains("bytes="));
    assert!(text.contains("http_ms=137"));
    for field in [
        "stop_wake_ms",
        "freeze_ms",
        "asr_ms",
        "encode_ms",
        "pack_ms",
        "seal_ms",
        "http_ms",
        "encode_hits",
        "encode_misses",
    ] {
        assert!(text.contains(&format!("{field}=")));
    }
    for forbidden in [
        "confidential",
        "example.org",
        "#selector",
        "Example",
        "/fixtures/path",
    ] {
        assert!(!text.contains(forbidden));
    }
}

#[test]
fn draining_keeps_future_motion_marks_and_escalation_even_out_of_order() {
    let queue = InputQueue::default();
    let sample = |ms| TimedInput {
        at: t(ms),
        event: Event::Move,
        point: [0., 0.],
    };
    queue.push(Input::Observe(sample(60)));
    queue.push(Input::Mark(Pin(1), t(10), t(50), Shape::Point([0., 0.])));
    queue.push(Input::Escalate(t(70)));
    queue.push(Input::Observe(sample(40)));
    assert!(matches!(queue.drain(t(40)).as_slices(), ([Input::Observe(s)], []) if s.at == t(40)));
    assert!(matches!(queue.drain(t(50)).front(), Some(Input::Mark(..))));
    assert_eq!(queue.drain(t(70)).len(), 2);
    assert!(queue.drain(t(80)).is_empty());
}

#[test]
fn silent_hold_review_never_dispatches_without_a_composer_note() {
    for (ms, cancel) in [(1000, false), (30_000, false), (6000, true)] {
        let (mut session, mut rt) = fixture(false, 1);
        if ms == 1000 {
            session.input(
                Input::Mark(Pin(2), t(400), t(500), Shape::Point([200., 40.])),
                t(ms),
                &mut |_| {},
            );
        }
        if cancel {
            rt.actions.push_back(Action::Undo);
        }
        rt.actions.push_back(Action::Send);
        assert!(matches!(
            finish(session, &mut rt, ms, cancel),
            VisualOutcome::SilentBoxesToComposer { .. }
        ));
        assert!(rt.seen.contains(&Status::Paused));
        assert!(rt.sent.is_empty());
    }
}

impl VisualHandle {
    pub(crate) fn fixture() -> Self {
        Self {
            shared: Arc::new(Shared::new(&spec())),
            inputs: Arc::default(),
            epoch: AccountEpoch(3),
        }
    }

    pub(crate) fn fixture_cutoff(&self) -> CaptureInstant {
        self.shared.stop.lock().unwrap().as_ref().unwrap().cutoff
    }

    pub(crate) fn fixture_submission(&self, start: CaptureInstant) -> SubmitPayload {
        let (mut session, mut rt) = fixture(true, 0);
        // Translate the HUD event clock to the fixture's one-second audio clip.
        let end = start + Duration::from_secs(1);
        session.spec.t0 = start;
        for input in self.inputs.drain(end) {
            session.input(input, end, &mut |_| {});
        }
        session.spec.t0 = t(0);
        assert!(matches!(
            finish(session, &mut rt, 1000, false),
            VisualOutcome::Sent(_)
        ));
        rt.sent.pop().unwrap()
    }
}

#[test]
fn scroll_and_typing_invalidate_pending_scans_before_and_after_the_first_frame() {
    let (mut session, _) = fixture(false, 0);
    let views = &mut session.views;
    let point = [-240., 60.];
    for (ms, event) in [(100, Event::Scroll), (120, Event::Typing)] {
        let pending = probe::Ready {
            job: views.job(point, None, false).unwrap(),
            at: std::time::Instant::now(),
            finished: t(ms),
            secure: vec![],
            page: None,
            element: None,
            changed: false,
        };
        views.observe(
            ms,
            TimedInput {
                at: t(ms),
                point,
                event,
            },
        );
        assert!(!views.accept(pending, ms + 1));
    }
}

fn chat_fixture() -> (Session<Frames>, Fake) {
    let (mut session, mut rt) = fixture(false, 0);
    session.spec.entry = VisualEntry::Chat;
    rt.shared = Arc::new(Shared::new(&session.spec));
    session.mode = Mode::Walk;
    session.views = ViewTracker::new(
        Geometry {
            bounds: [-400., 0., 400., 200.],
            size: [800, 400],
        },
        Mode::Walk,
    );
    session.audio = AudioCollector::new(t(0), mpsc::channel().1, Mode::Walk);
    (session, rt)
}

#[test]
fn first_draw_after_long_idle_keeps_only_the_onset_scene_and_starts_a_full_walk() {
    let (mut session, mut rt) = chat_fixture();
    assert!(rt.shared.hud.lock().unwrap().ready);
    session.views.change(0, Some(scene("Reading")));
    assert!(session.views.sample(&mut session.source, 0));
    session.views.change(20_000, Some(scene("1Password")));
    session.views.change(40_000, None);
    session.input(
        Input::Observe(TimedInput {
            at: t(44_000),
            point: [-200., 25.],
            event: Event::Click,
        }),
        t(44_000),
        &mut |_| panic!("idle click must not be registered"),
    );
    assert!(session.cap().is_none());
    let draw = TimedInput {
        at: t(45_000),
        point: [-200., 25.],
        event: Event::Draw,
    };
    assert!(session.drain_audio(&VecDeque::from([Input::Observe(draw)])));
    session.views.activate();
    session.input(Input::Observe(draw), t(45_000), &mut |_| {});
    assert_eq!(session.cap(), Some(t(165_000)));
    let calls = session.source.calls.load(Ordering::Relaxed);
    session.input(
        Input::Mark(
            Pin(1),
            t(45_000),
            t(45_500),
            Shape::Ink(vec![[-200., 25.], [-180., 60.]]),
        ),
        t(45_500),
        &mut |_| {},
    );
    assert_eq!(session.source.calls.load(Ordering::Relaxed), calls + 1);
    assert!(matches!(
        finish(session, &mut rt, 46_000, false),
        VisualOutcome::Sent(_)
    ));
    let text = &rt.sent[0].text;
    assert!(
        text.contains("Walk 1.0s") && text.contains("[#1] V1 ink 0.00-0.50s"),
        "{text}"
    );
    assert!(text.contains("Screen") && !text.contains("Reading") && !text.contains("private view"));
}

#[test]
fn idle_send_drops_the_preview_and_never_submits_it() {
    let (mut session, mut rt) = chat_fixture();
    session.views.change(0, None);
    assert!(session.views.sample(&mut session.source, 0));
    assert!(matches!(
        finish(session, &mut rt, 180_000, false),
        VisualOutcome::DroppedEmpty
    ));
    assert!(rt.sent.is_empty());
}

#[test]
fn typed_walkthrough_stages_drawings_without_dispatching_a_second_message() {
    let (mut session, mut rt) = chat_fixture();
    session.views.change(0, None);
    let mark = Input::Mark(Pin(1), t(100), t(300), Shape::Point([-100., 80.]));
    let mut batch = VecDeque::from([mark]);
    assert!(session.drain_audio(&batch));
    session.views.activate();
    session.input(batch.pop_front().unwrap(), t(400), &mut |_| {});
    rt.shared.stage.store(true, Ordering::Release);
    let VisualOutcome::SilentBoxesToComposer {
        text_context,
        attachments,
    } = finish(session, &mut rt, 500, false)
    else {
        panic!("expected context")
    };
    assert!(text_context.contains("[#1] V1"));
    assert!(!attachments.is_empty());
    assert!(rt.sent.is_empty());
}

#[test]
fn stills_recover_without_ax_and_leave_pixels_outside_the_window_visible() {
    struct Missing;
    impl FrameSource for Missing {
        fn frame(&mut self, _: u64) -> Option<RgbaFrame> {
            None
        }
    }
    let (mut session, _) = fixture(false, 0);
    let mut tiny = scene("Example");
    tiny.bounds = [-390., 10., 20., 20.];
    tiny.covered.push([-230., 60., 40., 60.]);
    session.views.change(100, Some(tiny));
    for ms in [100, 450] {
        assert!(!session.views.sample(&mut Missing, ms));
    }
    session.input(
        Input::Mark(Pin(1), t(500), t(550), Shape::Point([-200., 80.])),
        t(560),
        &mut |_| {},
    );
    let rendered = session.views.render(600);
    assert_eq!(rendered.missed, 0);
    let frame = &rendered.views.last().unwrap().frame;
    assert_eq!(frame.t_ms, 550);
    let image = frame.images.crops[0].1.decode().unwrap();
    assert!(
        image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[0] > 220)
            .count()
            > image.rgba.len() / 8
    );
}

#[test]
fn a_slow_still_cannot_move_onset_past_the_first_drawing_or_voice_block() {
    for (draw, expected) in [(44_940, 44_940), (45_040, 45_000)] {
        let (mut session, _) = chat_fixture();
        let (tx, rx) = mpsc::channel();
        session.audio = AudioCollector::new(t(0), rx, Mode::Walk);
        tx.send(CaptureAudio::Samples {
            samples: vec![0.1; 1600],
            sample_rate: 16_000,
            captured_through: t(45_100),
        })
        .unwrap();
        let batch = VecDeque::from([Input::Observe(TimedInput {
            at: t(draw),
            point: [-200., 25.],
            event: Event::Draw,
        })]);
        assert!(session.drain_audio(&batch));
        assert_eq!(session.audio.first_voice_ms(), Some(45_000));
        assert_eq!(session.cap(), Some(t(expected + 120_000)));
    }
}

#[test]
fn retrigger_waits_for_cancelled_capture_but_leaves_live_recordings_alone() {
    let shared = Shared::new(&spec());
    assert_eq!(shared.retire(), Err(StartError::Busy));
    assert!(shared.stop.lock().unwrap().is_none());
    shared.stop(t(100), true, None);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while shared.action.lock().unwrap().is_none() {
                std::thread::yield_now();
            }
            shared.hud.lock().unwrap().status = Status::Sealing;
            shared.released.notify_all();
        });
        assert_eq!(shared.retire(), Ok(()));
        assert_eq!(shared.hud.lock().unwrap().status, Status::Sealing);
    });
    for status in [Status::Grace, Status::Paused, Status::Failed, Status::Done] {
        let shared = Shared::new(&spec());
        shared.hud.lock().unwrap().status = status;
        assert_eq!(shared.retire(), Ok(()));
        assert!(shared.cancelled.load(Ordering::Acquire));
    }
}

#[test]
fn motion_and_clicks_never_freeze_a_view_or_consume_the_mark_budget() {
    let (mut session, _) = fixture(true, 0);
    let point = [-220., 80.];
    for (ms, event) in [(50, Event::Move), (220, Event::Move)]
        .into_iter()
        .chain((221..400).map(|ms| (ms, Event::Click)))
    {
        session.views.observe(
            ms,
            TimedInput {
                at: t(ms),
                point,
                event,
            },
        );
    }
    assert_eq!(session.views.marks(), 0);
    assert!(session.views.sample(&mut session.source, 450));
    assert!(
        session
            .views
            .mark(&mut session.source, Pin(1), 480, 500, Shape::Point(point))
            .is_some()
    );
    let rendered = session.views.render(600);
    let frame = &rendered.views[0].frame;
    assert_eq!(frame.t_ms, 450);
    assert_eq!(frame.marks.len(), 1);
    assert_eq!(frame.marks[0].pin, Pin(1));
    assert_eq!(rendered.missed, 0);
}

#[test]
fn stop_wakes_the_capture_worker_and_never_loses_an_early_stop() {
    let shared = Shared::new(&spec());
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            shared.wait_for_stop(Duration::from_secs(5));
            shared.wait_for_stop(Duration::from_secs(5));
            tx.send(()).unwrap();
        });
        shared.stop(t(100), false, None);
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
    });
}

#[test]
fn hud_wakes_once_per_status_change_outside_the_snapshot_lock() {
    let shared = Arc::new(Shared::new(&spec()));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let events = observed.clone();
    let read = shared.clone();
    set_hud_waker(Arc::new(move || {
        events
            .lock()
            .unwrap()
            .push(read.hud.try_lock().unwrap().status);
    }));
    for status in [
        Status::Sealing,
        Status::Paused,
        Status::Paused,
        Status::Sending,
        Status::Done,
    ] {
        shared.transition(status, |_| {});
    }
    assert_eq!(
        *observed.lock().unwrap(),
        [
            Status::Sealing,
            Status::Paused,
            Status::Sending,
            Status::Done
        ]
    );
}

#[test]
fn capture_dispatch_uses_the_final_destination_and_returns_the_receipt_thread() {
    let (session, mut rt) = fixture(true, 1);
    *rt.shared.destination.lock().unwrap() = SubmitDestination::NewDraft("capture".into());
    let result = finish(session, &mut rt, 1000, false);
    assert!(matches!(result,VisualOutcome::Sent(ts) if ts=="1700000000.000001"));
    assert!(matches!(&rt.sent[0].destination,SubmitDestination::NewDraft(id) if id=="capture"));
}
