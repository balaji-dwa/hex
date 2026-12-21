use super::*;
use crate::rune_ui::controls::MODAL;
use crate::rune_ui::labs::slippy::hud_tasks_view::{pending_shown, scroll_key};
use crate::rune_ui::offscreen;
use rune::{Env, Runtime, render::Gpu, text::TextSystem};

const SIZE: (f32, f32) = (980., 760.);
const SCENES: [&str; 5] = [
    "mac-slippy-hold",
    "mac-slippy-ribbon",
    "mac-slippy-inking",
    "mac-slippy-undo",
    "mac-slippy-chat-show",
];

fn runtime(scene: &str, dark: bool) -> Runtime<SlippyHud> {
    let mut rt = offscreen::runtime(
        capture_fixture(scene),
        |hud, cx| hud_view::view(hud, cx, |h| h),
        SIZE,
        Env {
            system_dark: dark,
            scale: 2.,
        },
        TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES),
    );
    rt.settle_all();
    rt.frame(0.);
    rt
}

fn click(rt: &mut Runtime<SlippyHud>, key: &str) {
    let (x, y) = rt.find(key).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.);
}

#[test]
fn slippy_capture_goldens() {
    let Ok(gpu) = Gpu::try_new(Gpu::instance(), None) else {
        assert!(
            std::env::var_os("HEX_REQUIRE_GPU").is_none(),
            "no GPU adapter"
        );
        return;
    };
    for scene in SCENES.into_iter().chain(["mac-slippy-hold-thread"]) {
        for (dark, theme) in [(true, "dark"), (false, "light")] {
            let name = format!("{scene}-{theme}");
            let mut rt = runtime(scene, dark);
            let pixels = offscreen::draw(&gpu, &mut rt, 1960, 1520);
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/golden/rune-{name}.png"));
            offscreen::compare_golden(&name, &path, 1960, 1520, &pixels).unwrap();
        }
    }
}

#[test]
fn only_hold_blocks_the_recorded_display() {
    for scene in SCENES {
        let rt = runtime(scene, true);
        let hits = rt.hit_regions();
        let covered = hits
            .iter()
            .any(|&[l, t, r, b]| l <= 0. && t <= 0. && r >= SIZE.0 && b >= SIZE.1);
        assert_eq!(covered, scene == "mac-slippy-hold", "{scene} {hits:?}");
        if !covered {
            assert!(
                hits.iter().all(|&[l, _, _, b]| l > SIZE.0 / 2. || b < 100.),
                "{scene} {hits:?}"
            );
        }
    }
}

#[test]
fn hold_box_tracks_each_drag_frame_even_when_the_pointer_reverses() {
    let mut rt = runtime("mac-slippy-hold", true);
    rt.pointer_down(300., 300.);
    rt.frame(0.);
    for (x, y, rect) in [
        (400., 390., [300., 300., 100., 90.]),
        (500., 430., [300., 300., 200., 130.]),
        (140., 180., [140., 180., 160., 120.]),
    ] {
        rt.pointer_move(x, y);
        rt.frame(1. / 60.);
        let frame = rt
            .elements()
            .into_iter()
            .find(|e| e.target == rect)
            .unwrap();
        assert_eq!(frame.rect, rect);
    }
}

#[test]
fn shield_drag_click_and_floating_cancel_are_separate_targets() {
    let mut rt = runtime("mac-slippy-hold", true);
    for distance in [3., 4.] {
        rt.pointer_down(60., 72.);
        rt.pointer_move(60. + distance, 72.);
        rt.pointer_up(60. + distance, 72.);
        rt.frame(0.);
        let Shape::Box(a, b) = rt.state.capture.marks.last().unwrap().shape else {
            panic!()
        };
        assert_eq!(a, [60., 72.]);
        assert_eq!(Mark::point(a, b), distance < 4.);
    }
    let tree = rt.accessibility_json().to_string();
    assert!(
        tree.contains("Highlight 1") && tree.contains("Cancel capture"),
        "{tree}"
    );
    click(&mut rt, "capture-cancel");
    assert_eq!(rt.state.mode, HudMode::Hidden);
    assert_eq!(rt.state.capture.marks.len(), 5);
}

