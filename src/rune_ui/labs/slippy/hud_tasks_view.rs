use rune::{
    Color, El, Key, KeyEvent, ScrollSpec, Shadow, SystemMaterial, TextEdit, Tx, col, el, row, text,
    text_input,
};
use rune_kit::ScrollBar;
use rune_theme_opencode::icons::{ARROW_UP, CLOSE_SMALL};

use super::hud::{COMPOSER, SlippyHud};
use super::hud_gesture::HudMode;
use super::hud_view::{HudState, action_icon, age_for, divider};
use crate::desktop::i18n::tr;
use crate::rune_ui::controls::{Paint, pulsing_dot, status_dot};
use crate::slippy::{ActiveTaskStatusItem, AttachmentMeta, Role, Status};

const SINGLE_PANEL_W: f32 = 368.0;
const SINGLE_PEEK_W: f32 = 312.0;
const SINGLE_SCROLL_MAX_H: f32 = 440.0;
const PANEL_RADIUS: f32 = 18.0;
const BUBBLE_MAX_W: f32 = 276.0;
const BUBBLE_R: f32 = 16.0;
const BUBBLE_TIGHT_R: f32 = 5.0;
const GROUP_GAP: f32 = 3.0;
const TURN_GAP: f32 = 10.0;

fn slate() -> Color {
    rune::color::hex("#4E6A83").unwrap_or(Color::BLACK)
}

fn slate_hover() -> Color {
    rune::color::hex("#5A7894").unwrap_or_else(slate)
}

fn slate_accent(p: Paint, dark: bool) -> Color {
    if dark {
        rune::color::hex("#7EA1BF").unwrap_or_else(|| p.accent())
    } else {
        slate()
    }
}

fn single_glass(p: Paint, dark: bool, key: &str, width: f32) -> El {
    let border = if dark {
        p.text().alpha(0.09)
    } else {
        p.k.c.border_base.alpha(0.42)
    };
    let contact = Shadow::core_animation(
        0.0,
        1.0,
        2.0,
        Color::BLACK.alpha(if dark { 0.30 } else { 0.08 }),
    );
    let ambient = Shadow::core_animation(
        0.0,
        12.0,
        22.0,
        Color::BLACK.alpha(if dark { 0.36 } else { 0.14 }),
    );
    col()
        .key(key)
        .w(width)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .radius(PANEL_RADIUS)
        .continuous_corners()
        .system_material(SystemMaterial::Glass)
        .fill(p.k.c.bg_base.alpha(if dark { 0.84 } else { 0.90 }))
        .border(p.hair, border)
        .box_shadow(contact)
        .box_shadow(ambient)
        .hit()
}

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

fn mini_pulsing_dot(p: Paint, dark: bool) -> El {
    pulsing_dot(slate_accent(p, dark))
        .size(6.0, 6.0)
        .radius(3.0)
        .a11y_hidden()
}

fn bg_activity_dot(status: &str, p: Paint, dark: bool) -> El {
    if status.eq_ignore_ascii_case("running") {
        mini_pulsing_dot(p, dark)
    } else {
        status_dot(p.faint())
            .size(6.0, 6.0)
            .radius(3.0)
            .a11y_hidden()
    }
}

pub(super) fn bg_activity_text(item: &ActiveTaskStatusItem) -> String {
    let label = item.label.trim();
    if let Some(phase) = item
        .phase
        .as_deref()
        .map(str::trim)
        .filter(|phase| !phase.is_empty() && !phase.eq_ignore_ascii_case(label))
    {
        format!("{phase} · {label}")
    } else {
        label.to_owned()
    }
}

fn bg_activity_strip(
    item: &ActiveTaskStatusItem,
    idx: usize,
    total: usize,
    p: Paint,
    dark: bool,
) -> El {
    let copy = bg_activity_text(item);
    row()
        .key("slippy-hud-bg-activity")
        .w_full()
        .px(4.0)
        .gap(6.0)
        .center_y()
        .child(bg_activity_dot(&item.status, p, dark))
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
            text(format!("{}/{total}", idx + 1))
                .key("slippy-hud-bg-activity-count")
                .font(p.tabular(p.meta()))
                .color(p.faint())
        }))
}

