//! All positions are display-local points. Marks never contribute a hit
//! region. Only the box shield extends beyond the pill.
//!
//! The pill always draws dark (recording pills do, per the design system)
//! at the top centre: fused with the notch where the display has one, or
//! floating below the menu bar where it doesn't. Marks and ink use
//! Annotate's red, and lifted ink fades as Annotate's does.
use super::{
    hud::{Capture, Control, Mark, Shape, SlippyHud},
    hud_gesture::{InkState, InputPhase, SettledJob},
    hud_view::HudState,
};
use crate::desktop::i18n::{tr, tr_fill};
use crate::rune_ui::capture_capsule::ink;
use crate::rune_ui::controls::{CAPSULE, METRICS, MODAL, Paint, status_dot};
use rune::{Anim, Color, El, LineCap, Shadow, SystemMaterial, Tx, canvas, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize};
use scrawl_capture::sketch::smooth_ink_points;

struct Metrics {
    stroke: f32,
    badge: f32,
    stale_opacity: f32,
    tint: f32,
    undo_w: f32,
    /// How far the notch island reaches past the notch on each side.
    flare: f32,
    /// The notch island's bottom corners.
    island_radius: f32,
    /// The pill's gap below the menu bar on a display without a notch.
    bar_gap: f32,
    /// The recording dot's halo and core.
    halo: f32,
    core: f32,
    divider_h: f32,
    keycap_h: f32,
    /// The floating capsule's tint over its frosted glass.
    glass_tint: f32,
    /// The notch island's tint over its frosted glass.
    island_tint: f32,
}

const CAPTURE: Metrics = Metrics {
    stroke: 2.,
    badge: 20.,
    stale_opacity: 0.35,
    tint: 0.08,
    undo_w: 96.,
    flare: 24.,
    island_radius: 18.,
    bar_gap: 8.,
    halo: 16.,
    core: 8.,
    divider_h: 16.,
    keycap_h: 18.,
    glass_tint: 0.62,
    island_tint: 0.76,
};

/// Buttons sit as far in from the pill's end as from its top and bottom.
const BUTTON_INSET: f32 = (CAPSULE.banner_h - CAPSULE.close) / 2.;

/// The pill's surface: dark frosted glass, either an island fused with the
/// notch or a floating capsule below the menu bar. While recording it is
/// keyed `recording`, so the HUD's window layout of that key covers the
/// whole pill.
fn pill(dp: Paint, notch: Option<[f32; 2]>, live: bool, body: El) -> El {
    let mut shell = row()
        .justify_center()
        .hit()
        .system_material(SystemMaterial::Glass)
        .box_shadow(Shadow::core_animation(0., 1., 2., Color::BLACK.alpha(0.30)))
        .box_shadow(Shadow::core_animation(
            0.,
            12.,
            22.,
            Color::BLACK.alpha(0.36),
        ));
    if live {
        shell = shell.key("recording");
    }
    match notch {
        Some([w, h]) => shell
            .min_w(w + 2. * CAPTURE.flare)
            .pt(h)
            .corners([0., 0., CAPTURE.island_radius, CAPTURE.island_radius])
            .continuous_corners()
            // Deep enough to continue the black hardware notch, light enough
            // that the flare below it reads as glass.
            .fill(Color::BLACK.alpha(CAPTURE.island_tint))
            .border_sides([0., dp.hair, dp.hair, dp.hair], dp.k.light(0.16)),
        None => shell
            .radius(CAPSULE.radius)
            .continuous_corners()
            .fill(dp.k.c.bg_base.alpha(CAPTURE.glass_tint))
            .border_gradient(dp.hair, dp.k.light(0.22), dp.k.light(0.06)),
    }
    .child(body)
}

fn banner() -> El {
    row()
        .h(CAPSULE.banner_h)
        .pl(CAPSULE.text_rail())
        .pr(BUTTON_INSET)
        .center_y()
        .gap(METRICS.label_gap)
}

fn divider(dp: Paint) -> El {
    el().w(1.)
        .h(CAPTURE.divider_h)
        .fill(dp.k.light(0.10))
        .a11y_hidden()
}

