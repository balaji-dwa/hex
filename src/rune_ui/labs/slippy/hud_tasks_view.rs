use rune::{
    Color, El, Key, KeyEvent, ScrollSpec, Shadow, SystemMaterial, TextEdit, Transition, Tx, col,
    el, icon, row, text, text_input,
};
use rune_kit::ScrollBar;
use rune_theme_opencode::icons::{ARROW_UP, CLOSE_SMALL};

use super::capture_view;
use super::hud::{COMPOSER, SCROLL_MAX_H, SlippyHud, grip, place_panel, resize_handles};
use super::hud_gesture::HudMode;
use super::hud_view::{HudState, action_icon, age_for, divider};
use crate::desktop::i18n::tr;
use crate::rune_ui::capture_capsule::ink;
use crate::rune_ui::controls::{CAPSULE, Paint, pulsing_dot, status_dot};
use crate::slippy::{ActiveTaskStatusItem, AttachmentMeta, Message, Role, Status};

const PANEL_RADIUS: f32 = 18.0;
const BUBBLE_R: f32 = 16.0;
const BUBBLE_TIGHT_R: f32 = 5.0;
const GROUP_GAP: f32 = 3.0;
const TURN_GAP: f32 = 10.0;
const PANEL_GAP: f32 = 8.0;
const CLOSE_INSET: f32 = 8.0;
const CLOSE_REST_OPACITY: f32 = 0.02;
/// How far a take sent from the chat rises into the thread.
const FLOAT_RISE: f32 = 22.0;
const GRIP_ICON: f32 = 16.0;
/// Two columns of three dots: the chat's move handle.
static GRIP: rune::Icon = rune::Icon {
    name: "hex-slippy-grip",
    view: 16.0,
    body: concat!(
        r#"<circle cx="5.75" cy="3.75" r="1.15" fill="currentColor"/>"#,
        r#"<circle cx="10.25" cy="3.75" r="1.15" fill="currentColor"/>"#,
        r#"<circle cx="5.75" cy="8" r="1.15" fill="currentColor"/>"#,
        r#"<circle cx="10.25" cy="8" r="1.15" fill="currentColor"/>"#,
        r#"<circle cx="5.75" cy="12.25" r="1.15" fill="currentColor"/>"#,
        r#"<circle cx="10.25" cy="12.25" r="1.15" fill="currentColor"/>"#,
    ),
};

fn slate() -> Color {
    rune::color::hex("#4E6A83").unwrap_or(Color::BLACK)
}

fn slate_hover() -> Color {
    rune::color::hex("#5A7894").unwrap_or_else(slate)
}

pub(super) fn slate_accent(p: Paint, dark: bool) -> Color {
    if dark {
        rune::color::hex("#7EA1BF").unwrap_or_else(|| p.accent())
    } else {
        slate()
    }
}