fn assistant_surface(p: Paint, dark: bool) -> (Color, Color) {
    if dark {
        (p.text().alpha(0.09), p.text().alpha(0.08))
    } else {
        (p.text().alpha(0.055), p.k.c.border_muted)
    }
}

fn user_border(dark: bool) -> Color {
    if dark {
        Color::WHITE.alpha(0.14)
    } else {
        Color::BLACK.alpha(0.08)
    }
}

fn bubble_corners(role: Role, prev_same: bool) -> [f32; 4] {
    let top_inner = if prev_same { BUBBLE_TIGHT_R } else { BUBBLE_R };
    match role {
        Role::User => [BUBBLE_R, top_inner, BUBBLE_TIGHT_R, BUBBLE_R],
        Role::Assistant => [top_inner, BUBBLE_R, BUBBLE_R, BUBBLE_TIGHT_R],
    }
}

pub(super) fn view<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    root: El,
    state: HudState<S>,
) -> El {
    let panel = if hud.mode == HudMode::Interactive {
        interactive_panel(hud, p, dark, state)
    } else {
        peek_panel(hud, p, dark, state)
    };
    let stage = row()
        .key("slippy-hud-stage")
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .justify_end()
        .center_y()
        .child(panel);
    root.child(stage)
}

fn interactive_panel<S: 'static>(hud: &SlippyHud, p: Paint, dark: bool, state: HudState<S>) -> El {
    let age = hud.selected().map(|task| age_for(hud, task.updated_at));
    let header = row()
        .key("thread-header")
        .h(44.0)
        .pl(14.0)
        .pr(8.0)
        .gap(8.0)
        .center_y()
        .child(header_dot(hud, p, dark))
        .child(
            text(tr("Slippy"))
                .key("title")
                .font(p.title())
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
        }))
        .child(action_icon(
            p,
            "close",
            &CLOSE_SMALL,
            tr("Close"),
            move |model, tx| state(model).close(tx),
        ));

    let scroll_key = hud
        .selected()
        .map(|task| format!("conversation-{}", task.ts))
        .unwrap_or_else(|| "conversation-single".to_owned());

    let viewport = col()
        .key(scroll_key)
        .shrink()
        .min_h(0.0)
        .max_h(SINGLE_SCROLL_MAX_H)
        .scroll(ScrollSpec { stick_bottom: true })
        .child(messages_column(hud, p, dark))
        .scroll_bar(p.k);

    single_glass(p, dark, "slippy-hud-thread", SINGLE_PANEL_W)
        .child(header)
        .child(divider(p, dark))
        .child(viewport)
        .child(divider(p, dark))
        .child(composer_tray(hud, p, dark, state))
}