pub(super) fn button<S: 'static>(p: Paint, control: Control, state: HudState<S>) -> El {
    let (key, copy, label) = match control {
        Control::Cancel => ("capture-cancel", tr("Cancel"), tr("Cancel capture")),
        Control::Undo => ("capture-undo", tr("Undo"), tr("Undo cancel")),
        Control::Send => ("capture-send", tr("Send"), tr("Send to Slippy")),
        Control::Retry => ("capture-retry", tr("Retry"), tr("Retry")),
        Control::Discard => ("capture-discard", tr("Discard"), tr("Discard")),
        Control::Open => ("capture-open", tr("Open"), tr("Open Slippy chat")),
        _ => unreachable!("chip use their own controls"),
    };
    let primary = matches!(control, Control::Send | Control::Retry);
    let button = Button::new(copy)
        .variant(if primary {
            ButtonVariant::Contrast
        } else {
            ButtonVariant::Neutral
        })
        .control_size(ControlSize::Large)
        .on_press(move |model: &mut S, tx: &mut Tx| state(model).control(control, tx))
        .build(p.k)
        .key(key)
        .label(label)
        .h(CAPSULE.close)
        .radius(p.k.radius.md);
    if matches!(control, Control::Cancel) {
        button.on_pressing_change(move |model: &mut S, pressed, tx| {
            if pressed && state(model).capture.phase == InputPhase::Hold {
                state(model).control(Control::Cancel, tx);
            }
        })
    } else {
        button
    }
}

fn mark(p: Paint, m: &Mark, view: u64) -> Option<El> {
    let number = m.pin.0;
    let red = ink::ink_red();
    let layer = el()
        .key(format!("capture-mark-{number}"))
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .role("group")
        .label(tr_fill("Highlight {}", &number.to_string()));
    let stale = if m.generation == view {
        1.
    } else {
        CAPTURE.stale_opacity
    };
    match &m.shape {
        Shape::Box(a, b) => {
            let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
            let radius = CAPTURE.badge / 2.;
            let frame = (!Mark::point(*a, *b)).then(|| {
                el().absolute(x, y)
                    .size(
                        (a[0] - b[0]).abs().max(CAPTURE.stroke),
                        (a[1] - b[1]).abs().max(CAPTURE.stroke),
                    )
                    .radius(p.k.radius.md)
                    .border(CAPTURE.stroke, red)
                    .fill(red.alpha(CAPTURE.tint))
            });
            let badge = el()
                .key("badge")
                .absolute((x - radius).max(0.), (y - radius).max(0.))
                .size(CAPTURE.badge, CAPTURE.badge)
                .radius(radius)
                .fill(red)
                .center()
                .child(
                    text(number.to_string())
                        .font(p.tabular(p.strong()))
                        .color(Color::WHITE)
                        .a11y_hidden(),
                );
            Some(layer.opacity(stale).children(frame).child(badge))
        }
        Shape::Ink(points) => {
            let stroke = ink::stroke(&smooth_ink_points(points))?;
            Some(layer.opacity(stale).child(stroke.inert()))
        }
    }
}

/// The recording dot with its soft halo, in Annotate's red.
pub(super) fn dot() -> El {
    let red = ink::ink_red();
    let inset = (CAPTURE.halo - CAPTURE.core) / 2.;
    el().size(CAPTURE.halo, CAPTURE.halo)
        .a11y_hidden()
        .child(
            el().absolute(0., 0.)
                .size(CAPTURE.halo, CAPTURE.halo)
                .radius(CAPTURE.halo / 2.)
                .fill(red.alpha(0.22)),
        )
        .child(
            el().absolute(inset, inset)
                .size(CAPTURE.core, CAPTURE.core)
                .radius(CAPTURE.core / 2.)
                .fill(red)
                .shadow(0., 6., red.alpha(0.55)),
        )
}

pub(super) fn meter(dp: Paint, level: f32) -> El {
    let mut bars = row()
        .center_y()
        .gap(CAPSULE.row_gap)
        .h(METRICS.icon)
        .a11y_hidden();
    for gain in [0.25, 0.6, 1., 0.8, 0.4, 0.7, 0.3] {
        let h = (METRICS.icon * gain * level).max(CAPTURE.stroke);
        bars = bars.child(
            el().size(CAPTURE.stroke, h)
                .radius(CAPTURE.stroke / 2.)
                .fill(dp.text().alpha(0.85)),
        );
    }
    bars
}