pub(super) fn single_glass(p: Paint, dark: bool, key: &str, width: f32) -> El {
    let border = if dark {
        p.text().alpha(0.14)
    } else {
        p.k.c.border_base.alpha(0.40)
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
        .fill(p.k.c.bg_base.alpha(if dark { 0.58 } else { 0.78 }))
        .border(p.hair, border)
        .box_shadow(contact)
        .box_shadow(ambient)
        .hit()
}

pub(super) fn mini_pulsing_dot(p: Paint, dark: bool) -> El {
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

/// A typed message still on its way, unless the thread already holds it.
/// A visual note lands with its capture context after a blank line.
pub(super) fn pending_shown(hud: &SlippyHud) -> Option<&str> {
    let (pending, visual) = hud.pending_note()?;
    let held = hud
        .detail()
        .and_then(|detail| detail.messages.last())
        .is_some_and(|last| {
            let text = last.text.trim();
            last.role == Role::User
                && (text == pending
                    || visual
                        && text
                            .strip_prefix(pending)
                            .is_some_and(|context| context.starts_with("\n\n[Hex ")))
        });
    (!held).then_some(pending)
}

fn generic_phase(label: &str) -> bool {
    let core = label.trim().trim_end_matches('…').trim_end_matches("...");
    core.is_empty() || core.eq_ignore_ascii_case("working") || label.trim() == tr("Working…")
}

fn thread_phase_label(hud: &SlippyHud) -> Option<String> {
    let detail = hud.detail()?;
    let phase = match hud.live_stream() {
        Some(live) => live.phase.trim().to_owned(),
        None if detail.task.status.active() => String::new(),
        None => return None,
    };
    if !generic_phase(&phase) {
        return Some(phase);
    }
    let richer = hud
        .current_bg_activity()
        .map(|(item, ..)| bg_activity_text(&item))
        .filter(|copy| !generic_phase(copy));
    Some(richer.unwrap_or_else(|| tr("Working…").to_owned()))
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

/// A chat bubble's frame: it hugs short text, stops at `max_w`, and clips
/// to its own corners so nothing paints outside them.
fn bubble_frame(key: impl Into<String>, max_w: f32, corners: [f32; 4]) -> El {
    col()
        .key(key.into())
        .max_w(max_w)
        .shrink()
        .min_w(0.0)
        .corners(corners)
        .clip_corners(corners)
        .continuous_corners()
}

/// Message copy that wraps at spaces and breaks a long URL or path only
/// where it would overflow the bubble.
fn body(copy: &str, p: Paint, color: Color) -> El {
    text(copy)
        .key("body")
        .font(p.row_title())
        .color(color)
        .wrap_anywhere()
        .min_w(0.0)
}

fn gap_after(prev: Option<Role>, role: Role) -> f32 {
    match prev {
        None => 0.0,
        Some(prev) if prev == role => GROUP_GAP,
        Some(_) => TURN_GAP,
    }
}

pub(super) fn scroll_key(hud: &SlippyHud) -> String {
    match &hud.snapshot.target {
        crate::slippy::Target::Local(id) => format!("conversation-local-{id}"),
        _ => format!(
            "conversation-{}",
            hud.snapshot
                .selection
                .as_deref()
                .unwrap_or(crate::slippy::DEFAULT_TS)
        ),
    }
}

pub(super) fn view<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    root: El,
    state: HudState<S>,
) -> El {
    let card = if hud.mode != HudMode::Interactive {
        peek::peek_panel(hud, p, dark, state)
    } else {
        interactive_panel(hud, p, dark, state)
    };
    // A capture's own panel sits under the card, so the top of the screen
    // stays clear and the composer stays a plain message field.
    let panel = if capture_view::visible(&hud.capture) {
        col()
            .key("slippy-hud-column")
            .shrink()
            .min_h(0.0)
            .gap(PANEL_GAP)
            .items_end()
            .child(card)
            .child(capture_view::panel(hud, p, dark, state))
    } else {
        card
    };
    let stage = row().key("slippy-hud-stage").grow(1.0).shrink().min_h(0.0);
    let panel = super::hud::rail::attach(hud, p, dark, panel, state);
    root.child(place_panel(hud, stage, panel))
}

fn interactive_panel<S: 'static>(hud: &SlippyHud, p: Paint, dark: bool, state: HudState<S>) -> El {
    let mut viewport = col()
        .key(scroll_key(hud))
        .shrink()
        .min_h(0.0)
        .max_h(SCROLL_MAX_H);
    let pending = pending_shown(hud);
    let floating = hud.pending_visual();
    let sending = pending.is_some() || floating.is_some();
    let phase = if sending {
        None
    } else {
        thread_phase_label(hud)
    };
    let mut messages = messages_column(hud, p, dark, pending, floating, phase.as_deref());
    if let Some(h) = hud.scroll_height() {
        viewport = viewport.h(h).max_h(h);
        messages = messages.min_h(h).justify_end();
    }
    let viewport = viewport
        .scroll(ScrollSpec { stick_bottom: true })
        .on_at_bottom(move |model: &mut S, at| state(model).at_bottom(at))
        .child(messages)
        .scroll_bar(p.k);

    single_glass(p, dark, "slippy-hud-thread", hud.panel_width())
        .on_hover_change(move |model: &mut S, inside, _| state(model).chat_hovered = inside)
        .children(super::hud::rail::header(hud, p, dark, state))
        .child(viewport)
        .child(divider(p, dark))
        .child(composer_tray(
            hud,
            p,
            dark,
            state,
            !sending && phase.is_none(),
        ))
        .children(resize_handles(state))
        .child(drag_handle(hud, p, dark, state))
        .child(hover_close(hud, p, dark, state))
}

fn chip_border(p: Paint, dark: bool) -> Color {
    if dark {
        p.text().alpha(0.10)
    } else {
        p.k.c.border_base.alpha(0.55)
    }
}

/// The grip mirrors the ✕ in the top-left inset and is the only surface
/// that moves the chat. Its dots stay faintly visible at rest and take the
/// ✕'s chip while the pointer is over the card or the panel is moving. It
/// sits above the resize corner, which keeps the outermost points.
/// Double-clicking it puts the panel back in its centred spot.
fn drag_handle<S: 'static>(hud: &SlippyHud, p: Paint, dark: bool, state: HudState<S>) -> El {
    let dragging = hud.dragging_panel();
    let (fill, border, dots) = if dragging {
        (p.k.c.bg_base.alpha(0.82), chip_border(p, dark), p.text())
    } else if hud.chat_hovered {
        (p.k.c.bg_base.alpha(0.82), chip_border(p, dark), p.muted())
    } else {
        (Color::TRANSPARENT, Color::TRANSPARENT, p.faint())
    };
    let chip = row()
        .key("drag-handle")
        .pin(Some(CLOSE_INSET), Some(CLOSE_INSET), None, None)
        .size(CAPSULE.close, CAPSULE.close)
        .center()
        .radius(CAPSULE.close / 2.0)
        .fill(fill)
        .border(p.hair, border)
        .role("button")
        .label(tr("Move"))
        .child(icon(&GRIP, GRIP_ICON).color(dots).a11y_hidden());
    grip(hud, chip, state)
}

