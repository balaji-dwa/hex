//! Secondary cards and banners for the Skydive Lab pane:
//! Action Trace feed, safety approval banner, loopback status banner,
//! voice steering strip, and per-step latency telemetry.

use rune::{El, Tx, col, el, row, text};

use super::super::Ui;
use super::super::controls::{ButtonKind, METRICS, Paint, button_enabled, card_surface};
use super::super::lists::{Tone, status_pill, tone_tag};
use crate::slippy::skydive_lab::{
    self, ActionTraceItem, Command, PendingConfirm, SkydiveLabSnapshot,
};

const TEST_REDIRECT_PHRASE: &str = "Wait, switch to Settings and turn on Do Not Disturb";
const MAX_VISIBLE_TRACE_ROWS: usize = 5;

pub(super) fn action_trace_card(p: Paint, snap: &SkydiveLabSnapshot) -> El {
    let total = snap.action_trace.len();
    let count_label = if total > MAX_VISIBLE_TRACE_ROWS {
        format!("Latest {MAX_VISIBLE_TRACE_ROWS} of {total}")
    } else if total == 1 {
        "1 entry".to_owned()
    } else {
        format!("{total} entries")
    };

    let mut header = row()
        .key("skydive-trace-header")
        .px(METRICS.row_px)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .child(field_label(p, "Action trace"))
        .child(
            text(count_label)
                .key("skydive-trace-count")
                .font(p.tabular(p.meta()))
                .color(p.faint())
                .grow(1.0)
                .shrink(),
        );

    if snap.is_read_only() {
        header = header.child(tone_tag(
            p,
            "skydive-trace-readonly-tag",
            "Trace only",
            Tone::Warning,
        ));
    } else if snap.running {
        header = header.child(status_pill(
            p,
            "skydive-trace-live-pill",
            "Live",
            Tone::Success,
        ));
    }

    let mut body = col().key("skydive-trace-rows").px(12.0).py(8.0).gap(4.0);
    if snap.action_trace.is_empty() {
        body = body.child(
            text("No actions traced yet — press Play or Step to record")
                .key("skydive-trace-empty")
                .font(p.description())
                .color(p.faint())
                .px(4.0)
                .py(4.0),
        );
    } else {
        for (idx, item) in snap
            .action_trace
            .iter()
            .rev()
            .take(MAX_VISIBLE_TRACE_ROWS)
            .enumerate()
        {
            body = body.child(trace_row(p, idx, item));
        }
    }

    card_surface(p, "skydive-trace-card")
        .child(header)
        .child(hairline(p, "skydive-trace-sep"))
        .child(body)
}

fn trace_row(p: Paint, idx: usize, item: &ActionTraceItem) -> El {
    let action_kind = if item.action_kind.is_empty() {
        "sense"
    } else {
        item.action_kind.as_str()
    };
    let kind_tone = if item.irreversible {
        Tone::Danger
    } else {
        Tone::Accent
    };
    let target = if !item.target_label.is_empty() {
        item.target_label.as_str()
    } else if !item.app.is_empty() {
        item.app.as_str()
    } else {
        item.reason
            .as_deref()
            .filter(|r| !r.is_empty())
            .unwrap_or("—")
    };
    let (outcome_label, outcome_tone) = trace_outcome(item);
    let latency = format!("{:.1} ms", item.decision_ms);

    row()
        .key(format!("skydive-trace-row-{idx}"))
        .px(8.0)
        .py(4.0)
        .gap(8.0)
        .center_y()
        .radius(p.k.radius.sm)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak)
        .child(
            text(format!("#{}", item.step))
                .key("step")
                .font(p.tabular(p.meta()))
                .color(p.muted()),
        )
        .child(tone_tag(p, &format!("kind-{idx}"), action_kind, kind_tone))
        .child(
            text(target)
                .key("target")
                .font(p.description())
                .color(p.text())
                .grow(1.0)
                .shrink()
                .truncate(),
        )
        .child(
            text(latency)
                .key("decision-ms")
                .font(p.tabular(p.meta()))
                .color(p.muted()),
        )
        .child(tone_tag(
            p,
            &format!("outcome-{idx}"),
            outcome_label,
            outcome_tone,
        ))
}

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

