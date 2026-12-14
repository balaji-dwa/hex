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
    for scene in SCENES {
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
    hud.apply_action(action.unwrap(), &mut Tx::default());
    let future = input::samples(at(400));
    input::listen(None);
    assert_eq!(future.len(), 1);
    assert_eq!(future[0].at, at(400));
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
    hud.pending = Some(Submission {
        visual,
        target: hud.draft_target().cloned(),
        text: text.into(),
        response: std::sync::mpsc::channel().1,
    });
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

/// Presses at `at`, moves by `(dx, dy)` over two frames and releases,
/// checking the chat and its capture panel follow the pointer each frame.
fn move_stack(rt: &mut Runtime<SlippyHud>, (x, y): (f32, f32), dx: f32, dy: f32) {
    rt.frame(0.);
    rt.frame(0.);
    let chat = rect(rt, "slippy-hud-thread");
    let bar = rect(rt, "recording");
    rt.pointer_down(x, y);
    rt.frame(0.);
    for f in [0.5, 1.] {
        rt.pointer_move(x + dx * f, y + dy * f);
        rt.frame(0.);
        assert!(rt.state.dragging_panel());
        assert_eq!(rt.cursor(), rune::Cursor::Grabbing);
        for (key, [l, t, w, h]) in [("slippy-hud-thread", chat), ("recording", bar)] {
            assert_eq!(
                rect(rt, key),
                [l + dx * f, t + dy * f, w, h],
                "{key} at {f}"
            );
        }
    }
    rt.pointer_up(x + dx, y + dy);
    rt.frame(0.);
    assert!(!rt.state.dragging_panel());
}

/// The stage's left, top, right and bottom edges in window points.
fn stage_room(hud: &SlippyHud) -> [f32; 4] {
    let (m, i) = (MODAL.margin, &hud.insets);
    [
        i.left + m,
        i.top + m,
        SIZE.0 - i.right - m,
        SIZE.1 - i.bottom - m,
    ]
}

#[test]
fn dragging_the_chat_moves_its_capture_panel_and_frees_the_ink_beneath() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    rt.update(|hud, _| {
        let frame = [0., 0., f64::from(SIZE.0), f64::from(SIZE.1)];
        hud.capture.display = Some(hud_insets::DisplayMetrics {
            id: 1,
            frame,
            visible: frame,
        });
    });
    assert_eq!(rt.state.panel_pos(), None);
    let [x, y, w, _] = rect(&rt, "slippy-hud-thread");
    let old = [x + w - 20., y + 40.];
    assert!(!rt.state.capture.drawable(old));
    move_stack(&mut rt, (x + w / 2., y + 10.), -400., -60.);
    let chat = rect(&rt, "slippy-hud-thread");
    let bar = rect(&rt, "recording");
    assert_eq!([chat[0], chat[1]], [x - 400., y - 60.]);
    let [left, top, ..] = stage_room(&rt.state);
    assert_eq!(rt.state.panel_pos(), Some([x - 400. - left, y - 60. - top]));
    // Ink avoids the moved panel and reaches the space it left.
    rt.frame(0.);
    assert_eq!(rt.state.capture.chat.get(), Some(chat));
    assert_eq!(rt.state.capture.ribbon.get(), Some(bar));
    assert!(rt.state.capture.drawable(old));
    assert!(!rt.state.capture.drawable([chat[0] + 20., chat[1] + 40.]));
    assert!(!rt.state.capture.drawable([bar[0] + 20., bar[1] + 10.]));
    // Far past any edge, the whole stack stays on the stage.
    let [left, top, right, bottom] = stage_room(&rt.state);
    for (dx, dy) in [(-3000., -3000.), (3000., 3000.)] {
        let (px, py) = (chat[0] + chat[2] / 2., chat[1] + 10.);
        rt.pointer_down(px, py);
        rt.frame(0.);
        rt.pointer_move(px + dx, py + dy);
        rt.frame(0.);
        rt.pointer_up(px + dx, py + dy);
        rt.frame(0.);
        let [cx, cy, cw, _] = rect(&rt, "slippy-hud-thread");
        let [_, by, _, bh] = rect(&rt, "recording");
        if dx < 0. {
            assert_eq!([cx, cy], [left, top]);
        } else {
            assert_eq!([cx + cw, by + bh], [right, bottom]);
        }
    }
}

#[test]
fn dragging_the_recording_bar_moves_the_whole_stack() {
    let mut rt = runtime("mac-slippy-chat-show", false);
    let [x, y, _, h] = rect(&rt, "recording");
    move_stack(&mut rt, (x + 6., y + h / 2.), -150., 40.);
    assert!(rt.state.panel_pos().is_some());
    assert_eq!(rt.state.capture.phase, InputPhase::Walk(InkState::Off));
}