/// The chat's ✕ floats in the top-right inset and shows only while the
/// pointer is over the card or the ✕ has keyboard focus. Rune drops opacity-0
/// elements from input and the accessibility tree, so at rest it stays at an
/// invisible `CLOSE_REST_OPACITY` to remain reachable by Tab and VoiceOver.
fn hover_close<S: 'static>(hud: &SlippyHud, p: Paint, dark: bool, state: HudState<S>) -> El {
    let show_key = hud.cmd_held && hud.mode == HudMode::Interactive;
    let button = if show_key {
        row()
            .key("close")
            .role("button")
            .label(tr("Close"))
            .h(CAPSULE.close)
            .min_w(CAPSULE.close)
            .px(6.0)
            .center()
            .radius(CAPSULE.close / 2.0)
            .cursor(rune::Cursor::Pointer)
            .hover(p.k.c.hover)
            .on_press(move |model: &mut S, tx: &mut Tx| state(model).close(tx))
            .child(
                text("⌘W")
                    .font(p.tabular(p.meta()))
                    .color(p.text())
                    .a11y_hidden(),
            )
    } else {
        action_icon(p, "close", &CLOSE_SMALL, tr("Close"), move |model, tx| {
            state(model).close(tx)
        })
    };
    let mut chip = row()
        .key("close-chip")
        .pin(None, Some(CLOSE_INSET), Some(CLOSE_INSET), None)
        .h(CAPSULE.close)
        .min_w(CAPSULE.close)
        .center()
        .radius(CAPSULE.close / 2.0)
        .fill(p.k.c.bg_base.alpha(0.82))
        .border(p.hair, chip_border(p, dark))
        .opacity(if show_key || hud.chat_hovered || hud.close_focused {
            1.0
        } else {
            CLOSE_REST_OPACITY
        })
        .on_focus_within_change(move |model: &mut S, inside, _| {
            state(model).close_focused = inside
        });
    if !show_key {
        chip = chip.w(CAPSULE.close);
    }
    chip.child(button)
}

