//! The single-conversation peek: the latest message and what Slippy is doing.
use super::*;
use crate::rune_ui::controls::status_dot;

const SINGLE_PEEK_W: f32 = 312.0;

fn header_dot(hud: &SlippyHud, p: Paint, dark: bool) -> El {
    let idle = p.text().alpha(if dark { 0.24 } else { 0.20 });
    let dot = if hud.sending() {
        pulsing_dot(slate_accent(p, dark))
    } else if let Some(task) = hud.selected() {
        let unread = hud.snapshot.unread.contains(&task.ts);
        match task.status {
            Status::Running => pulsing_dot(slate_accent(p, dark)),
            Status::Waiting => pulsing_dot(p.warning()),
            Status::Failed => status_dot(p.danger()),
            Status::Queued => status_dot(p.faint()),
            Status::Done if unread => status_dot(slate_accent(p, dark)),
            Status::Done => status_dot(idle),
        }
    } else {
        status_dot(idle)
    };
    dot.key("status-dot").a11y_hidden()
}

pub(super) fn peek_panel<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    state: HudState<S>,
) -> El {
    let age = hud.selected().map(|task| age_for(hud, task.updated_at));
    let header = row()
        .key("peek-header")
        .gap(8.0)
        .center_y()
        .child(header_dot(hud, p, dark))
        .child(
            text(tr("Slippy"))
                .key("title")
                .font(p.strong())
                .color(p.text())
                .grow(1.0)
                .shrink()
                .truncate(),
        )
        .children(age.filter(|a| !a.is_empty()).map(|age| {
            text(&age)
                .key("time")
                .font(p.tabular(p.meta()))
                .color(p.faint())
        }));

    let live = hud.live_stream();
    let preview_text: Option<&str> = live
        .filter(|l| !l.text.is_empty())
        .map(|l| l.text.as_str())
        .or_else(|| {
            hud.detail().and_then(|detail| {
                detail
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.role == Role::Assistant && !m.text.trim().is_empty())
                    .or_else(|| detail.messages.last())
                    .map(|m| m.text.as_str())
            })
        });
    let phase_label: Option<String> = live
        .map(|l| {
            if l.phase.is_empty() {
                tr("Working…").to_owned()
            } else {
                l.phase.clone()
            }
        })
        .or_else(|| {
            hud.selected()
                .filter(|task| task.status.active())
                .map(|_| tr("Working…").to_owned())
        });

    let active_tasks = hud.active_background_tasks();
    let has_bg_activity = phase_label.is_none() && !active_tasks.is_empty();

    let mut content = col().px(12.0).py(12.0).gap(8.0).child(header);
    if let Some(preview) = preview_text {
        let (bg, border) = assistant_surface(p, dark);
        content = content.child(
            col()
                .w_full()
                .px(10.0)
                .py(7.0)
                .corners([12.0, 12.0, 12.0, 4.0])
                .continuous_corners()
                .fill(bg)
                .border(p.hair, border)
                .child(
                    text(preview)
                        .key("latest-message")
                        .font(p.row_title())
                        .color(p.text())
                        .wrap_anywhere()
                        .min_w(0.0)
                        .max_lines(4),
                ),
        );
    } else if phase_label.is_none() && !has_bg_activity {
        content = content.child(
            text(tr("No messages yet"))
                .key("empty")
                .font(p.description())
                .color(p.muted()),
        );
    }

    if let Some(phase) = phase_label {
        content = content.child(
            row()
                .gap(6.0)
                .center_y()
                .child(mini_pulsing_dot(p, dark))
                .child(
                    text(&phase)
                        .key("live-phase")
                        .font(p.meta())
                        .color(p.muted()),
                ),
        );
    } else if let Some(first) = active_tasks.first() {
        let total = active_tasks.len();
        let copy = bg_activity_text(first);
        content = content.child(
            row()
                .key("slippy-hud-bg-activity")
                .w_full()
                .gap(6.0)
                .center_y()
                .child(bg_activity_dot(&first.status, p, dark))
                .child(
                    text(&copy)
                        .key("slippy-hud-bg-activity-text")
                        .font(p.meta())
                        .color(p.muted())
                        .grow(1.0)
                        .shrink()
                        .truncate(),
                )
                .children((total > 1).then(|| {
                    text(format!("+{}", total - 1))
                        .key("slippy-hud-bg-activity-more")
                        .font(p.tabular(p.meta()))
                        .color(p.faint())
                })),
        );
    }

    single_glass(p, dark, "slippy-hud-thread", SINGLE_PEEK_W)
        .hover(p.text().alpha(if dark { 0.04 } else { 0.025 }))
        .role("button")
        .label(tr("Open Slippy"))
        .on_press(move |model: &mut S, tx: &mut Tx| state(model).open(tx))
        .cursor(rune::Cursor::Pointer)
        .child(content)
}