#[test]
fn opening_a_live_walkthrough_focuses_the_composer_until_the_user_clicks_away() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    rt.update(|hud, tx| {
        hud.snapshot.threads_capable = true;
        hud.present(HudMode::Hidden, tx);
    });
    rt.frame(0.);
    rt.update(|hud, tx| {
        assert_eq!(hud.capture.phase, InputPhase::Walk(InkState::Off));
        hud.present(HudMode::Interactive, tx);
    });
    rt.frame(0.);
    assert_eq!(rt.presented_focus_key(), Some(COMPOSER));
    rt.key(KeyEvent {
        key: Key::Text("draft".into()),
        mods: rune::Mods::default(),
    });
    rt.frame(0.);
    assert_eq!(rt.state.draft().unwrap().text, "draft");
    rt.key(KeyEvent {
        key: Key::Command('k'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    rt.frame(0.);
    assert!(rt.find("conversation-rail").is_some());
    rt.update(|hud, tx| hud.on_focus(false, tx));
    rt.frame(0.);
    assert_eq!(rt.presented_focus_key(), None);
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert_eq!(rt.state.capture.phase, InputPhase::Walk(InkState::Off));
}

#[test]
fn tap_records_under_the_chat_and_close_discards_it_with_the_chat() {
    let mut rt = runtime("mac-slippy-chat-show", false);
    rt.update(|hud, _| hud.draft_mut().text = "draft".into());
    rt.update(|hud, tx| {
        hud.on_focus(true, tx);
        hud.on_focus(false, tx);
    });
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert!(rt.find(COMPOSER).is_some());
    // The walkthrough's controls sit in a short panel under the chat card,
    // not at the top or inside the composer; Send comes before Cancel.
    assert!(rt.find("slippy-capture").is_none());
    assert!(rt.find("capture-shield").is_none());
    assert!(rt.find("thread-header").is_none());
    let rect = |key: &str| {
        let el = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key));
        el.unwrap_or_else(|| panic!("{key}")).rect
    };
    let [chat_x, chat_y, chat_w, chat_h] = rect("slippy-hud-thread");
    let [bar_x, bar_y, bar_w, _] = rect("recording");
    assert_eq!((bar_x, bar_w), (chat_x, chat_w));
    assert_eq!(bar_y, chat_y + chat_h + 8.);
    let (field_x, field_y) = rt.find(COMPOSER).unwrap();
    assert!(field_y < bar_y && field_x > chat_x);
    let [send_x, send_y, ..] = rect("capture-send");
    let [cancel_x, cancel_y, ..] = rect("capture-cancel");
    assert!(send_x < cancel_x && send_y > bar_y && cancel_y > bar_y);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("Cancel capture")
    );
    assert_eq!(rt.state.capture.phase, InputPhase::Walk(InkState::Off));
    assert_eq!(rt.state.draft().unwrap().text, "draft");
    // The ✕ is invisible at rest yet stays in the accessibility tree, and
    // shows once the pointer is over the card.
    assert!(!rt.state.chat_hovered);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("\"name\":\"Close\"")
    );
    let (x, y) = rt.find("close").unwrap();
    rt.pointer_move(x, y);
    rt.frame(0.);
    assert!(rt.state.chat_hovered);
    click(&mut rt, "close");
    assert_eq!(rt.state.mode, HudMode::Hidden);
    assert_eq!(rt.state.capture.phase, InputPhase::Idle);
    let mut undo = runtime("mac-slippy-undo", true);
    click(&mut undo, "capture-undo");
    assert_eq!(undo.state.capture.phase, InputPhase::Idle);
    assert!(undo.find("capture-discard").is_some());
    assert!(undo.find("capture-send").is_some());
    click(&mut undo, "capture-discard");
    assert_eq!(undo.state.mode, HudMode::Hidden);
}

#[test]
fn composer_cancel_discards_the_walkthrough_and_keeps_the_chat() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    rt.update(|hud, _| hud.draft_mut().text = "keep typing".into());
    click(&mut rt, "capture-cancel");
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert_eq!(rt.state.capture.phase, InputPhase::Idle);
    assert_eq!(rt.state.capture.job, SettledJob::None);
    assert!(rt.state.capture.marks.is_empty());
    assert!(rt.find("recording").is_none());
    assert!(rt.find("capture-undo").is_none());
    assert!(rt.find(COMPOSER).is_some());
    assert_eq!(rt.state.draft().unwrap().text, "keep typing");
}

#[test]
fn a_typed_message_discards_the_walkthrough() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    rt.update(|hud, _| hud.draft_mut().text = "Just text".into());
    assert!(rt.state.can_send());
    rt.update(|hud, tx| hud.send(tx));
    rt.frame(0.);
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert_eq!(rt.state.capture.phase, InputPhase::Idle);
    assert!(rt.state.capture.staged.is_none());
    assert!(!rt.state.sending());
    assert!(rt.find("recording").is_none());
    assert!(rt.find("slippy-capture").is_none());
}

#[test]
fn silent_context_needs_a_note_and_can_be_removed_or_revoked() {
    let mut rt = runtime("mac-slippy-chat-show", false);
    let cancelled = Arc::new(AtomicBool::new(false));
    rt.update(|hud, _| {
        hud.capture.phase = InputPhase::Idle;
        hud.capture.ready = false;
        hud.capture.job = SettledJob::Ready;
        hud.capture.epoch = Some(AccountEpoch(12));
        hud.capture.generation = 7;
        hud.capture.staged = Some(Context {
            text: "[Hex · Hold 3.4s · ctx 1]".into(),
            attachments: vec![Attachment {
                name: "01.webp",
                mime_type: "image/webp",
                raw: vec![1, 2, 3],
            }],
            last_send: None,
            cancelled: cancelled.clone(),
        });
    });
    rt.settle_all();
    rt.frame(0.);
    assert!(!rt.state.can_send());
    let c = &mut rt.state.capture;
    assert!(c.valid_for(Some(AccountEpoch(12)), 7));
    assert!(!c.valid_for(Some(AccountEpoch(13)), 7));
    assert!(!c.valid_for(Some(AccountEpoch(12)), 8));
    assert!(!c.valid_for(None, 7));
    let staged = c.staged.as_mut().unwrap();
    assert!(staged.payload("   ").is_err());
    let pack = staged.payload("Check this").unwrap();
    assert!(matches!(pack.destination, SubmitDestination::Primary));
    assert_eq!(pack.text, "Check this\n\n[Hex · Hold 3.4s · ctx 1]");
    assert_eq!(pack.files[0].raw, [1, 2, 3]);
    assert!(rt.find("visual-context").is_some());
    click(&mut rt, "remove-context");
    assert!(rt.state.capture.staged.is_none());
    assert!(cancelled.load(Ordering::Acquire));
}