fn keycap(dp: Paint, label: &str) -> El {
    row()
        .h(CAPTURE.keycap_h)
        .px(CAPSULE.chip_inset + CAPSULE.row_gap)
        .center_y()
        .radius(dp.k.radius.sm)
        .border(dp.hair, dp.k.light(0.16))
        .fill(dp.k.light(0.04))
        .child(text(label).font(dp.meta()).color(dp.muted()))
}

/// The live status a walkthrough shows wherever it is drawn: what the pen
/// is doing, or how many marks the take holds.
pub(super) fn status_note(p: Paint, c: &Capture) -> Option<El> {
    match c.phase {
        InputPhase::Unlocking => Some(
            text(tr("Release Fn + Option to interact"))
                .font(p.description())
                .color(p.muted()),
        ),
        InputPhase::Walk(InkState::Down) => Some(
            text(tr("Drawing…"))
                .font(p.description())
                .color(ink::ink_red()),
        ),
        _ => {
            let count = c.marks.len() + usize::from(c.active.is_some());
            (count > 0).then(|| {
                text(tr_fill("Marks {}", &count.to_string()))
                    .font(p.tabular(p.meta()))
                    .color(p.muted())
            })
        }
    }
}

pub(super) fn clock(p: Paint, c: &Capture) -> El {
    let seconds = c.elapsed.as_secs();
    text(format!("{:02}:{:02}", seconds / 60, seconds % 60))
        .font(p.clock())
        .color(p.text())
}

fn recording<S: 'static>(dp: Paint, c: &Capture, state: HudState<S>) -> El {
    let last_seconds = !c.remaining.is_zero() && c.remaining.as_secs_f32() <= 5.;
    let status = banner()
        .child(dot())
        .child(clock(dp, c))
        .child(meter(dp, c.level))
        .children(status_note(dp, c))
        .children(last_seconds.then(|| {
            text(tr_fill(
                "Recording stops in {} s",
                &c.remaining.as_secs_f32().ceil().to_string(),
            ))
            .font(dp.meta())
            .color(dp.warning())
        }))
        .children(
            c.private
                .then(|| text(tr("Private view")).font(dp.meta()).color(dp.warning())),
        )
        .child(divider(dp));
    if c.phase == InputPhase::Hold {
        return status
            .pr(CAPSULE.text_rail())
            .child(button(dp, Control::Cancel, state))
            .child(keycap(dp, tr("Esc")));
    }
    status
        .child(button(dp, Control::Cancel, state))
        .child(button(dp, Control::Send, state).disabled(c.phase == InputPhase::Unlocking))
}

fn undo<S: 'static>(dp: Paint, c: &Capture, state: HudState<S>) -> El {
    let (w, h) = (CAPTURE.undo_w, CAPSULE.close);
    let r = dp.k.radius.md;
    let mut points = Vec::new();
    for (i, [x, y]) in [[w - r, r], [w - r, h - r], [r, h - r], [r, r]]
        .into_iter()
        .enumerate()
    {
        for j in 0..=8 {
            let a = (i as f32 - 1. + j as f32 / 8.) * std::f32::consts::FRAC_PI_2;
            points.push([x + (r - 1.) * a.cos(), y + (r - 1.) * a.sin()]);
        }
    }
    points.push(points[0]);
    let fraction = (c.remaining.as_secs_f32() / 3.).clamp(0., 1.);
    let mut left = points
        .windows(2)
        .map(|v| (v[1][0] - v[0][0]).hypot(v[1][1] - v[0][1]))
        .sum::<f32>()
        * fraction;
    let mut path = vec![points[0]];
    for pair in points.windows(2) {
        let [x, y] = pair[0];
        let (dx, dy) = (pair[1][0] - x, pair[1][1] - y);
        let len = dx.hypot(dy);
        let f = (left / len).min(1.);
        path.push([x + dx * f, y + dy * f]);
        left -= len;
        if left <= 0. {
            break;
        }
    }
    let ring = rune::Shape::new()
        .stroke_with(
            path,
            false,
            CAPTURE.stroke,
            LineCap::Round,
            dp.text().alpha(0.65),
        )
        .view_box(w, h);
    el().size(w, h)
        .child(button(dp, Control::Undo, state).w(w))
        .child(
            canvas(ring)
                .absolute(0., 0.)
                .size(w, h)
                .inert()
                .a11y_hidden(),
        )
}