pub(super) fn safety_banner(p: Paint, confirm: &PendingConfirm, busy: bool) -> El {
    let approve_id = confirm.action_id.clone();
    let deny_id = confirm.action_id.clone();
    row()
        .key("skydive-safety-banner")
        .role("alert")
        .label("Safety confirmation required")
        .px(METRICS.row_px)
        .py(12.0)
        .gap(16.0)
        .center_y()
        .radius(p.k.radius.lg)
        .fill(p.k.c.warning.bg)
        .border(p.hair, p.k.c.warning.border)
        .child(
            col()
                .key("skydive-safety-copy")
                .gap(4.0)
                .grow(1.0)
                .shrink()
                .child(
                    row()
                        .key("skydive-safety-header")
                        .gap(8.0)
                        .center_y()
                        .child(tone_tag(
                            p,
                            "skydive-confirm-tag",
                            "Approval required",
                            Tone::Warning,
                        ))
                        .child(
                            text(&confirm.kind)
                                .key("skydive-confirm-kind")
                                .font(p.k.ty.mono)
                                .color(p.muted()),
                        ),
                )
                .child(
                    text(&confirm.reason)
                        .key("skydive-confirm-reason")
                        .font(p.strong())
                        .color(p.text())
                        .wrap(),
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
                    text(format!("Loopback target: {origin}"))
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

pub(super) fn interrupt_badge_label(halted: bool, voice_steering: bool) -> &'static str {
    if halted {
        "Halted · Resume to continue"
    } else if voice_steering {
        "Esc + voice stop armed"
    } else {
        "Esc stop armed"
    }
}

pub(super) fn voice_strip(ui: &Ui, p: Paint) -> El {
    let lab = &ui.skydive_lab;
    let snap = &lab.snapshot;
    let model = crate::transcription::models::definition(ui.settings.transcription.model);
    let halted = is_halted(&snap.status);
    let esc_label = interrupt_badge_label(halted, lab.voice_steering);
    let steer_label = if lab.voice_steering {
        "Voice steering: On"
    } else {
        "Voice steering: Off"
    };

    card_surface(p, "skydive-voice-card")
        .child(
            row()
                .key("skydive-voice-header")
                .min_h(METRICS.row_h)
                .px(METRICS.row_px)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .flex_wrap()
                .child(
                    row()
                        .key("skydive-speech-model")
                        .gap(8.0)
                        .center_y()
                        .grow(1.0)
                        .shrink()
                        .child(tone_tag(p, "skydive-model-tag", &model.name, Tone::Accent))
                        .child(status_pill(
                            p,
                            "skydive-esc-status",
                            esc_label,
                            if halted { Tone::Danger } else { Tone::Neutral },
                        )),
                )
                .child(
                    row()
                        .key("skydive-voice-actions")
                        .gap(8.0)
                        .center_y()
                        .child(button_enabled(
                            p,
                            "skydive-voice-capture",
                            steer_label,
                            ButtonKind::Secondary,
                            true,
                            |ui: &mut Ui, _: &mut Tx| {
                                ui.skydive_lab.voice_steering = !ui.skydive_lab.voice_steering;
                                skydive_lab::set_voice_capture_active(
                                    ui.skydive_lab.voice_steering,
                                );
                            },
                        ))
                        .child(button_enabled(
                            p,
                            "skydive-voice-redirect",
                            "Test voice redirect",
                            ButtonKind::Secondary,
                            true,
                            |ui: &mut Ui, _: &mut Tx| {
                                ui.skydive_lab.dispatch(Command::SendVoice {
                                    text: TEST_REDIRECT_PHRASE.to_owned(),
                                    is_final: true,
                                    asr_latency_ms: 48.0,
                                });
                            },
                        )),
                ),
        )
        .child(hairline(p, "skydive-voice-sep"))
        .child(
            row()
                .key("skydive-transcript-row")
                .px(METRICS.row_px)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .child(field_label(p, "Live transcript"))
                .child(
                    text(if snap.live_transcript.is_empty() {
                        "Speak with Hex dictation or click Test voice redirect"
                    } else {
                        &snap.live_transcript
                    })
                    .key("skydive-live-transcript")
                    .font(p.description())
                    .color(if snap.live_transcript.is_empty() {
                        p.faint()
                    } else {
                        p.text()
                    })
                    .grow(1.0)
                    .shrink()
                    .wrap(),
                )
                .child(
                    text(format!("speech #{}", snap.speech_epoch))
                        .key("skydive-speech-epoch")
                        .font(p.tabular(p.meta()))
                        .color(p.faint()),
                ),
        )
}

pub(super) fn telemetry_strip(p: Paint, snap: &SkydiveLabSnapshot) -> El {
    let t = snap.last_timings;
    let ms = |value: Option<f64>| value.map_or_else(|| "—".to_owned(), |v| format!("{v:.1} ms"));
    card_surface(p, "skydive-telemetry-card").child(
        row()
            .key("skydive-telemetry-row")
            .px(METRICS.row_px)
            .py(8.0)
            .gap(16.0)
            .center_y()
            .flex_wrap()
            .child(metric_pair(
                p,
                "capture",
                "Capture",
                &ms(t.map(|v| v.capture_ms)),
            ))
            .child(metric_pair(p, "diff", "Diff", &ms(t.map(|v| v.diff_ms))))
            .child(metric_pair(p, "asr", "ASR", &ms(t.map(|v| v.asr_ms))))
            .child(metric_pair(
                p,
                "decision",
                "Decision",
                &ms(t.map(|v| v.decision_ms)),
            ))
            .child(metric_pair(p, "exec", "Exec", &ms(t.map(|v| v.exec_ms))))
            .child(metric_pair(p, "total", "Total", &ms(t.map(|v| v.total_ms))))
            .child(metric_pair(
                p,
                "frame-gen",
                "Frame gen",
                &format!("#{}", snap.frame_gen),
            ))
            .child(metric_pair(
                p,
                "preempt-epoch",
                "Preempt epoch",
                &format!("#{}", snap.preemption_epoch),
            )),
    )
}

pub(super) fn metric_pair(p: Paint, key: &str, label: &str, value: &str) -> El {
    col()
        .key(format!("metric-{key}"))
        .gap(2.0)
        .child(text(label).key("label").font(p.meta()).color(p.muted()))
        .child(
            text(value)
                .key("value")
                .font(p.tabular(p.strong()))
                .color(p.text()),
        )
}

pub(super) fn field_label(p: Paint, label: &str) -> El {
    text(label)
        .key("label")
        .font(p.k.ty.small_medium)
        .color(p.muted())
}

pub(super) fn hairline(p: Paint, key: &str) -> El {
    el().key(key).h(p.hair).fill(p.k.c.border_muted)
}

pub(super) fn is_halted(status: &str) -> bool {
    matches!(status, "halted" | "paused" | "preempted")
}
