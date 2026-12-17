//! All positions are display-local points. Marks never contribute a hit
//! region. Only the box shield extends beyond the panel.
//!
//! Every capture state draws in the frosted glass panel the chat card uses,
//! at the right of the screen: under the chat card when it shows, on its own
//! otherwise. Nothing attaches to the notch or the menu bar. Marks and ink
//! use Annotate's red, and lifted ink fades as Annotate's does.
use super::{
    hud::{Capture, Control, Mark, Shape, SlippyHud},
    hud_gesture::{InkState, InputPhase, SettledJob},
    hud_tasks_view::{mini_pulsing_dot, round_cancel, round_send, single_glass},
    hud_view::HudState,
};
use crate::desktop::i18n::{tr, tr_fill};
use crate::rune_ui::capture_capsule::ink;
use crate::rune_ui::controls::{CAPSULE, METRICS, MODAL, Paint, status_dot};
use rune::{Anim, Color, El, LineCap, Tx, canvas, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize};
use scrawl_capture::sketch::smooth_ink_points;

struct Metrics {
    stroke: f32,
    badge: f32,
    stale_opacity: f32,
    tint: f32,
    undo_w: f32,
    /// The recording dot's halo and core.
    halo: f32,
    core: f32,
    keycap_h: f32,
    bar_h: f32,
    control_h: f32,
}

const CAPTURE: Metrics = Metrics {
    stroke: 2.,
    badge: 20.,
    stale_opacity: 0.35,
    tint: 0.08,
    undo_w: 96.,
    halo: 16.,
    core: 8.,
    keycap_h: 18.,
    bar_h: 46.,
    control_h: 26.,
};

/// Whether a capture state needs the panel: a live take, a settling job,
/// or a brief result.
/// A take sent from the chat shows as a bubble in the thread instead.
pub(super) fn visible(c: &Capture) -> bool {
    !c.sending_inline()
        && (c.phase.live()
            || c.hint.is_some()
            || !matches!(c.job, SettledJob::None | SettledJob::Ready))
}

/// One row of the panel on the chat's 12 pt rail: status on the left,
/// controls at the right end.
fn bar() -> El {
    row()
        .w_full()
        .min_h(CAPTURE.bar_h)
        .px(12.)
        .py(METRICS.label_gap)
        .gap(METRICS.label_gap)
        .center_y()
}

fn spacer(note: Option<El>) -> El {
    row().grow(1.).shrink().min_w(0.).children(note)
}

fn button<S: 'static>(p: Paint, control: Control, state: HudState<S>) -> El {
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
        .h(CAPTURE.control_h)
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
fn dot() -> El {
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

fn meter(p: Paint, level: f32) -> El {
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
                .fill(p.text().alpha(0.85)),
        );
    }
    bars
}

fn keycap(p: Paint, label: &str) -> El {
    row()
        .h(CAPTURE.keycap_h)
        .px(CAPSULE.chip_inset + CAPSULE.row_gap)
        .center_y()
        .radius(p.k.radius.sm)
        .border(p.hair, p.text().alpha(0.16))
        .fill(p.text().alpha(0.04))
        .a11y_hidden()
        .child(text(label).font(p.meta()).color(p.muted()))
}

/// The live status a walkthrough shows wherever it is drawn: what the pen
/// is doing, or how many marks the take holds.
fn status_note(p: Paint, c: &Capture) -> Option<El> {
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

fn clock(p: Paint, c: &Capture) -> El {
    let seconds = c.elapsed.as_secs();
    text(format!("{:02}:{:02}", seconds / 60, seconds % 60))
        .font(p.clock())
        .color(p.text())
}

/// What the live row says after its meter: the last seconds before the
/// take stops, the pen or mark count, else that the view is private.
fn live_note(p: Paint, c: &Capture) -> Option<El> {
    if !c.remaining.is_zero() && c.remaining.as_secs_f32() <= 5. {
        return Some(
            text(tr_fill(
                "Recording stops in {} s",
                &c.remaining.as_secs_f32().ceil().to_string(),
            ))
            .font(p.meta())
            .color(p.warning()),
        );
    }
    status_note(p, c).or_else(|| {
        c.private
            .then(|| text(tr("Private view")).font(p.meta()).color(p.warning()))
    })
}

/// The live row, shared by a Hold, a walkthrough from the shortcut, and one
/// started from the chat: dot, clock, meter and note, then the controls. A
/// Hold cancels on press, with Esc beside it; a walkthrough sends with ↑ and
/// cancels with ✕.
fn recording<S: 'static>(
    p: Paint,
    dark: bool,
    c: &Capture,
    show_keys: bool,
    state: HudState<S>,
) -> El {
    let status = bar()
        .child(dot())
        .child(clock(p, c))
        .child(meter(p, c.level))
        .child(spacer(live_note(p, c).map(El::truncate)));
    if c.phase == InputPhase::Hold {
        return status
            .child(button(p, Control::Cancel, state))
            .child(keycap(p, tr("Esc")));
    }
    let send = round_send(
        p,
        dark,
        "capture-send",
        tr("Send to Slippy"),
        c.phase != InputPhase::Unlocking,
        show_keys.then_some("⌘↵"),
        move |model: &mut S, tx: &mut Tx| state(model).control(Control::Send, tx),
    );
    let cancel = round_cancel(
        p,
        dark,
        "capture-cancel",
        tr("Cancel capture"),
        show_keys.then_some("⌘."),
        move |model: &mut S, tx: &mut Tx| state(model).control(Control::Cancel, tx),
    );
    status.child(row().gap(6.).center_y().child(send).child(cancel))
}

