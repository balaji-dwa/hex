//! Minimal banners and helpers for the Skydive Lab pane:
//! safety approval prompt and offline loopback connection status.

use rune::{El, Tx, col, el, row, text};

use super::super::Ui;
use super::super::controls::{ButtonKind, METRICS, Paint, button_enabled};
use super::super::lists::{Tone, tone_tag};
#[cfg(test)]
use crate::slippy::skydive_lab::ActionTraceItem;
use crate::slippy::skydive_lab::{self, Command, PendingConfirm};

#[cfg(test)]
pub(super) fn trace_outcome(item: &ActionTraceItem) -> (&'static str, Tone) {
    if item.read_only {
        ("Trace only", Tone::Warning)
    } else if item.executed {
        ("Executed", Tone::Success)
    } else if item.irreversible {
        ("Blocked", Tone::Danger)
    } else {
        ("Blocked", Tone::Warning)
    }
}

#[cfg(test)]
pub(super) fn interrupt_badge_label(halted: bool, voice_steering: bool) -> &'static str {
    if halted {
        "Halted · Resume to continue"
    } else if voice_steering {
        "Esc + voice stop armed"
    } else {
        "Esc stop armed"
    }
}

pub(super) fn safety_banner(p: Paint, confirm: &PendingConfirm, busy: bool) -> El {
    let approve_id = confirm.action_id.clone();
    let deny_id = confirm.action_id.clone();
    row()
        .key("skydive-safety-banner")
        .role("alert")
        .label("Safety confirmation required")
        .px(METRICS.row_px)
        .py(10.0)
        .gap(14.0)
        .center_y()
        .radius(p.k.radius.lg)
        .fill(p.k.c.warning.bg)
        .border(p.hair, p.k.c.warning.border)
        .child(
            row()
                .key("skydive-safety-copy")
                .gap(8.0)
                .center_y()
                .grow(1.0)
                .shrink()
                .child(tone_tag(p, "skydive-confirm-tag", "Confirm", Tone::Warning))
                .child(
                    text(&confirm.reason)
                        .key("skydive-confirm-reason")
                        .font(p.strong())
                        .color(p.text())
                        .grow(1.0)
                        .shrink()
                        .truncate(),
                ),
        )
        .child(
            row()
                .key("skydive-safety-actions")
                .gap(8.0)
                .center_y()
                .child(button_enabled(
                    p,
                    "skydive-deny",
                    "Deny",
                    ButtonKind::Secondary,
                    !busy,
                    move |ui: &mut Ui, _: &mut Tx| {
                        ui.skydive_lab.dispatch(Command::Confirm {
                            action_id: deny_id.clone(),
                            approved: false,
                        });
                    },
                ))
                .child(button_enabled(
                    p,
                    "skydive-approve",
                    "Approve",
                    ButtonKind::Primary,
                    !busy,
                    move |ui: &mut Ui, _: &mut Tx| {
                        ui.skydive_lab.dispatch(Command::Confirm {
                            action_id: approve_id.clone(),
                            approved: true,
                        });
                    },
                )),
        )
}

pub(super) fn connection_banner(p: Paint, error: &str) -> El {
    let origin =
        skydive_lab::configured_origin().unwrap_or_else(|_| skydive_lab::DEFAULT_ORIGIN.to_owned());
    row()
        .key("skydive-connection-banner")
        .role("status")
        .label("Skydive Lab backend status")
        .px(METRICS.row_px)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .radius(p.k.radius.md)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak)
        .child(
            col()
                .key("skydive-connection-copy")
                .gap(2.0)
                .grow(1.0)
                .shrink()
                .child(
                    text(error)
                        .key("skydive-connection-error")
                        .font(p.description())
                        .color(p.muted())
                        .wrap(),
                )
                .child(
                    text(origin)
                        .key("skydive-connection-origin")
                        .font(p.k.ty.mono)
                        .color(p.faint()),
                ),
        )
        .child(button_enabled(
            p,
            "skydive-retry",
            "Retry",
            ButtonKind::Secondary,
            true,
            |ui: &mut Ui, _: &mut Tx| {
                ui.skydive_lab.dispatch(Command::Refresh);
            },
        ))
}

pub(super) fn hairline(p: Paint, key: &str) -> El {
    el().key(key).h(p.hair).fill(p.k.c.border_weak)
}

pub(super) fn is_halted(status: &str) -> bool {
    matches!(status, "halted" | "paused" | "preempted")
}