#[test]
fn retry_after_ambiguous_send_reuses_only_the_unchanged_visual_draft_key() {
    let stage = |byte| {
        Context::new(
            "ctx".into(),
            vec![Attachment {
                name: "01.webp",
                mime_type: "image/webp",
                raw: vec![byte],
            }],
        )
    };
    let mut draft = stage(1);
    let key = draft.payload("note").unwrap().idempotency_key.unwrap();
    assert_eq!(
        draft.payload(" note ").unwrap().idempotency_key.unwrap(),
        key
    );
    let edited = draft.payload("edited").unwrap().idempotency_key.unwrap();
    assert_ne!(edited, key);
    assert_ne!(
        stage(2).payload("edited").unwrap().idempotency_key.unwrap(),
        edited
    );
}

fn attach_recording(hud: &mut SlippyHud) {
    let frame = [-400., 0., 400., 200.];
    hud.capture.display = Some(hud_insets::DisplayMetrics {
        id: 1,
        frame,
        visible: frame,
    });
    hud.capture.marks.clear();
    hud.capture.active = None;
    hud.capture.handle = Some(VisualHandle::fixture());
}

#[test]
fn dwell_before_a_box_preserves_highlight_one_in_hud_and_submission() {
    let mut rt = runtime("mac-slippy-hold", true);
    rt.update(|hud, _| attach_recording(hud));
    let start = CaptureInstant::now()
        .checked_sub(Duration::from_millis(400))
        .unwrap();
    for ms in [75, 250] {
        rt.state
            .capture
            .handle
            .as_ref()
            .unwrap()
            .observe(visual::TimedInput {
                at: start + Duration::from_millis(ms),
                point: [-120., 85.],
                event: Event::Move,
            });
    }
    rt.pointer_down(60., 70.);
    rt.pointer_move(110., 105.);
    rt.pointer_up(110., 105.);
    rt.frame(0.);
    assert!(rt.accessibility_json().to_string().contains("Highlight 1"));
    let capture = &rt.state.capture;
    assert_eq!(capture.marks[0].pin, Pin(1));
    let pack = capture.handle.as_ref().unwrap().fixture_submission(start);
    assert!(pack.text.contains("[#1] V1 box"), "{}", pack.text);
    assert!(!pack.text.contains("dwell"));
    assert!(!pack.text.contains("#129"));
}

#[test]
fn escape_lifts_ink_and_commits_the_stroke_on_its_current_view() {
    let mut hud = capture_fixture("mac-slippy-inking");
    attach_recording(&mut hud);
    hud.capture.ink = Some(VisualInk::new(
        hud.capture.display.unwrap().frame,
        CaptureInstant::ZERO,
    ));
    let telemetry = crate::capture_host::ink_source().unwrap().telemetry;
    let mut machine = HudGestureMachine::new();
    machine.phase = hud.capture.phase;
    let at = |ms| CaptureInstant::ZERO + Duration::from_millis(ms);
    input::listen(Some(machine.phase));
    input::arm(&machine);
    for ms in [100, 101, 102, 200, 400] {
        input::observe_pointer(at(ms), [-340. + ms as f32 / 10., 70.], Event::Move, None);
    }
    let (disposition, action) = machine.event(TapEvent::Key {
        at: at(300),
        code: 53,
        down: true,
        repeat: false,
        option_down: false,
        fn_down: false,
        shift_down: true,
        other_mods: false,
    });
    assert_eq!(disposition, TapDisposition::Swallow);
    input::arm(&machine);
    hud.apply_action(action.unwrap(), &mut Tx::default());
    let future = input::samples(at(400));
    input::listen(None);
    assert_eq!(future.len(), 1);
    assert_eq!(future[0].sample.at, at(400));
    assert_eq!(hud.capture.phase, InputPhase::Walk(InkState::UntilShiftUp));
    assert!(hud.capture.active.is_none());
    assert!(!telemetry.shift_held.load(Ordering::Acquire));
    assert!(telemetry.live_ink.lock().unwrap().is_none());
    assert_eq!(*telemetry.pointer_screen.lock().unwrap(), [-320., 70.]);
    assert_eq!(telemetry.strokes.lock().unwrap().len(), 1);
    let Shape::Ink(points) = &hud.capture.marks[0].shape else {
        panic!()
    };
    assert_eq!(points.len(), 2);
    assert!((points[0][0] - 70.).abs() < 0.1);
    assert!((points[1][0] - 80.).abs() < 0.1);
    assert_eq!(hud.capture.marks[0].generation, hud.capture.view);
    let pack = hud
        .capture
        .handle
        .as_ref()
        .unwrap()
        .fixture_submission(at(0));
    assert!(pack.text.contains("[#1] V1 ink"), "{}", pack.text);
}