fn messages_column(hud: &SlippyHud, p: Paint, dark: bool) -> El {
    let live = hud.live_stream();
    let pending_text = hud.pending_text();
    let task = hud.selected();

    let Some(detail) = hud.detail() else {
        if let Some(pending) = pending_text {
            return col()
                .key("messages")
                .px(12.0)
                .py(12.0)
                .child(optimistic_bubble_row(pending, p, dark, false, 0.0))
                .child(sending_caption_row(p));
        }
        if let Some(Err(error)) = &hud.snapshot.detail {
            return col().key("messages").px(16.0).py(24.0).child(
                text(tr(error.message()))
                    .key("detail-state")
                    .font(p.description())
                    .color(p.muted())
                    .wrap(),
            );
        }
        if task.is_some() {
            return col().key("messages").px(16.0).py(24.0).child(
                text(tr("Loading…"))
                    .key("detail-state")
                    .font(p.description())
                    .color(p.muted()),
            );
        }
        return col()
            .key("messages")
            .px(16.0)
            .py(28.0)
            .gap(4.0)
            .child(
                text(tr("Ask Slippy anything"))
                    .key("empty-title")
                    .font(p.strong())
                    .color(p.text()),
            )
            .child(
                text(tr("Press Return to send"))
                    .key("empty-subtitle")
                    .font(p.description())
                    .color(p.muted()),
            );
    };

    let task_ts = detail.task.ts.as_str();
    let show_pending = pending_text.filter(|pending| {
        detail
            .messages
            .last()
            .is_none_or(|last| last.role != Role::User || last.text.trim() != *pending)
    });
    let phase_label: Option<String> = if show_pending.is_some() {
        None
    } else if let Some(live) = live {
        Some(if live.phase.is_empty() {
            tr("Working…").to_owned()
        } else {
            live.phase.clone()
        })
    } else if detail.task.status.active() {
        Some(tr("Working…").to_owned())
    } else {
        None
    };

    let mut list = col().key("messages").px(12.0).py(12.0);
    let mut prev_role: Option<Role> = None;

    for message in &detail.messages {
        let prev_same = prev_role == Some(message.role);
        let gap = match prev_role {
            None => 0.0,
            Some(_) if prev_same => GROUP_GAP,
            Some(_) => TURN_GAP,
        };
        list = list.child(message_bubble_row(
            hud,
            p,
            dark,
            task_ts,
            &message.ts,
            message.role,
            &message.text,
            &message.files,
            prev_same,
            gap,
        ));
        prev_role = Some(message.role);
    }

    if let Some(pending) = show_pending {
        let prev_same = prev_role == Some(Role::User);
        let gap = match prev_role {
            None => 0.0,
            Some(_) if prev_same => GROUP_GAP,
            Some(_) => TURN_GAP,
        };
        list = list
            .child(optimistic_bubble_row(pending, p, dark, prev_same, gap))
            .child(sending_caption_row(p));
        prev_role = Some(Role::User);
    }

    let streaming_text = live.filter(|l| !l.text.is_empty());
    if let Some(live) = streaming_text {
        let prev_same = prev_role == Some(Role::Assistant);
        let gap = match prev_role {
            None => 0.0,
            Some(_) if prev_same => GROUP_GAP,
            Some(_) => TURN_GAP,
        };
        let (bg, border) = assistant_surface(p, dark);
        let bubble = col()
            .key("message-streaming")
            .max_w(BUBBLE_MAX_W)
            .shrink()
            .min_w(0.0)
            .px(12.0)
            .py(8.0)
            .corners(bubble_corners(Role::Assistant, prev_same))
            .continuous_corners()
            .fill(bg)
            .border(p.hair, border)
            .child(
                text(&live.text)
                    .key("body")
                    .font(p.row_title())
                    .color(p.text())
                    .wrap(),
            );
        list = list.child(row().w_full().justify_start().mt(gap).child(bubble));
        if let Some(phase) = &phase_label {
            list = list.child(
                row()
                    .w_full()
                    .justify_start()
                    .pl(6.0)
                    .mt(4.0)
                    .gap(6.0)
                    .center_y()
                    .child(mini_pulsing_dot(p, dark))
                    .child(
                        text(phase)
                            .key("live-phase")
                            .font(p.meta())
                            .color(p.muted()),
                    ),
            );
        }
    } else if let Some(phase) = phase_label {
        let gap = match prev_role {
            None => 0.0,
            Some(Role::Assistant) => GROUP_GAP,
            Some(Role::User) => TURN_GAP,
        };
        let (bg, border) = assistant_surface(p, dark);
        let bubble = row()
            .key("phase-bubble")
            .px(12.0)
            .py(8.0)
            .gap(6.0)
            .center_y()
            .corners([BUBBLE_R, BUBBLE_R, BUBBLE_R, BUBBLE_TIGHT_R])
            .continuous_corners()
            .fill(bg)
            .border(p.hair, border)
            .child(mini_pulsing_dot(p, dark))
            .child(
                text(&phase)
                    .key("live-phase")
                    .font(p.meta())
                    .color(p.muted()),
            );
        list = list.child(row().w_full().justify_start().mt(gap).child(bubble));
    }

    list
}

