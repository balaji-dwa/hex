use super::*;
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
fn only_hold_and_active_ink_block_the_recorded_display() {
    for scene in SCENES {
        let rt = runtime(scene, true);
        let hits = rt.hit_regions();
        let covered = hits
            .iter()
            .any(|&[l, t, r, b]| l <= 0. && t <= 0. && r >= SIZE.0 && b >= SIZE.1);
        assert_eq!(covered, rt.state.capture.phase.shield(), "{scene} {hits:?}");
        if !covered {
            assert!(
                hits.iter().all(|&[l, _, _, b]| l > SIZE.0 / 2. || b < 100.),
                "{scene} {hits:?}"
            );
        }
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
fn show_slippy_preserves_draft_and_undo_opens_a_stopped_preview() {
    let mut rt = runtime("mac-slippy-chat-show", false);
    rt.update(|hud, _| hud.draft_mut().text = "draft".into());
    click(&mut rt, "capture-show");
    assert_eq!(rt.state.capture.phase, InputPhase::Walk(InkState::Off));
    assert_eq!(rt.state.draft().unwrap().text, "draft");
    let mut undo = runtime("mac-slippy-undo", true);
    click(&mut undo, "capture-undo");
    assert_eq!(undo.state.capture.phase, InputPhase::Idle);
    assert!(undo.find("capture-discard").is_some());
    assert!(undo.find("capture-send").is_some());
}

#[test]
fn silent_context_needs_a_note_and_can_be_removed_or_revoked() {
    let mut rt = runtime("mac-slippy-chat-show", false);
    let cancelled = Arc::new(AtomicBool::new(false));
    rt.update(|hud, _| {
        hud.capture.epoch = Some(AccountEpoch(12));
        hud.capture.generation = 7;
        hud.capture.staged = Some(Context {
            text: "[Hex · Hold 3.4s · ctx 1]".into(),
            attachments: vec![Attachment {
                name: "01.webp",
                mime_type: "image/webp",
                raw: vec![1, 2, 3],
            }],
            cancelled: cancelled.clone(),
        });
    });
    rt.frame(0.);
    assert!(!rt.state.can_send());
    let c = &rt.state.capture;
    assert!(c.valid_for(Some(AccountEpoch(12)), 7));
    assert!(!c.valid_for(Some(AccountEpoch(13)), 7));
    assert!(!c.valid_for(Some(AccountEpoch(12)), 8));
    assert!(!c.valid_for(None, 7));
    let staged = c.staged.as_ref().unwrap();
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