fn messages_column(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    pending: Option<&str>,
    floating: Option<&str>,
    phase_label: Option<&str>,
) -> El {
    let max_w = hud.bubble_max_w();
    let detail = hud.detail();
    if detail.is_none() && pending.is_none() && floating.is_none() {
        if let Some(Err(error)) = &hud.snapshot.detail {
            return col().key("messages").px(16.0).py(24.0).child(
                text(tr(error.message()))
                    .key("detail-state")
                    .font(p.description())
                    .color(p.muted())
                    .wrap(),
            );
        }
        if hud.selected().is_some() {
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
    }

    let live = detail.and_then(|_| hud.live_stream());
    let mut list = col().key("messages").px(12.0).py(12.0);
    let mut prev_role: Option<Role> = None;

    if let Some(detail) = detail {
        for message in &detail.messages {
            list = list.child(message_bubble_row(
                hud,
                p,
                dark,
                &detail.task.ts,
                message,
                prev_role,
            ));
            prev_role = Some(message.role);
        }
    }

    if let Some(pending) = pending {
        let prev_same = prev_role == Some(Role::User);
        let gap = gap_after(prev_role, Role::User);
        list = list
            .child(optimistic_bubble_row(
                pending, p, dark, prev_same, gap, max_w,
            ))
            .children(floating.is_none().then(|| sending_caption_row(p)));
        prev_role = Some(Role::User);
    }

    let streaming_text = live.filter(|l| !l.text.is_empty());
    if let Some(live) = streaming_text {
        let prev_same = prev_role == Some(Role::Assistant);
        let (bg, border) = assistant_surface(p, dark);
        let bubble = bubble_frame(
            "message-streaming",
            max_w,
            bubble_corners(Role::Assistant, prev_same),
        )
        .px(12.0)
        .py(8.0)
        .fill(bg)
        .border(p.hair, border)
        .child(body(&live.text, p, p.text()));
        let gap = gap_after(prev_role, Role::Assistant);
        list = list.child(row().w_full().justify_start().mt(gap).child(bubble));
        if let Some(phase) = phase_label {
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
                            .color(p.muted())
                            .shrink()
                            .truncate(),
                    ),
            );
        }
    } else if let Some(phase) = phase_label {
        let (bg, border) = assistant_surface(p, dark);
        let bubble = row()
            .key("phase-bubble")
            .max_w(max_w)
            .shrink()
            .min_w(0.0)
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
                text(phase)
                    .key("live-phase")
                    .font(p.meta())
                    .color(p.muted())
                    .shrink()
                    .truncate(),
            );
        let gap = gap_after(prev_role, Role::Assistant);
        list = list.child(row().w_full().justify_start().mt(gap).child(bubble));
    }

    if let Some(summary) = floating {
        let prev_same = prev_role == Some(Role::User) && streaming_text.is_none();
        let gap = if streaming_text.is_some() {
            TURN_GAP
        } else {
            gap_after(prev_role, Role::User)
        };
        list = list.child(floating_bubble_row(summary, p, dark, prev_same, gap, max_w));
    }

    list
}

fn message_bubble_row(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    task_ts: &str,
    message: &Message,
    prev_role: Option<Role>,
) -> El {
    let role = message.role;
    let files = &message.files;
    let body_text = &message.text;
    let has_text = !body_text.trim().is_empty();
    let image_only = !has_text && !files.is_empty();
    let text_color = match role {
        Role::User => p.k.c.text_contrast,
        Role::Assistant => p.text(),
    };

    let mut bubble = bubble_frame(
        format!("message-{}", message.ts),
        hud.bubble_max_w(),
        bubble_corners(role, prev_role == Some(role)),
    )
    .gap(6.0);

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
        bubble = bubble.child(body(body_text, p, text_color));
    }

    if !files.is_empty() {
        bubble = bubble.child(attachments_row(hud, p, dark, task_ts, role, files));
    }

    let wrapper = row().w_full().mt(gap_after(prev_role, role));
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

fn optimistic_bubble_row(
    pending: &str,
    p: Paint,
    dark: bool,
    prev_same: bool,
    gap: f32,
    max_w: f32,
) -> El {
    let bubble = bubble_frame(
        "message-optimistic",
        max_w,
        bubble_corners(Role::User, prev_same),
    )
    .px(12.0)
    .py(8.0)
    .fill(slate().alpha(0.72))
    .border(p.hair, user_border(dark))
    .child(body(pending, p, p.k.c.text_contrast.alpha(0.92)));
    row().w_full().justify_end().mt(gap).child(bubble)
}

fn floating_bubble_row(
    summary: &str,
    p: Paint,
    dark: bool,
    prev_same: bool,
    gap: f32,
    max_w: f32,
) -> El {
    let corners = bubble_corners(Role::User, prev_same);
    let bubble = row()
        .key("message-optimistic-visual")
        .max_w(max_w)
        .shrink()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .corners(corners)
        .clip_corners(corners)
        .continuous_corners()
        .fill(slate().alpha(0.84))
        .border(p.hair, user_border(dark))
        .transition(Transition::offset(0.0, FLOAT_RISE).combined(Transition::opacity()))
        .child(
            el().size(6.0, 6.0)
                .radius(3.0)
                .fill(ink::ink_red())
                .a11y_hidden(),
        )
        .child(body(summary, p, p.k.c.text_contrast.alpha(0.92)).shrink());
    col()
        .w_full()
        .mt(gap)
        .child(row().w_full().justify_end().child(bubble))
        .child(sending_caption_row(p))
}

fn sending_caption_row(p: Paint) -> El {
    row().w_full().justify_end().pr(4.0).mt(3.0).child(
        text(tr("Sending…"))
            .key("live-phase")
            .font(p.meta())
            .color(p.faint()),
    )
}

#[path = "hud_composer.rs"]
mod composer;
use composer::composer_tray;
pub(super) use composer::{round_cancel, round_send};
#[path = "hud_peek.rs"]
mod peek;
