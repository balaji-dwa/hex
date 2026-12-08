use std::path::Path;

use rune::render::Gpu;
use rune::text::TextSystem;
use rune::{Env, Key, KeyEvent, Mods, Runtime};

use super::{COMPOSER, HudMode, SlippyHud, fixture, hud_view};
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