#[allow(clippy::too_many_arguments)]
fn message_bubble_row(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    task_ts: &str,
    msg_ts: &str,
    role: Role,
    body_text: &str,
    files: &[AttachmentMeta],
    prev_same: bool,
    gap: f32,
) -> El {
    let has_text = !body_text.trim().is_empty();
    let image_only = !has_text && !files.is_empty();
    let text_color = match role {
        Role::User => p.k.c.text_contrast,
        Role::Assistant => p.text(),
    };

    let mut bubble = col()
        .key(format!("message-{msg_ts}"))
        .max_w(BUBBLE_MAX_W)
        .shrink()
        .min_w(0.0)
        .gap(6.0)
        .corners(bubble_corners(role, prev_same))
        .continuous_corners();

    bubble = if image_only {
        bubble.padding(6.0)
    } else {
        bubble.px(12.0).py(8.0)
    };

    bubble = match role {
        Role::User => bubble.fill(slate()).border(p.hair, user_border(dark)),
        Role::Assistant => {
            let (bg, border) = assistant_surface(p, dark);
            bubble.fill(bg).border(p.hair, border)
        }
    };

    if has_text {
        bubble = bubble.child(
            text(body_text)
                .key("body")
                .font(p.row_title())
                .color(text_color)
                .wrap(),
        );
    }

    if !files.is_empty() {
        bubble = bubble.child(attachments_row(hud, p, dark, task_ts, role, files));
    }

    let wrapper = row().w_full().mt(gap);
    match role {
        Role::User => wrapper.justify_end().child(bubble),
        Role::Assistant => wrapper.justify_start().child(bubble),
    }
}

fn attachments_row(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    task_ts: &str,
    role: Role,
    files: &[AttachmentMeta],
) -> El {
    let is_user = role == Role::User;
    let img_border = if dark {
        Color::WHITE.alpha(0.12)
    } else {
        Color::BLACK.alpha(0.08)
    };
    let placeholder_bg = if is_user {
        Color::WHITE.alpha(0.14)
    } else {
        p.text().alpha(0.07)
    };
    let chip_bg = if is_user {
        Color::WHITE.alpha(0.16)
    } else {
        p.text().alpha(if dark { 0.08 } else { 0.06 })
    };
    let chip_fg = if is_user {
        Color::WHITE.alpha(0.92)
    } else {
        p.muted()
    };

    row()
        .key("attachments")
        .gap(6.0)
        .wrap()
        .children(files.iter().map(|file| {
            let key = (task_ts.to_owned(), file.id.clone());
            let decoded = hud
                .decoded
                .get(&key)
                .filter(|image| image.is_ready() && image.error().is_none());
            if let Some(image) = decoded {
                el().key(&file.id)
                    .role("img")
                    .label(&file.name)
                    .size(super::pane::THUMB, super::pane::THUMB)
                    .clip_rounded(p.k.radius.xl)
                    .continuous_corners()
                    .border(p.hair, img_border)
                    .pixels_fit(image.pixels(), rune::SurfaceFit::Fill)
            } else if file.mime_type.starts_with("image/")
                && !matches!(hud.snapshot.thumbs.get(&key), Some(None))
            {
                el().key(&file.id)
                    .size(super::pane::THUMB, super::pane::THUMB)
                    .radius(p.k.radius.xl)
                    .continuous_corners()
                    .fill(placeholder_bg)
                    .a11y_hidden()
            } else {
                row()
                    .key(&file.id)
                    .px(8.0)
                    .py(4.0)
                    .radius(p.k.radius.md)
                    .continuous_corners()
                    .max_w(240.0)
                    .fill(chip_bg)
                    .child(text(&file.name).font(p.meta()).color(chip_fg).truncate())
            }
        }))
}