#[test]
fn hardware_key_up_cannot_cut_off_a_box_already_completed_on_the_shield() {
    let mut rt = runtime("mac-slippy-hold", true);
    rt.update(|hud, _| attach_recording(hud));
    rt.pointer_down(60., 70.);
    rt.pointer_move(120., 100.);
    let key_up = CaptureInstant::now();
    rt.pointer_up(120., 100.);
    rt.frame(0.);
    let committed = rt.state.capture.last_mark_at.unwrap();
    rt.update(|hud, tx| {
        hud.apply_action(
            HudAction::Stop {
                at: key_up,
                cancel: false,
            },
            tx,
        );
    });
    let handle = rt.state.capture.handle.as_ref().unwrap();
    assert_eq!(handle.fixture_cutoff(), committed);
}

#[test]
fn a_box_finished_before_the_presentation_callback_uses_the_first_frame() {
    let mut rt = runtime("mac-slippy-hold", true);
    rt.update(|hud, _| {
        attach_recording(hud);
        hud.capture.handle = None;
    });
    rt.pointer_down(60., 70.);
    rt.pointer_move(120., 100.);
    rt.pointer_up(120., 100.);
    rt.frame(0.);
    let start = CaptureInstant::now();
    rt.state.capture.attach(VisualHandle::fixture(), start);
    let pack = rt
        .state
        .capture
        .handle
        .as_ref()
        .unwrap()
        .fixture_submission(start);
    assert!(
        pack.text.contains("[#1] V1 box 0.00-0.00s"),
        "{}",
        pack.text
    );
}

#[test]
fn walk_uses_annotates_capped_path_and_discards_tiny_strokes() {
    let t0 = CaptureInstant::now();
    let mut ink = VisualInk::new([-400., 50., 400., 200.], t0);
    let telemetry = crate::capture_host::ink_source().unwrap().telemetry;
    assert!(!telemetry.start_glow.load(Ordering::Acquire));
    ink.tip(Some([-350., 80.]));
    assert!(telemetry.shift_held.load(Ordering::Acquire));
    assert_eq!(*telemetry.pointer_screen.lock().unwrap(), [-350., 80.]);
    for ms in 0..2500 {
        ink.draw(
            t0 + Duration::from_millis(ms),
            [-350. + (ms % 10) as f32 * 3., 80.],
        );
    }
    let path = ink.lift(t0 + Duration::from_secs(3)).unwrap();
    let expected: Vec<_> = telemetry.strokes.lock().unwrap()[0]
        .normalized_points()
        .into_iter()
        .map(|[x, y]| [x * 400., y * 200.])
        .collect();
    assert_eq!(path.len(), 2400);
    assert_eq!(path, expected);
    ink.draw(t0 + Duration::from_secs(4), [-340., 90.]);
    ink.draw(t0 + Duration::from_secs(4), [-337., 90.]);
    assert!(ink.lift(t0 + Duration::from_secs(5)).is_none());
    ink.draw(t0 + Duration::from_secs(6), [-340., 90.]);
    drop(ink);
    assert!(!telemetry.shift_held.load(Ordering::Acquire));
    assert!(telemetry.live_ink.lock().unwrap().is_none());
    assert!(crate::capture_host::ink_source().is_none());
}

fn rect(rt: &Runtime<SlippyHud>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{key}"))
        .rect
}

fn drag(rt: &mut Runtime<SlippyHud>, key: &str, dx: f32, dy: f32) {
    // The view reads the viewport's height a frame after it lays out.
    rt.frame(0.);
    rt.frame(0.);
    let (x, y) = rt.find(key).unwrap();
    rt.pointer_down(x, y);
    rt.frame(0.);
    rt.pointer_move(x + dx / 2., y + dy / 2.);
    rt.frame(1. / 60.);
    rt.pointer_move(x + dx, y + dy);
    rt.frame(1. / 60.);
    rt.pointer_up(x + dx, y + dy);
    rt.frame(0.);
}

#[test]
fn tap_send_floats_the_take_into_the_open_chat() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    click(&mut rt, "capture-send");
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert!(rt.state.capture.hint.is_none());
    assert!(rt.find("recording").is_none());
    assert!(rt.find("capture-panel").is_none());
    assert!(rt.find(COMPOSER).is_some());
    rt.settle_all();
    rt.frame(0.);
    let [tx, ty, tw, th] = rect(&rt, "slippy-hud-thread");
    let [bx, by, bw, bh] = rect(&rt, "message-optimistic-visual");
    assert!(bx > tx && by > ty && bx + bw < tx + tw && by + bh < ty + th);
    let tree = rt.accessibility_json().to_string();
    assert!(tree.contains("Screen recording · 00:12"), "{tree}");
    assert!(tree.contains("Sending…"), "{tree}");
    assert!(!tree.contains("Sent to Slippy"), "{tree}");
    // A failure brings the take's panel back under the chat to retry.
    rt.update(|hud, _| {
        hud.capture.job = SettledJob::Failed;
        hud.capture.inline = None;
    });
    rt.frame(0.);
    assert!(rt.find("capture-panel").is_some());
    assert!(rt.find("message-optimistic-visual").is_none());
}