fn undo<S: 'static>(p: Paint, c: &Capture, state: HudState<S>) -> El {
    let (w, h) = (CAPTURE.undo_w, CAPTURE.control_h);
    let r = p.k.radius.md;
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
            p.text().alpha(0.65),
        )
        .view_box(w, h);
    el().size(w, h)
        .child(button(p, Control::Undo, state).w(w))
        .child(
            canvas(ring)
                .absolute(0., 0.)
                .size(w, h)
                .inert()
                .a11y_hidden(),
        )
}

fn stopped<S: 'static>(p: Paint, dark: bool, c: &Capture, state: HudState<S>) -> El {
    let label = |s: &str| text(s).font(p.strong()).color(p.text());
    let copy = |s: &str| spacer(Some(label(s).grow(1.).shrink().min_w(0.).wrap()));
    if let Some((hint, _)) = c.hint {
        let sent = hint == "Sent to Slippy";
        return bar()
            .children(sent.then(|| status_dot(p.success()).a11y_hidden()))
            .child(copy(tr(hint)))
            .children(sent.then(|| button(p, Control::Open, state)));
    }
    match c.job {
        SettledJob::Grace => bar().child(copy(tr("Cancelled"))).child(undo(p, c, state)),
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
            bar()
                .child(status_dot(if failed { p.danger() } else { p.faint() }).a11y_hidden())
                .child(copy(detail))
                .child(button(p, Control::Discard, state))
                .child(if failed {
                    button(p, Control::Retry, state)
                } else {
                    button(p, Control::Send, state).disabled(!c.can_send)
                })
        }
        _ => bar()
            .child(mini_pulsing_dot(p, dark))
            .child(copy(tr("Sending to Slippy…"))),
    }
}

/// The capture's glass panel, the chat card's own surface and width. While
/// recording it is keyed `recording`, so the HUD's window layout of that key
/// keeps the pen off it.
pub(super) fn panel<S: 'static>(hud: &SlippyHud, p: Paint, dark: bool, state: HudState<S>) -> El {
    let c = &hud.capture;
    let show_keys = hud.cmd_held && hud.mode == super::hud_gesture::HudMode::Interactive;
    let (key, body) = if c.phase.live() {
        ("recording", recording(p, dark, c, show_keys, state))
    } else {
        ("capture-panel", stopped(p, dark, c, state))
    };
    single_glass(p, dark, key, hud.panel_width()).child(body)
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

/// The full-screen layer under a capture's panel: its marks, and the shield
/// a Hold draws boxes on.
pub(super) fn layer<S: 'static>(hud: &SlippyHud, p: Paint, state: HudState<S>) -> El {
    let root = col()
        .key("slippy-capture")
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .child(marks_overlay(hud, p));
    if !hud.capture.phase.shield() {
        return root;
    }
    root.child(
        el().key("capture-shield")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .hit()
            .on_drag(move |s: &mut S, d: &mut rune::Drag, tx| {
                state(s).capture.drag(d);
                tx.instant();
            }),
    )
}

/// With the chat hidden, the panel sits alone where the chat card would,
/// centred at the right edge.
pub(super) fn view<S: 'static>(hud: &SlippyHud, p: Paint, dark: bool, state: HudState<S>) -> El {
    let stage = row()
        .key("slippy-capture-stage")
        .w_full()
        .h_full()
        .pt(MODAL.margin + hud.insets.top)
        .pr(MODAL.margin + hud.insets.right)
        .pb(MODAL.margin + hud.insets.bottom)
        .pl(MODAL.margin + hud.insets.left)
        .justify_end()
        .center_y()
        .child(panel(hud, p, dark, state));
    col()
        .w_full()
        .h_full()
        .child(layer(hud, p, state))
        .child(stage)
}
