//! All positions are display-local points. Marks never contribute a hit
//! region. Only the live pen or box shield extends beyond the controls.
use super::{
    hud::{Capture, Control, Mark, Shape, SlippyHud},
    hud_gesture::{InkState, InputPhase, SettledJob},
    hud_view::HudState,
};
use crate::desktop::i18n::{tr, tr_fill};
use crate::rune_ui::controls::{CAPSULE, METRICS, MODAL, Paint, capsule_confirm, status_dot};
use rune::{Anim, El, LineCap, Tx, canvas, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize};

struct Metrics {
    stroke: f32,
    badge: f32,
    stale_opacity: f32,
    tint: f32,
    undo_w: f32,
}

const CAPTURE: Metrics = Metrics {
    stroke: 2.,
    badge: 20.,
    stale_opacity: 0.35,
    tint: 0.12,
    undo_w: 96.,
};

fn shell(p: Paint, mut body: El) -> El {
    for shadow in &p.k.elevation.overlay {
        body = body.box_shadow(*shadow);
    }
    body.radius(CAPSULE.radius)
        .continuous_corners()
        .fill(p.k.c.bg_base)
        .border(p.hair, p.k.c.border_base)
        .hit()
}

fn banner() -> El {
    row()
        .h(CAPSULE.banner_h)
        .pl(CAPSULE.text_rail())
        .pr(CAPSULE.button_inset)
        .center_y()
        .gap(METRICS.label_gap)
}

pub(super) fn button<S: 'static>(p: Paint, control: Control, state: HudState<S>) -> El {
    let (key, copy, label) = match control {
        Control::Cancel => ("capture-cancel", tr("Cancel"), tr("Cancel capture")),
        Control::Show => ("capture-show", tr("Show Slippy"), tr("Show Slippy")),
        Control::Undo => ("capture-undo", tr("Undo"), tr("Undo cancel")),
        Control::Send => ("capture-send", tr("Send"), tr("Send to Slippy")),
        Control::Retry => ("capture-retry", tr("Retry"), tr("Retry")),
        Control::Discard => ("capture-discard", tr("Discard"), tr("Discard")),
        Control::Open => ("capture-open", tr("Open"), tr("Open Slippy chat")),
        _ => unreachable!("confirmation and chip use their own controls"),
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

fn mark(p: Paint, m: &Mark, number: usize, view: u64) -> El {
    let warning = p.warning();
    let mut layer = el()
        .key(format!("capture-mark-{number}"))
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .role("group")
        .label(tr_fill("Highlight {}", &number.to_string()))
        .opacity(if m.generation == view {
            1.
        } else {
            CAPTURE.stale_opacity
        });
    match &m.shape {
        Shape::Box(a, b) => {
            let point = Mark::point(*a, *b);
            let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
            let radius = CAPTURE.badge / 2.;
            if !point {
                layer = layer.child(
                    el().absolute(x, y)
                        .size(
                            (a[0] - b[0]).abs().max(CAPTURE.stroke),
                            (a[1] - b[1]).abs().max(CAPTURE.stroke),
                        )
                        .radius(p.k.radius.xs)
                        .border(CAPTURE.stroke, warning)
                        .fill(warning.alpha(CAPTURE.tint)),
                );
            }
            layer.child(
                el().key("badge")
                    .absolute((x - radius).max(0.), (y - radius).max(0.))
                    .size(CAPTURE.badge, CAPTURE.badge)
                    .radius(radius)
                    .fill(warning)
                    .center()
                    .child(
                        text(number.to_string())
                            .font(p.tabular(p.strong()))
                            .color(p.k.c.bg_base)
                            .a11y_hidden(),
                    ),
            )
        }
        Shape::Ink(points) => {
            let path = rune::Shape::new().stroke_with(
                points.clone(),
                false,
                CAPTURE.stroke * 2.,
                LineCap::Round,
                warning,
            );
            layer.child(canvas(path).w_full().h_full().inert())
        }
    }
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
                .radius(p.k.radius.xs)
                .fill(p.text()),
        );
    }
    bars
}