#[test]
fn resize_handles_widen_the_chat_and_its_capture_panel_together() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    assert_eq!(rect(&rt, "slippy-hud-thread")[2], 368.);
    drag(&mut rt, "resize-w", -100., 0.);
    let [chat_x, _, chat_w, h0] = rect(&rt, "slippy-hud-thread");
    let [bar_x, _, bar_w, _] = rect(&rt, "recording");
    assert_eq!(chat_w, 468.);
    assert_eq!((bar_x, bar_w), (chat_x, chat_w));
    assert_eq!(rt.state.bubble_max_w(), 376.);
    // A corner grows both ways; the top edge follows the pointer because
    // the centred panel grows at both ends.
    drag(&mut rt, "resize-nw", -40., -30.);
    let [_, _, w2, h2] = rect(&rt, "slippy-hud-thread");
    assert_eq!(w2, 508.);
    assert!((h2 - (h0 + 60.)).abs() < 1., "{h0} -> {h2}");
    assert!(rt.state.scroll_height().is_some());
    // The widest panel stops at its limit.
    drag(&mut rt, "resize-w", -900., 0.);
    assert_eq!(rect(&rt, "slippy-hud-thread")[2], 680.);
    assert!(rt.find("close").is_some());
}

#[test]
fn a_resized_chat_fits_a_smaller_display_and_restores_its_size_on_return() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    drag(&mut rt, "resize-nw", -900., -900.);
    let wide = rt.state.panel_width();
    let tall = rt.state.scroll_height().unwrap();
    rt.set_viewport((560., 480.), 2.);
    rt.settle_all();
    rt.frame(0.);
    let [x, y, w, _] = rect(&rt, "slippy-hud-thread");
    let [bar_x, bar_y, bar_w, bar_h] = rect(&rt, "recording");
    assert_eq!(rt.state.panel_width(), 560. - 2. * MODAL.margin - 48.);
    assert_eq!((x, w), (bar_x, bar_w));
    assert!(y >= rt.state.insets.top + MODAL.margin);
    assert!(bar_y + bar_h <= 480. - MODAL.margin);
    assert!(rt.state.scroll_height().unwrap() < tall);
    click(&mut rt, "capture-cancel");
    rt.update(|hud, tx| hud.close(tx));
    rt.set_viewport(SIZE, 2.);
    rt.update(|hud, tx| hud.open(tx));
    rt.settle_all();
    rt.frame(0.);
    assert_eq!(rt.state.panel_width(), wide);
    assert_eq!(rt.state.scroll_height(), Some(tall));
}

#[test]
fn a_voice_only_send_keeps_the_composer_and_survives_focus_loss() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    rt.update(|hud, _| {
        hud.capture.marks.clear();
        hud.snapshot.selection = None;
    });
    rt.frame(0.);
    click(&mut rt, "capture-send");
    assert_eq!(rt.state.pending_visual(), Some("Screen recording · 00:12"));
    rt.update(|hud, tx| hud.on_focus(true, tx));
    rt.frame(0.);
    rt.key(KeyEvent {
        key: Key::Text("Next question".into()),
        mods: rune::Mods::default(),
    });
    rt.frame(0.);
    assert_eq!(rt.state.draft().unwrap().text, "Next question");
    rt.update(|hud, tx| {
        hud.snapshot.selection = Some(hud.snapshot.tasks[0].ts.clone());
        hud.on_focus(false, tx);
    });
    rt.frame(0.);
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert_eq!(rt.state.draft().unwrap().text, "Next question");
    assert_eq!(rt.state.capture.job, SettledJob::InFlight);
    click(&mut rt, "close");
    assert!(rt.state.pending_visual().is_none());
    assert_eq!(rt.state.capture.job, SettledJob::InFlight);
}

#[test]
fn the_snapshot_can_replace_the_bubble_before_the_worker_finishes() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    click(&mut rt, "capture-send");
    rt.update(|hud, _| {
        hud.snapshot.visual_writes += 1;
        let detail = hud.snapshot.detail.as_mut().unwrap().as_mut().unwrap();
        detail.messages.push(slippy::Message {
            seq: None,
            ts: "1800000003.000000".into(),
            role: slippy::Role::User,
            text: "Submitted walkthrough".into(),
            files: vec![],
        });
    });
    rt.settle_all();
    rt.frame(0.);
    assert!(rt.find("message-1800000003.000000").is_some());
    assert!(rt.find("message-optimistic-visual").is_none());
    assert!(rt.find("capture-panel").is_none());
}