fn stopped<S: 'static>(dp: Paint, c: &Capture, state: HudState<S>) -> El {
    let label = |s: &str| text(s).font(dp.strong()).color(dp.text());
    if let Some((hint, _)) = c.hint {
        let sent = hint == "Sent to Slippy";
        return banner()
            .children(sent.then(|| status_dot(dp.success()).a11y_hidden()))
            .child(label(tr(hint)).max_w(METRICS.copy_w).wrap())
            .children(sent.then(|| button(dp, Control::Open, state)))
            .pr(if sent {
                BUTTON_INSET
            } else {
                CAPSULE.text_rail()
            });
    }
    match c.job {
        SettledJob::Grace => banner()
            .child(label(tr("Cancelled")))
            .child(divider(dp))
            .child(undo(dp, c, state)),
        SettledJob::Paused | SettledJob::Failed => {
            let failed = c.job == SettledJob::Failed;
            let detail = if failed {
                tr(&c.detail)
            } else if !c.can_send {
                tr("Capture unavailable")
            } else if c.detail.is_empty() {
                tr("Recording stopped")
            } else {
                &c.detail
            };
            banner()
                .child(status_dot(if failed { dp.danger() } else { dp.faint() }).a11y_hidden())
                .child(label(detail).max_w(METRICS.copy_w).wrap())
                .child(divider(dp))
                .child(button(dp, Control::Discard, state))
                .child(if failed {
                    button(dp, Control::Retry, state)
                } else {
                    button(dp, Control::Send, state).disabled(!c.can_send)
                })
        }
        _ => banner()
            .pr(CAPSULE.text_rail())
            .child(label(tr("Sending to Slippy…"))),
    }
}

/// Live marks and the pen tip. They never take a hit region, so they can
/// sit over the chat panel and the rest of the screen alike.
pub(super) fn marks_overlay(hud: &SlippyHud, p: Paint) -> El {
    let c = &hud.capture;
    let mut layer = el().key("capture-marks").absolute(0., 0.).w_full().h_full();
    if !c.phase.live() {
        return layer;
    }
    layer = layer.children(
        c.marks
            .iter()
            .chain(&c.active)
            // Live Walk ink belongs to Annotate's click-through overlay.
            .filter(|m| hud.fixture || matches!(m.shape, Shape::Box(..)))
            .filter_map(|m| mark(p, m, c.view)),
    );
    if hud.fixture
        && c.phase == InputPhase::Walk(InkState::Down)
        && let Some(Mark {
            shape: Shape::Ink(points),
            ..
        }) = &c.active
        && let Some(&at) = points.last()
    {
        layer = layer.child(ink::tip(at).inert());
    }
    layer
}

pub(super) fn view<S: 'static>(hud: &SlippyHud, p: Paint, state: HudState<S>) -> El {
    let c = &hud.capture;
    // Recording pills always draw dark.
    let dp = Paint::new(true, 1. / p.hair);
    let notch = c.display.and_then(|d| d.notch);
    let mut root = col()
        .key("slippy-capture")
        .w_full()
        .h_full()
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .child(marks_overlay(hud, p));
    if c.phase.shield() {
        root = root.child(
            el().key("capture-shield")
                .absolute(0., 0.)
                .w_full()
                .h_full()
                .hit()
                .on_drag(move |s: &mut S, d: &mut rune::Drag, tx| {
                    state(s).capture.drag(d);
                    tx.instant();
                }),
        );
    }
    let body = if c.phase.live() {
        recording(dp, c, state)
    } else {
        stopped(dp, c, state)
    };
    let top = match notch {
        Some(_) => 0.,
        None => {
            let bar = c.display.map_or(0., |d| d.bar_height);
            (bar + CAPTURE.bar_gap).max(MODAL.margin + hud.insets.top)
        }
    };
    root.pt(top).child(
        row()
            .w_full()
            .justify_center()
            .child(pill(dp, notch, c.phase.live(), body)),
    )
}