fn recording<S: 'static>(p: Paint, c: &Capture, state: HudState<S>) -> El {
    let seconds = c.elapsed.as_secs();
    let count = c.marks.len() + usize::from(c.active.is_some());
    let last_seconds = !c.remaining.is_zero() && c.remaining.as_secs_f32() <= 5.;
    let info = banner()
        .key("recording")
        .child(status_dot(p.danger()).a11y_hidden())
        .child(
            text(format!("{:02}:{:02}", seconds / 60, seconds % 60))
                .font(p.clock())
                .color(p.muted()),
        )
        .child(meter(p, c.level))
        .child(
            text(tr_fill("Marks {}", &count.to_string()))
                .font(p.tabular(p.meta()))
                .color(p.muted()),
        )
        .children(last_seconds.then(|| {
            text(tr_fill(
                "Recording stops in {} s",
                &c.remaining.as_secs_f32().ceil().to_string(),
            ))
            .font(p.meta())
            .color(p.warning())
        }))
        .children(
            c.private
                .then(|| text(tr("Private view")).font(p.meta()).color(p.warning())),
        );
    if c.phase == InputPhase::Hold {
        let cancel = banner()
            .key("floating-cancel")
            .pl(CAPSULE.button_inset)
            .child(button(p, Control::Cancel, state))
            .child(text(tr("Esc")).font(p.meta()).color(p.muted()));
        return row()
            .gap(METRICS.label_gap)
            .center_y()
            .child(shell(p, info.pr(CAPSULE.text_rail())))
            .child(shell(p, cancel));
    }
    let hint = match c.phase {
        InputPhase::Unlocking => tr("Release Fn + Option to interact"),
        InputPhase::Walk(InkState::Down) => tr("Drawing…"),
        _ => tr("Hold Shift to draw"),
    };
    shell(
        p,
        info.shrink()
            .min_w(0.)
            .child(
                text(hint)
                    .font(p.description())
                    .color(p.muted())
                    .shrink()
                    .truncate(),
            )
            .child(button(p, Control::Cancel, state))
            .child(button(p, Control::Send, state).disabled(c.phase == InputPhase::Unlocking)),
    )
}

fn undo<S: 'static>(p: Paint, c: &Capture, state: HudState<S>) -> El {
    let (w, h) = (CAPTURE.undo_w, CAPSULE.close);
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
        .stroke_with(path, false, CAPTURE.stroke, LineCap::Round, p.warning())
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

fn stopped<S: 'static>(p: Paint, c: &Capture, state: HudState<S>) -> El {
    let label = |s: &str| text(s).font(p.strong()).color(p.text()).truncate().shrink();
    let body = if let Some((hint, _)) = c.hint {
        banner()
            .child(label(tr(hint)))
            .children((hint == "Sent to Slippy").then(|| button(p, Control::Open, state)))
    } else if c.confirm {
        capsule_confirm(
            p,
            tr("Discard recording?"),
            tr("This removes the visual context and speech."),
            false,
            false,
            (tr("Keep"), move |s: &mut S, tx| {
                state(s).control(Control::Keep, tx)
            }),
            (tr("Discard"), move |s: &mut S, tx| {
                state(s).control(Control::Confirm, tx)
            }),
        )
    } else {
        match c.job {
            SettledJob::Grace => banner()
                .child(label(tr("Cancelled")))
                .child(undo(p, c, state)),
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
                    .child(label(detail).max_w(METRICS.copy_w))
                    .child(button(p, Control::Discard, state))
                    .child(if failed {
                        button(p, Control::Retry, state)
                    } else {
                        button(p, Control::Send, state).disabled(!c.can_send)
                    })
            }
            _ => banner()
                .pr(CAPSULE.text_rail())
                .child(label(tr("Sending to Slippy…"))),
        }
    };
    shell(p, body)
}

pub(super) fn view<S: 'static>(hud: &SlippyHud, p: Paint, state: HudState<S>) -> El {
    let c = &hud.capture;
    let mut root = col()
        .key("slippy-capture")
        .w_full()
        .h_full()
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT);
    if c.phase.live() {
        root = root.child(
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .border(CAPTURE.stroke, p.warning())
                .inert(),
        );
        for (i, m) in c.marks.iter().chain(&c.active).enumerate() {
            root = root.child(mark(p, m, i + 1, c.view));
        }
    }
    if c.phase.shield() {
        root = root.child(
            el().key("capture-shield")
                .absolute(0., 0.)
                .w_full()
                .h_full()
                .hit()
                .on_drag(move |s: &mut S, d: &mut rune::Drag, _| state(s).capture.drag(d)),
        );
    }
    let line = row()
        .w_full()
        .justify_end()
        .pr(MODAL.margin + hud.insets.right)
        .child(if c.phase.live() {
            recording(p, c, state)
        } else {
            stopped(p, c, state)
        });
    if c.phase == InputPhase::Hold {
        root = root.justify_center();
    } else {
        root = root.pt(MODAL.margin + hud.insets.top);
    }
    root.child(line)
}