#[test]
fn resizing_a_long_chat_keeps_the_newest_message_visible_and_the_scrollbar_clear() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    click(&mut rt, "capture-cancel");
    rt.update(|hud, _| {
        let detail = hud.snapshot.detail.as_mut().unwrap().as_mut().unwrap();
        detail.messages[0].text = "Wrapping descenders gypq ".repeat(100);
    });
    rt.settle_all();
    rt.frame(0.);
    drag(&mut rt, "resize-s", 0., -200.);
    let key = scroll_key(&rt.state);
    let [x, y, w, h] = rect(&rt, &key);
    assert_eq!(rt.scroll_at_bottom(&key), Some(true));
    let [_, last_y, _, last_h] = rect(&rt, "message-1800000001.000001");
    assert!(last_y >= y && last_y + last_h <= y + h);
    for key in ["resize-n", "resize-w", "resize-nw", "resize-sw", "resize-s"] {
        let [left, top, width, _] = rect(&rt, key);
        assert!(left + width <= x + w - 12. || top >= y + h, "{key}");
    }
    assert!(rt.scroll_max_f64(&key).unwrap().1 > 150.);
    rt.wheel(x + w - 12., y + h / 2., 150.);
    rt.frame(1. / 60.);
    assert_eq!(rt.scroll_at_bottom(&key), Some(false));
    assert_eq!(rt.state.panel_width(), w);
    click(&mut rt, "close");
    assert_eq!(rt.state.mode, HudMode::Hidden);
}

fn send_pending(hud: &mut SlippyHud, text: &str, visual: bool) {
    hud.pending.insert(
        hud.snapshot.target.clone(),
        Submission {
            visual,
            text: text.into(),
            response: std::sync::mpsc::channel().1,
        },
    );
}

#[test]
fn record_reopens_a_walkthrough_after_one_is_discarded() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    assert!(rt.find("capture-record").is_none());
    click(&mut rt, "capture-cancel");
    assert!(rt.find("recording").is_none());
    let [record_x, record_y, record_w, record_h] = rect(&rt, "capture-record");
    let [send_x, send_y, _, send_h] = rect(&rt, "slippy-hud-send");
    let [row_x, row_y, row_w, row_h] = rect(&rt, "input-row");
    assert_eq!((record_w, record_h), (26., 26.));
    assert_eq!(record_x + record_w + 6., send_x);
    assert_eq!(record_y + record_h, send_y + send_h);
    assert!(record_x > row_x && send_x < row_x + row_w);
    assert!(record_y > row_y && record_y + record_h < row_y + row_h);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("\"name\":\"Record screen\"")
    );
    click(&mut rt, "capture-record");
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert_eq!(rt.state.capture.phase, InputPhase::Walk(InkState::Off));
    assert!(rt.find("recording").is_some());
    assert!(rt.find("capture-cancel").is_some());
    assert!(rt.find("capture-record").is_none());
    // Sending floats the take into the chat; Record returns once it lands.
    click(&mut rt, "capture-send");
    assert!(rt.find("capture-record").is_none());
    rt.update(|hud, _| {
        hud.capture.inline = None;
        hud.capture.job = SettledJob::None;
    });
    rt.frame(0.);
    assert!(rt.find("capture-record").is_some());
}

#[test]
fn record_hides_while_a_take_is_live_or_staged_and_without_the_lab() {
    let mut rt = runtime("mac-slippy-chat-show", false);
    click(&mut rt, "capture-cancel");
    assert!(rt.find("capture-record").is_some());
    rt.update(|hud, _| {
        hud.capture.staged = Some(Context::new("ctx".into(), Vec::new()));
        hud.capture.job = SettledJob::Ready;
    });
    rt.frame(0.);
    assert!(rt.find("visual-context").is_some());
    assert!(rt.find("capture-record").is_none());
    rt.update(|hud, tx| hud.control(Control::Record, tx));
    assert!(!rt.state.capture.phase.live());
    rt.update(|hud, _| {
        hud.remove_context();
        hud.fixture_capture = false;
    });
    rt.frame(0.);
    assert!(rt.find("capture-record").is_none());
    rt.update(|hud, tx| hud.control(Control::Record, tx));
    assert!(!rt.state.capture.phase.live());
    // A typed send in flight disables Record rather than hiding it.
    rt.update(|hud, _| {
        hud.fixture_capture = true;
        send_pending(hud, "Typed", false);
    });
    rt.frame(0.);
    let record = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("capture-record"))
        .unwrap();
    assert!(record.disabled);
    rt.update(|hud, tx| hud.control(Control::Record, tx));
    assert!(!rt.state.capture.phase.live());
}

#[test]
fn a_visual_note_echoed_with_its_context_drops_the_optimistic_bubble() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    click(&mut rt, "capture-cancel");
    rt.update(|hud, _| send_pending(hud, "Check this", true));
    rt.settle_all();
    rt.frame(0.);
    assert_eq!(pending_shown(&rt.state), Some("Check this"));
    assert!(rt.find("message-optimistic").is_some());
    rt.update(|hud, _| {
        let detail = hud.snapshot.detail.as_mut().unwrap().as_mut().unwrap();
        detail.messages.push(slippy::Message {
            seq: None,
            ts: "1800000003.000000".into(),
            role: slippy::Role::User,
            text: "Check this\n\n[Hex · Hold 3.4s · ctx 1]\nInspect the images.".into(),
            files: vec![],
        });
    });
    rt.settle_all();
    rt.frame(0.);
    assert_eq!(pending_shown(&rt.state), None);
    assert!(rt.find("message-optimistic").is_none());
    assert!(rt.find("message-1800000003.000000").is_some());
    // A typed message only matches itself, and a note only its own context.
    rt.update(|hud, _| send_pending(hud, "Check this", false));
    assert_eq!(pending_shown(&rt.state), Some("Check this"));
    rt.update(|hud, _| send_pending(hud, "Check", true));
    assert_eq!(pending_shown(&rt.state), Some("Check"));
}

