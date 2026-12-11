use std::path::Path;

use rune::render::Gpu;
use rune::text::TextSystem;
use rune::{Env, Key, KeyEvent, Mods, Runtime};

use super::{COMPOSER, HudMode, ScreenInsets, SlippyHud, fixture, hud_view};
use crate::rune_ui::offscreen;

const SIZE: (f32, f32) = (980.0, 760.0);

fn runtime(peek: bool, dark: bool, size: (f32, f32)) -> Runtime<SlippyHud> {
    let text = TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES);
    let mut runtime = offscreen::runtime(
        fixture(peek),
        |hud, cx| hud_view::view(hud, cx, |hud| hud),
        size,
        Env {
            system_dark: dark,
            scale: 2.0,
        },
        text,
    );
    runtime.on_key = Some(SlippyHud::key);
    runtime.settle_all();
    runtime.frame(0.0);
    runtime
}

fn press(runtime: &mut Runtime<SlippyHud>, key: Key, mods: Mods) {
    runtime.key(KeyEvent { key, mods });
    runtime.frame(0.0);
}

#[test]
fn the_panels_leave_the_center_click_through_in_both_modes() {
    for size in [SIZE, (820.0, 560.0)] {
        for peek in [true, false] {
            let runtime = runtime(peek, true, size);
            let regions = runtime.hit_regions();
            assert_eq!(regions.len(), if peek { 2 } else { 3 });
            assert!(
                regions.iter().all(|&[left, top, right, bottom]| {
                    let (cx, cy) = (size.0 / 2.0, size.1 / 2.0);
                    let contains_center = left <= cx && cx <= right && top <= cy && cy <= bottom;
                    left >= 0.0
                        && top >= 0.0
                        && right > left
                        && bottom > top
                        && right <= size.0
                        && bottom <= size.1
                        && !contains_center
                }),
                "{size:?}, peek={peek}, regions={regions:?}"
            );
        }
    }
}