fn optimistic_bubble_row(pending: &str, p: Paint, dark: bool, prev_same: bool, gap: f32) -> El {
    let bubble = col()
        .key("message-optimistic")
        .max_w(BUBBLE_MAX_W)
        .shrink()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .corners(bubble_corners(Role::User, prev_same))
        .continuous_corners()
        .fill(slate().alpha(0.72))
        .border(p.hair, user_border(dark))
        .child(
            text(pending)
                .key("body")
                .font(p.row_title())
                .color(p.k.c.text_contrast.alpha(0.92))
                .wrap(),
        );
    row().w_full().justify_end().mt(gap).child(bubble)
}

fn sending_caption_row(p: Paint) -> El {
    row().w_full().justify_end().pr(4.0).mt(3.0).child(
        text(tr("Sending…"))
            .key("live-phase")
            .font(p.meta())
            .color(p.faint()),
    )
}

fn composer_tray<S: 'static>(hud: &SlippyHud, p: Paint, dark: bool, state: HudState<S>) -> El {
    let empty = TextEdit::default();
    let mut field = text_input(hud.draft().unwrap_or(&empty), p.row_title())
        .key(COMPOSER)
        .w_full()
        .color(p.text())
        .placeholder(tr("Message Slippy…"), p.faint())
        .caret(p.text(), p.k.selection())
        .label(tr("Message Slippy"))
        .disabled(hud.sending());
    if !hud.sending() {
        field = field
            .on_edit(move |model| state(model).draft_mut())
            .on_input_key(move |model, event: &KeyEvent, tx| {
                let hud = state(model);
                if event.key == Key::Enter && event.mods == rune::Mods::default() {
                    if !tx.key_repeat() {
                        hud.send(tx);
                    }
                    return true;
                }
                hud.key(event, tx)
            });
    }
    let input = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .py(2.0)
        .child(rune::auto_grow(field, 1, 3));

    let can_send = hud.can_send();
    let send_label = if hud.sending() {
        tr("Sending to Slippy…")
    } else {
        tr("Send")
    };
    let send_bg = if can_send {
        slate()
    } else {
        p.text().alpha(if dark { 0.08 } else { 0.06 })
    };
    let send_fg = if can_send { Color::WHITE } else { p.faint() };
    let mut send_btn = el()
        .key("slippy-hud-send")
        .role("button")
        .label(send_label)
        .size(24.0, 24.0)
        .radius(12.0)
        .center()
        .fill(send_bg)
        .child(rune::icon(&ARROW_UP, 14.0).color(send_fg).a11y_hidden());
    if can_send {
        send_btn = send_btn
            .hover(slate_hover())
            .cursor(rune::Cursor::Pointer)
            .on_press(move |model: &mut S, tx: &mut Tx| state(model).send(tx));
    } else {
        send_btn = send_btn.disabled(true);
    }

    let (box_fill, box_border) = if dark {
        (p.text().alpha(0.06), p.text().alpha(0.10))
    } else {
        (Color::WHITE.alpha(0.75), p.k.c.border_base.alpha(0.55))
    };

    let input_row = row()
        .key("input-row")
        .w_full()
        .pl(12.0)
        .pr(6.0)
        .py(5.0)
        .gap(6.0)
        .items_end()
        .radius(p.k.radius.xl)
        .continuous_corners()
        .fill(box_fill)
        .border(p.hair, box_border)
        .child(input)
        .child(send_btn);

    col()
        .key("slippy-hud-composer-tray")
        .px(8.0)
        .py(8.0)
        .gap(6.0)
        .children(
            hud.current_bg_activity()
                .map(|(item, idx, total)| bg_activity_strip(&item, idx, total, p, dark)),
        )
        .child(input_row)
        .children(hud.error().map(|error| {
            text(tr(error.message()))
                .key("send-error")
                .px(4.0)
                .font(p.meta())
                .color(p.danger())
                .wrap()
        }))
}

fn peek_panel<S: 'static>(hud: &SlippyHud, p: Paint, dark: bool, state: HudState<S>) -> El {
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

    let mut content = col().px(14.0).py(12.0).gap(8.0).child(header);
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
                        .wrap()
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