#[test]
fn focus_loss_after_cancelling_walkthrough_keeps_chat_open() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    rt.update(|hud, tx| hud.on_focus(true, tx));
    rt.frame(0.);
    click(&mut rt, "capture-cancel");
    assert_eq!(rt.state.capture.phase, InputPhase::Idle);

    // Clicking outside after the walkthrough ends must keep the chat open.
    rt.update(|hud, tx| hud.on_focus(false, tx));
    rt.frame(0.);
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert_eq!(rt.presented_focus_key(), None);
}

fn arm_walk(phase: InputPhase) {
    let mut machine = HudGestureMachine::new();
    machine.phase = phase;
    input::arm(&machine);
}

#[test]
fn walk_shift_down_drains_immediate_motion_without_waiting_for_poll() {
    let mut hud = capture_fixture("mac-slippy-chat-show");
    attach_recording(&mut hud);
    let at = |ms| CaptureInstant::ZERO + Duration::from_millis(ms);
    hud.capture.ink = Some(VisualInk::new(hud.capture.display.unwrap().frame, at(0)));
    let telemetry = crate::capture_host::ink_source().unwrap().telemetry;
    input::listen(Some(InputPhase::Walk(InkState::Off)));

    // Pointer was already moving before Shift (t=90) and kept moving right as
    // Shift engaged (t=105, t=115) before the HUD thread ran apply_action.
    arm_walk(InputPhase::Walk(InkState::Off));
    input::observe_pointer(at(90), [-340., 70.], Event::Move, None);
    arm_walk(InputPhase::Walk(InkState::Down));
    input::observe_pointer(at(105), [-330., 70.], Event::Move, None);
    input::observe_pointer(at(115), [-310., 70.], Event::Move, None);

    hud.apply_action(
        HudAction::Change(InputPhase::Walk(InkState::Down), at(100)),
        &mut Tx::default(),
    );

    // Post-Shift motion must already be drawn in forward order and drained.
    let remaining = input::samples(at(120));
    input::listen(None);
    assert!(
        remaining.is_empty(),
        "post-Shift samples were left queued instead of drawn immediately: {} remaining",
        remaining.len()
    );
    assert!(
        hud.capture.active.is_some(),
        "expected an active ink mark immediately from post-Shift motion"
    );
    let live = telemetry.live_ink.lock().unwrap();
    let pts: Vec<_> = live
        .as_ref()
        .expect("expected Annotate's shared ink overlay to have live ink immediately")
        .normalized_points()
        .into_iter()
        .map(|[x, _]| x * 400.)
        .collect();
    assert_eq!(pts.len(), 2, "{pts:?}");
    assert!((pts[0] - 70.).abs() < 0.2, "{pts:?}");
    assert!((pts[1] - 90.).abs() < 0.2, "{pts:?}");
}

#[test]
fn walk_rapid_shift_repress_keeps_separate_strokes_and_respects_release_boundary() {
    let mut hud = capture_fixture("mac-slippy-chat-show");
    attach_recording(&mut hud);
    let at = |ms| CaptureInstant::ZERO + Duration::from_millis(ms);
    hud.capture.ink = Some(VisualInk::new(hud.capture.display.unwrap().frame, at(0)));
    input::listen(Some(InputPhase::Walk(InkState::Off)));

    // Down #1 -> Move -> Up #1 -> Gap Move -> Down #2 -> Move -> Up #2,
    // all queued before Rune processes the first Down action.
    arm_walk(InputPhase::Walk(InkState::Down));
    input::observe_pointer(at(105), [-330., 70.], Event::Move, None);
    input::observe_pointer(at(108), [-310., 70.], Event::Move, None);
    arm_walk(InputPhase::Walk(InkState::Off));
    input::observe_pointer(at(115), [-260., 70.], Event::Move, None);
    arm_walk(InputPhase::Walk(InkState::Down));
    input::observe_pointer(at(125), [-220., 90.], Event::Move, None);
    input::observe_pointer(at(128), [-180., 90.], Event::Move, None);
    arm_walk(InputPhase::Walk(InkState::Off));
    input::observe_pointer(at(135), [-100., 90.], Event::Move, None);

    // Even if a poll drains before any Change action runs, strokes stay distinct
    // and post-release motion never becomes ink.
    hud.capture.drain(at(140));
    hud.apply_action(
        HudAction::Change(InputPhase::Walk(InkState::Down), at(100)),
        &mut Tx::default(),
    );
    hud.apply_action(
        HudAction::Change(InputPhase::Walk(InkState::Off), at(110)),
        &mut Tx::default(),
    );
    hud.apply_action(
        HudAction::Change(InputPhase::Walk(InkState::Down), at(120)),
        &mut Tx::default(),
    );
    hud.apply_action(
        HudAction::Change(InputPhase::Walk(InkState::Off), at(130)),
        &mut Tx::default(),
    );
    input::listen(None);
    assert_eq!(hud.capture.marks.len(), 2);
    let Shape::Ink(first) = &hud.capture.marks[0].shape else {
        panic!("expected first ink mark");
    };
    let Shape::Ink(second) = &hud.capture.marks[1].shape else {
        panic!("expected second ink mark");
    };
    assert_eq!(first.len(), 2, "{first:?}");
    assert!((first[0][0] - 70.).abs() < 0.2 && (first[1][0] - 90.).abs() < 0.2);
    assert_eq!(second.len(), 2, "{second:?}");
    assert!((second[0][0] - 180.).abs() < 0.2 && (second[1][0] - 220.).abs() < 0.2);
}