#[test]
fn clicking_peek_focuses_composer_and_drafts_follow_the_request() {
    let mut runtime = runtime(true, true, SIZE);
    let (x, y) = runtime.find("slippy-hud-thread").unwrap();
    runtime.pointer_down(x, y);
    runtime.pointer_up(x, y);
    runtime.frame(0.0);
    assert_eq!(runtime.state.mode, HudMode::Interactive);
    assert!(runtime.find(COMPOSER).is_some());
    press(
        &mut runtime,
        Key::Text("Reply draft".into()),
        Mods::default(),
    );
    press(
        &mut runtime,
        Key::Enter,
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    assert_eq!(runtime.state.draft().unwrap().text, "Reply draft\n");

    let cmd = Mods {
        cmd: true,
        ..Mods::default()
    };
    press(&mut runtime, Key::Command('n'), cmd);
    press(&mut runtime, Key::Text("New draft".into()), Mods::default());
    press(&mut runtime, Key::Command('n'), cmd);
    assert_eq!(runtime.state.draft().unwrap().text, "Reply draft\n");
    press(&mut runtime, Key::Escape, Mods::default());
    assert_eq!(runtime.state.mode, HudMode::Hidden);
    runtime.update(|hud, tx| hud.open(tx));
    runtime.frame(0.0);
    press(&mut runtime, Key::Command('n'), cmd);
    assert_eq!(runtime.state.draft().unwrap().text, "New draft");
}

#[test]
fn dock_insets_push_thread_right_of_left_dock_and_composer_above_bottom_dock() {
    let mut base = runtime(false, true, SIZE);
    let base_thread_x = base.find("slippy-hud-thread").unwrap().0;
    let base_compose_y = base.find("slippy-hud-compose-panel").unwrap().1;

    base.update(|hud, _| {
        hud.insets = ScreenInsets {
            top: 33.0,
            right: 0.0,
            bottom: 0.0,
            left: 72.0,
        };
    });
    base.settle_all();
    base.frame(0.0);
    let left_dock_thread_x = base.find("slippy-hud-thread").unwrap().0;
    assert!(
        left_dock_thread_x >= base_thread_x + 71.0,
        "left Dock inset should push thread panel right: base={base_thread_x}, shifted={left_dock_thread_x}"
    );
    assert!(
        base.hit_regions()
            .iter()
            .all(|&[left, ..]| left >= 72.0 + 23.0),
        "no hit region should overlap a 72 pt left Dock"
    );

    base.update(|hud, _| {
        hud.insets = ScreenInsets {
            top: 33.0,
            right: 0.0,
            bottom: 78.0,
            left: 0.0,
        };
    });
    base.settle_all();
    base.frame(0.0);
    let bottom_dock_compose_y = base.find("slippy-hud-compose-panel").unwrap().1;
    assert!(
        bottom_dock_compose_y <= base_compose_y - 77.0,
        "bottom Dock inset should push composer panel upward: base={base_compose_y}, shifted={bottom_dock_compose_y}"
    );
    assert!(
        base.hit_regions()
            .iter()
            .all(|&[.., bottom]| bottom <= SIZE.1 - 78.0 - 23.0),
        "no hit region should overlap a 78 pt bottom Dock"
    );
}

#[test]
fn single_conversation_tasks_hud_renders_one_right_panel_with_integrated_composer() {
    let mut hud = fixture(false);
    hud.single_conversation = true;
    let text = TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES);
    let mut rt = offscreen::runtime(
        hud,
        |hud, cx| hud_view::view(hud, cx, |hud| hud),
        SIZE,
        Env {
            system_dark: true,
            scale: 2.0,
        },
        text,
    );
    rt.on_key = Some(SlippyHud::key);
    rt.settle_all();
    rt.frame(0.0);

    // Exactly one right-anchored glass panel; left and center stay click-through.
    let regions = rt.hit_regions();
    assert_eq!(regions.len(), 1, "regions={regions:?}");
    let [left, _top, right, _bottom] = regions[0];
    assert!(
        left > SIZE.0 / 2.0,
        "panel should sit strictly on the right side: left={left}, right={right}"
    );
    assert!(rt.find("slippy-hud-thread").is_some());
    assert!(rt.find("slippy-hud-chats").is_none());
    assert!(rt.find("new").is_none());
    assert!(rt.find("close").is_some());
    assert!(rt.find(COMPOSER).is_some());

    // Cmd+N must stay on the single conversation rather than toggling new_request.
    press(
        &mut rt,
        Key::Command('n'),
        Mods {
            cmd: true,
            ..Mods::default()
        },
    );
    assert!(!rt.state.new_request);
}

#[test]
fn single_conversation_tasks_peek_sits_on_the_right_and_opens_on_click() {
    let mut hud = fixture(true);
    hud.single_conversation = true;
    let text = TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES);
    let mut rt = offscreen::runtime(
        hud,
        |hud, cx| hud_view::view(hud, cx, |hud| hud),
        SIZE,
        Env {
            system_dark: true,
            scale: 2.0,
        },
        text,
    );
    rt.settle_all();
    rt.frame(0.0);

    let regions = rt.hit_regions();
    assert_eq!(regions.len(), 1, "regions={regions:?}");
    assert!(regions[0][0] > SIZE.0 / 2.0);
    assert!(rt.find("slippy-hud-chats").is_none());

    let (x, y) = rt.find("slippy-hud-thread").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert!(rt.find(COMPOSER).is_some());
}

#[test]
fn slippy_hud_goldens() {
    let Ok(gpu) = Gpu::try_new(Gpu::instance(), None) else {
        assert!(
            std::env::var_os("HEX_REQUIRE_GPU").is_none(),
            "no GPU adapter"
        );
        return;
    };
    for dark in [true, false] {
        for peek in [true, false] {
            let mut runtime = runtime(peek, dark, SIZE);
            let theme = if dark { "dark" } else { "light" };
            let scene = if peek {
                "slippy-hud-peek"
            } else {
                "slippy-hud"
            };
            let name = format!("{scene}-{theme}");
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/golden")
                .join(format!("rune-{name}.png"));
            let (w, h) = ((SIZE.0 * 2.0) as u32, (SIZE.1 * 2.0) as u32);
            let pixels = offscreen::draw(&gpu, &mut runtime, w, h);
            offscreen::compare_golden(&name, &path, w, h, &pixels).unwrap();
        }
    }
}