#[test]
fn controls_keep_their_presses_and_never_move_the_panel() {
    let still = |rt: &Runtime<SlippyHud>, what: &str| {
        assert_eq!(rt.state.panel_pos(), None, "{what}");
        assert!(!rt.state.dragging_panel(), "{what}");
    };
    // A plain click on the card's surface leaves it centred.
    let mut rt = runtime("mac-slippy-chat-show", true);
    let [x, y, w, _] = rect(&rt, "slippy-hud-thread");
    rt.pointer_down(x + w / 2., y + 10.);
    rt.frame(0.);
    assert_eq!(rt.cursor(), rune::Cursor::Default);
    rt.pointer_up(x + w / 2., y + 10.);
    rt.frame(0.);
    still(&rt, "card click");
    // Typing and selecting in the composer.
    click(&mut rt, COMPOSER);
    rt.key(KeyEvent {
        key: Key::Text("Hello".into()),
        mods: rune::Mods::default(),
    });
    rt.frame(0.);
    assert_eq!(rt.state.draft().unwrap().text, "Hello");
    let (fx, fy) = rt.find(COMPOSER).unwrap();
    rt.pointer_down(fx, fy);
    rt.pointer_move(fx - 60., fy - 30.);
    rt.frame(0.);
    rt.pointer_up(fx - 60., fy - 30.);
    rt.frame(0.);
    still(&rt, "composer drag");
    // Dragging off a control keeps the panel where it is too.
    for key in ["capture-send", "capture-cancel", "close"] {
        let (bx, by) = rt.find(key).unwrap();
        rt.pointer_down(bx, by);
        rt.pointer_move(bx - 80., by - 40.);
        rt.frame(0.);
        rt.cancel_pointer();
        rt.frame(0.);
        still(&rt, key);
    }
    click(&mut rt, "capture-send");
    still(&rt, "capture-send");
    assert!(rt.state.capture.sending_inline());
    let mut rt = runtime("mac-slippy-chat-show", true);
    click(&mut rt, "capture-cancel");
    still(&rt, "capture-cancel");
    assert_eq!(rt.state.capture.phase, InputPhase::Idle);
    click(&mut rt, "capture-record");
    still(&rt, "capture-record");
    assert!(rt.state.capture.phase.live());
    for key in ["resize-w", "resize-s"] {
        drag(&mut rt, key, -30., 20.);
        still(&rt, key);
    }
    click(&mut rt, "close");
    still(&rt, "close");
    assert_eq!(rt.state.mode, HudMode::Hidden);
}

#[test]
fn a_moved_panel_resizes_from_the_dragged_edge_only() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    let [x, y, w, _] = rect(&rt, "slippy-hud-thread");
    move_stack(&mut rt, (x + w / 2., y + 10.), -300., 30.);
    let [x0, y0, w0, h0] = rect(&rt, "slippy-hud-thread");
    drag(&mut rt, "resize-nw", -40., -30.);
    let [x1, y1, w1, h1] = rect(&rt, "slippy-hud-thread");
    assert_eq!(w1, w0 + 40.);
    assert_eq!(x1 + w1, x0 + w0);
    assert!((h1 - (h0 + 30.)).abs() < 1., "{h0} -> {h1}");
    assert!(
        (y1 + h1 - (y0 + h0)).abs() < 1.,
        "bottom {} -> {}",
        y0 + h0,
        y1 + h1
    );
    drag(&mut rt, "resize-s", 0., 40.);
    let [x2, y2, w2, h2] = rect(&rt, "slippy-hud-thread");
    assert_eq!([x2, y2, w2], [x1, y1, w1]);
    assert!((h2 - (h1 + 40.)).abs() < 1., "{h1} -> {h2}");
    let [bx, by, bw, _] = rect(&rt, "recording");
    assert_eq!((bx, bw), (x2, w2));
    assert_eq!(by, y2 + h2 + 8.);
}

#[test]
fn cancelling_a_drag_puts_the_panel_back() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    let [x, y, w, _] = rect(&rt, "slippy-hud-thread");
    let at = (x + w / 2., y + 10.);
    let cancel = |rt: &mut Runtime<SlippyHud>, escape: bool| {
        rt.pointer_down(at.0, at.1);
        rt.frame(0.);
        rt.pointer_move(at.0 - 200., at.1 + 50.);
        rt.frame(0.);
        assert!(rt.state.dragging_panel());
        if escape {
            rt.key(KeyEvent {
                key: Key::Escape,
                mods: rune::Mods::default(),
            });
        } else {
            rt.cancel_pointer();
        }
        rt.frame(0.);
        rt.pointer_up(at.0 - 200., at.1 + 50.);
        rt.frame(0.);
    };
    cancel(&mut rt, true);
    assert_eq!(rt.state.panel_pos(), None);
    assert_eq!(rect(&rt, "slippy-hud-thread")[..2], [x, y]);
    assert_eq!(rt.state.mode, HudMode::Interactive);
    move_stack(&mut rt, at, -100., 0.);
    let moved = rt.state.panel_pos();
    cancel(&mut rt, false);
    assert_eq!(rt.state.panel_pos(), moved);
    assert_eq!(rect(&rt, "slippy-hud-thread")[..2], [x - 100., y]);
}

#[test]
fn a_moved_panel_survives_closing_and_stays_on_a_smaller_display() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    let [x, y, w, _] = rect(&rt, "slippy-hud-thread");
    move_stack(&mut rt, (x + w / 2., y + 10.), -150., 100.);
    let moved = rt.state.panel_pos();
    assert!(moved.is_some());
    click(&mut rt, "capture-cancel");
    rt.update(|hud, tx| hud.close(tx));
    assert_eq!(rt.state.panel_pos(), None);
    rt.update(|hud, tx| hud.open(tx));
    rt.settle_all();
    rt.frame(0.);
    assert_eq!(rt.state.panel_pos(), moved);
    let [left, top, ..] = stage_room(&rt.state);
    let [px, py] = moved.unwrap();
    assert_eq!(rect(&rt, "slippy-hud-thread")[..2], [left + px, top + py]);
    rt.set_viewport((560., 480.), 2.);
    rt.settle_all();
    rt.frame(0.);
    rt.frame(0.);
    let [cx, cy, cw, ch] = rect(&rt, "slippy-hud-thread");
    assert!(cx >= left && cy >= top, "{cx} {cy}");
    assert!(cx + cw <= 560. - MODAL.margin && cy + ch <= 480. - MODAL.margin);
}