#[test]
fn walk_startup_preserves_complete_stroke_and_clamps_to_t0() {
    let mut hud = capture_fixture("mac-slippy-chat-show");
    attach_recording(&mut hud);
    hud.capture.handle = None;
    let at = |ms| CaptureInstant::ZERO + Duration::from_millis(ms);
    input::listen(Some(InputPhase::Walk(InkState::Off)));

    // Pre-Shift move, complete Shift stroke, and Shift release all happen
    // before capture startup attaches with t0 = 150ms.
    arm_walk(InputPhase::Walk(InkState::Off));
    input::observe_pointer(at(90), [-360., 70.], Event::Move, None);
    arm_walk(InputPhase::Walk(InkState::Down));
    hud.apply_action(
        HudAction::Change(InputPhase::Walk(InkState::Down), at(100)),
        &mut Tx::default(),
    );
    input::observe_pointer(at(105), [-330., 70.], Event::Move, None);
    input::observe_pointer(at(115), [-310., 70.], Event::Move, None);
    arm_walk(InputPhase::Walk(InkState::Off));
    hud.apply_action(
        HudAction::Change(InputPhase::Walk(InkState::Off), at(120)),
        &mut Tx::default(),
    );

    let t0 = at(150);
    hud.capture.attach(VisualHandle::fixture(), t0);
    hud.capture.ink = Some(VisualInk::new(hud.capture.display.unwrap().frame, t0));
    hud.capture.drain(at(160));
    if let Some(active_gen) = hud.capture.active_ink_gen
        && active_gen != input::ink_gen()
    {
        hud.capture.commit(t0);
    }
    input::listen(None);

    assert_eq!(hud.capture.marks.len(), 1);
    assert_eq!(hud.capture.marks[0].at, t0);
    let Shape::Ink(points) = &hud.capture.marks[0].shape else {
        panic!("expected committed startup ink mark");
    };
    assert_eq!(points.len(), 2, "{points:?}");
    assert!((points[0][0] - 70.).abs() < 0.2 && (points[1][0] - 90.).abs() < 0.2);
    let pack = hud.capture.handle.as_ref().unwrap().fixture_submission(t0);
    assert!(pack.text.contains("[#1] V1 ink"), "{}", pack.text);

    // A still-held startup Shift stroke (even while HUD phase is still stale Off)
    // and an in-progress Hold box must never be prematurely committed on attach.
    let mut live_hud = capture_fixture("mac-slippy-chat-show");
    attach_recording(&mut live_hud);
    live_hud.capture.handle = None;
    input::listen(Some(InputPhase::Walk(InkState::Off)));
    arm_walk(InputPhase::Walk(InkState::Down));
    input::observe_pointer(at(205), [-330., 70.], Event::Move, None);
    input::observe_pointer(at(215), [-310., 70.], Event::Move, None);
    live_hud.capture.attach(VisualHandle::fixture(), at(220));
    live_hud.capture.ink = Some(VisualInk::new(
        live_hud.capture.display.unwrap().frame,
        at(220),
    ));
    live_hud.capture.drain(at(225));
    if let Some(active_gen) = live_hud.capture.active_ink_gen
        && active_gen != input::ink_gen()
    {
        live_hud.capture.commit(at(220));
    }
    input::listen(None);
    assert!(live_hud.capture.marks.is_empty());
    assert!(live_hud.capture.active.is_some());
}

#[test]
fn rail_filter_and_rename_stay_visible_while_holding_shift_during_walk() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    rt.update(|hud, tx| {
        hud.snapshot.threads_capable = true;
        hud.toggle_rail(tx);
    });
    rt.frame(0.);
    assert!(rt.find("conversation-rail").is_some());
    rt.update(|hud, _| {
        hud.rail.filter.focused = true;
        hud.capture.phase = InputPhase::Walk(InkState::Down);
    });
    rt.frame(0.);
    assert!(rt.find("conversation-rail").is_some());

    rt.update(|hud, tx| {
        hud.rail.filter.focused = false;
        let task = hud.snapshot.tasks[0].clone();
        hud.rename(task, tx);
    });
    rt.frame(0.);
    assert!(rt.find("conversation-rail").is_some());
}

#[path = "hud_drag_tests.rs"]
mod drag_tests;
