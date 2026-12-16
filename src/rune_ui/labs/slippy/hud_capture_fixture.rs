//! Capture states for headless scenes and goldens.
use super::*;

pub(in crate::rune_ui) fn capture_fixture(scene: &str) -> SlippyHud {
    let mut hud = fixture(false);
    hud.fixture_capture = true;
    if scene == "mac-slippy-hold-thread" {
        hud.snapshot.threads_capable = true;
        hud.capture.target = hud.snapshot.target.clone();
    }
    // A 14-inch MacBook Pro's menu bar, except the ribbon, which records
    // an external display's.
    let bar: f32 = if scene == "mac-slippy-ribbon" {
        24.
    } else {
        32.
    };
    let frame = [0., 0., 980., 760.];
    hud.capture.display = Some(hud_insets::DisplayMetrics {
        id: 1,
        frame,
        visible: [0., f64::from(bar), 980., 760. - f64::from(bar)],
    });
    hud.insets.top = bar;
    // A tap from the chat records under its card; the rest show the panel alone.
    if !matches!(scene, "mac-slippy-chat-show" | "mac-slippy-hold-thread") {
        hud.mode = HudMode::Capture;
    }
    let c = &mut hud.capture;
    c.elapsed = Duration::from_secs(12);
    c.level = 0.86;
    c.phase = match scene {
        "mac-slippy-hold" | "mac-slippy-hold-thread" => InputPhase::Hold,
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
            c.active = Some(mark(1, Shape::Ink(path), 1));
        }
        // A highlight from an earlier view, dimmed.
        _ => c
            .marks
            .push(mark(1, Shape::Box([114., 156.], [356., 244.]), 0)),
    }
    hud
}
