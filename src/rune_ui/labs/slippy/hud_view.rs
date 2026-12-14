use rune::{
    Anim, Color, Cx, El, Key, KeyEvent, ScrollSpec, Shadow, SystemMaterial, TextEdit, Tx, col, el,
    row, text, text_input,
};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, ScrollBar};
use rune_theme_opencode::icons::{ARROW_UP, CLOSE_SMALL, PLUS_SMALL};

use super::hud::{COMPOSER, SlippyHud};
use super::hud_gesture::HudMode;
use crate::desktop::i18n::{event_age, event_age_at, tr, tr_fill};
use crate::rune_ui::controls::{CAPSULE, METRICS, MODAL, Paint, status_dot};
use crate::slippy::{Role, Status, Task};

const THREAD_W: f32 = 332.0;
const PEEK_W: f32 = 296.0;
const CHAT_LIST_W: f32 = 276.0;
const COMPOSER_W: f32 = 468.0;
const SCROLL_MAX_H: f32 = 380.0;

pub(super) type HudState<S> = fn(&mut S) -> &mut SlippyHud;

pub(super) fn view<S: 'static>(hud: &SlippyHud, cx: &mut Cx<S>, state: HudState<S>) -> El {
    let dark = cx.system_dark();
    let p = Paint::new(dark, cx.env().scale);
    cx.foreground(p.text());
    hud.capture.ribbon.set(cx.window_layout("recording"));
    hud.capture.chat.set(cx.window_layout("slippy-hud-thread"));
    let viewport = super::hud_tasks_view::scroll_key(hud);
    hud.size
        .viewport
        .set(cx.layout_size(&viewport).map(|[_, h]| h));
    if hud.mode == HudMode::Capture {
        return super::capture_view::view(hud, p, dark, state);
    }
    let root = col()
        .key("slippy-hud")
        .w_full()
        .h_full()
        .pt(MODAL.margin + hud.insets.top)
        .pr(MODAL.margin + hud.insets.right)
        .pb(MODAL.margin + hud.insets.bottom)
        .pl(MODAL.margin + hud.insets.left)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT);
    if hud.mode == HudMode::Hidden {
        return root;
    }
    if hud.single_conversation {
        // The capture's panel sits under the chat card; only its marks, and
        // a Hold's shield, reach over the rest of the screen, beneath it.
        let panel = super::hud_tasks_view::view(hud, p, dark, root, state);
        if !super::capture_view::visible(&hud.capture) {
            return panel;
        }
        let screen = col().w_full().h_full();
        // A walkthrough tapped from the chat draws its ink over the card.
        if hud.mode == HudMode::Interactive && hud.capture.phase.live() {
            return screen
                .child(panel)
                .child(super::capture_view::marks_overlay(hud, p));
        }
        return screen
            .child(super::capture_view::layer(hud, p, state))
            .child(panel);
    }
    let interactive = hud.mode == HudMode::Interactive;
    let left = if interactive {
        thread(hud, p, dark)
    } else {
        peek(hud, p)
    };
    let right = chats(hud, p, dark, state);
    let sides = row()
        .key("slippy-hud-sides")
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(MODAL.gap)
        .center_y()
        .justify_between()
        .child(panel(p, dark, left, true, interactive, state))
        .child(panel(p, dark, right, false, interactive, state));
    root.child(sides).children(interactive.then(|| {
        row()
            .key("slippy-hud-bottom")
            .pt(MODAL.gap)
            .justify_center()
            .child(
                glass(p, dark, "slippy-hud-compose-panel", COMPOSER_W)
                    .px(14.0)
                    .py(8.0)
                    .child(composer(hud, p, state)),
            )
    }))
}

fn glass(p: Paint, dark: bool, key: &str, width: f32) -> El {
    let border = if dark {
        p.text().alpha(0.08)
    } else {
        p.k.c.border_base.alpha(0.38)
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
        .padding(METRICS.row_px)
        .radius(CAPSULE.radius)
        .continuous_corners()
        .system_material(SystemMaterial::Glass)
        .fill(p.k.c.bg_base.alpha(if dark { 0.84 } else { 0.90 }))
        .border(p.hair, border)
        .box_shadow(contact)
        .box_shadow(ambient)
        .hit()
}

pub(super) fn divider(p: Paint, dark: bool) -> El {
    el().w_full()
        .h(p.hair)
        .fill(p.text().alpha(if dark { 0.08 } else { 0.07 }))
        .a11y_hidden()
}

fn panel<S: 'static>(
    p: Paint,
    dark: bool,
    content: El,
    left: bool,
    interactive: bool,
    state: HudState<S>,
) -> El {
    let (key, width) = if left {
        (
            "slippy-hud-thread",
            if interactive { THREAD_W } else { PEEK_W },
        )
    } else {
        ("slippy-hud-chats", CHAT_LIST_W)
    };
    let panel = glass(p, dark, key, width).child(content);
    if interactive {
        panel
    } else {
        panel
            .role("button")
            .label(if left {
                tr("Open Slippy chat")
            } else {
                tr("Open Slippy chats")
            })
            .on_press(move |model: &mut S, tx: &mut Tx| state(model).open(tx))
            .cursor(rune::Cursor::Pointer)
    }
}

fn status_color(p: Paint, status: Status, unread: bool) -> Option<Color> {
    match status {
        Status::Waiting => Some(p.k.c.warning.fg),
        Status::Running => Some(p.accent()),
        Status::Failed => Some(p.danger()),
        Status::Queued => Some(p.faint()),
        Status::Done => unread.then(|| p.accent()),
    }
}

pub(super) fn age_for(hud: &SlippyHud, updated_at: u64) -> String {
    let raw = if hud.fixture {
        event_age_at(updated_at, FIXTURE_NOW)
    } else {
        event_age(updated_at)
    };
    raw.strip_suffix(" ago").unwrap_or(&raw).to_owned()
}

fn peek(hud: &SlippyHud, p: Paint) -> El {
    let Some(task) = hud.selected() else {
        return col()
            .gap(4.0)
            .child(text(tr("Slippy")).key("title").font(p.strong()))
            .child(
                text(tr("No Slippy tasks yet"))
                    .key("empty")
                    .font(p.description())
                    .color(p.muted()),
            );
    };
    let age = age_for(hud, task.updated_at);
    let dot = status_color(p, task.status, hud.snapshot.unread.contains(&task.ts));
    let header = row()
        .key("peek-header")
        .gap(METRICS.label_gap)
        .center_y()
        .children(dot.map(|color| status_dot(color).key("status-dot").a11y_hidden()))
        .child(
            text(&task.title)
                .key("title")
                .font(p.strong())
                .grow(1.0)
                .shrink()
                .truncate(),
        )
        .child(
            text(&age)
                .key("time")
                .font(p.tabular(p.meta()))
                .color(p.faint()),
        );
    col().gap(METRICS.label_gap).child(header).children(
        hud.detail()
            .and_then(|detail| detail.messages.last())
            .map(|message| {
                text(&message.text)
                    .key("latest-message")
                    .font(p.description())
                    .color(p.muted())
                    .wrap()
                    .max_lines(3)
            }),
    )
}

fn thread(hud: &SlippyHud, p: Paint, dark: bool) -> El {
    let user_bg = if dark {
        p.text().alpha(0.08)
    } else {
        p.accent().alpha(0.09)
    };
    let Some(task) = hud.selected().filter(|_| !hud.new_request) else {
        if let Some(pending_text) = hud.pending_text() {
            let body = col()
                .gap(12.0)
                .child(
                    col()
                        .key("message-optimistic-new")
                        .px(12.0)
                        .py(8.0)
                        .radius(p.k.radius.lg)
                        .fill(user_bg)
                        .child(text(pending_text).key("body").font(p.row_title()).wrap()),
                )
                .child(
                    text(tr("Sending…"))
                        .key("live-phase")
                        .font(p.meta())
                        .color(p.muted()),
                );
            return col()
                .gap(12.0)
                .child(
                    row()
                        .key("thread-header")
                        .gap(METRICS.label_gap)
                        .center_y()
                        .child(status_dot(p.accent()).key("status-dot").a11y_hidden())
                        .child(
                            text(tr("New Slippy request"))
                                .key("title")
                                .font(p.title())
                                .grow(1.0)
                                .shrink()
                                .truncate(),
                        ),
                )
                .child(divider(p, dark))
                .child(scroll_body(p, "conversation-optimistic", body, true));
        }
        return col()
            .py(12.0)
            .gap(4.0)
            .child(text(tr("New Slippy request")).key("title").font(p.title()))
            .child(
                text(tr("What should Slippy do?"))
                    .key("subtitle")
                    .font(p.description())
                    .color(p.muted()),
            );
    };
    let live = hud.live_stream();
    let pending_text = hud.pending_text();
    let messages = if let Some(detail) = hud.detail() {
        let show_pending = pending_text.filter(|pending| {
            detail
                .messages
                .last()
                .is_none_or(|last| last.role != Role::User || last.text.trim() != *pending)
        });
        let phase_label: Option<String> = if show_pending.is_some() {
            Some(tr("Sending…").to_owned())
        } else if let Some(live) = live {
            Some(if live.phase.is_empty() {
                tr("Working…").to_owned()
            } else {
                live.phase.clone()
            })
        } else if task.status.active() {
            Some(tr("Working…").to_owned())
        } else {
            None
        };
        col()
            .gap(12.0)
            .children(detail.messages.iter().map(|message| {
                let body = col()
                    .gap(METRICS.label_gap)
                    .child(text(&message.text).key("body").font(p.row_title()).wrap())
                    .children((!message.files.is_empty()).then(|| {
                        row()
                            .key("attachments")
                            .gap(METRICS.label_gap)
                            .wrap()
                            .children(message.files.iter().map(|file| {
                                let key = (task.ts.clone(), file.id.clone());
                                let image = hud
                                    .decoded
                                    .get(&key)
                                    .filter(|image| image.is_ready() && image.error().is_none());
                                if let Some(image) = image {
                                    el().key(&file.id)
                                        .role("img")
                                        .label(&file.name)
                                        .size(super::pane::THUMB, super::pane::THUMB)
                                        .clip_rounded(p.k.radius.md)
                                        .pixels_fit(image.pixels(), rune::SurfaceFit::Fill)
                                } else {
                                    text(&file.name)
                                        .key(&file.id)
                                        .font(p.meta())
                                        .color(p.muted())
                                        .truncate()
                                }
                            }))
                    }));
                match message.role {
                    Role::User => body
                        .key(format!("message-{}", message.ts))
                        .px(12.0)
                        .py(8.0)
                        .radius(p.k.radius.lg)
                        .fill(user_bg),
                    Role::Assistant => body.key(format!("message-{}", message.ts)).px(2.0),
                }
            }))
            .children(show_pending.map(|pending| {
                col()
                    .key("message-optimistic")
                    .px(12.0)
                    .py(8.0)
                    .radius(p.k.radius.lg)
                    .fill(user_bg)
                    .child(text(pending).key("body").font(p.row_title()).wrap())
            }))
            .children(live.filter(|l| !l.text.is_empty()).map(|live| {
                col()
                    .key("message-streaming")
                    .px(2.0)
                    .child(text(&live.text).key("body").font(p.row_title()).wrap())
            }))
            .children(phase_label.map(|label| {
                text(&label)
                    .key("live-phase")
                    .font(p.meta())
                    .color(p.muted())
            }))
    } else {
        let label = match &hud.snapshot.detail {
            Some(Err(error)) => tr(error.message()),
            _ => tr("Loading…"),
        };
        col().child(
            text(label)
                .key("detail-state")
                .font(p.description())
                .color(p.muted()),
        )
    };

    let age = age_for(hud, task.updated_at);
    let dot = status_color(p, task.status, false);
    let header = row()
        .key("thread-header")
        .gap(METRICS.label_gap)
        .center_y()
        .children(dot.map(|color| status_dot(color).key("status-dot").a11y_hidden()))
        .child(
            text(&task.title)
                .key("title")
                .font(p.title())
                .grow(1.0)
                .shrink()
                .truncate(),
        )
        .child(
            text(&age)
                .key("time")
                .font(p.tabular(p.meta()))
                .color(p.faint()),
        );

    col()
        .gap(12.0)
        .child(header)
        .child(divider(p, dark))
        .child(scroll_body(
            p,
            &format!("conversation-{}", task.ts),
            messages,
            true,
        ))
}

fn chats<S: 'static>(hud: &SlippyHud, p: Paint, dark: bool, state: HudState<S>) -> El {
    let interactive = hud.mode == HudMode::Interactive;
    let working_count = hud.chats(true).count();
    let settled_count = hud.chats(false).count();

    let body = if working_count == 0 && settled_count == 0 {
        col().py(8.0).child(
            text(tr("No Slippy tasks yet"))
                .key("empty")
                .font(p.description())
                .color(p.muted()),
        )
    } else {
        col()
            .gap(12.0)
            .children(
                (working_count > 0)
                    .then(|| chat_group(hud, p, state, true, tr("Working"), Some(working_count))),
            )
            .children(
                (settled_count > 0).then(|| chat_group(hud, p, state, false, tr("Settled"), None)),
            )
    };

    if !interactive {
        return body;
    }

    let header = row()
        .key("heading")
        .gap(METRICS.label_gap)
        .center_y()
        .child(
            text(tr("Slippy"))
                .key("title")
                .font(p.title())
                .grow(1.0)
                .shrink()
                .truncate(),
        )
        .child(
            row()
                .key("chat-actions")
                .gap(4.0)
                .child(action_icon(
                    p,
                    "new",
                    &PLUS_SMALL,
                    tr("New request"),
                    move |model, tx| state(model).toggle_new(tx),
                ))
                .child(action_icon(
                    p,
                    "close",
                    &CLOSE_SMALL,
                    tr("Close"),
                    move |model, tx| state(model).close(tx),
                )),
        );

    col()
        .gap(12.0)
        .child(header)
        .child(divider(p, dark))
        .child(scroll_body(p, "chat-list", body, false))
}

fn chat_group<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    state: HudState<S>,
    working: bool,
    label: &str,
    count: Option<usize>,
) -> El {
    let interactive = hud.mode == HudMode::Interactive;
    let limit = if interactive || working {
        usize::MAX
    } else {
        3
    };
    let heading = row()
        .px(METRICS.label_gap)
        .pb(2.0)
        .center_y()
        .justify_between()
        .child(
            text(label)
                .key("group-label")
                .font(p.k.ty.small_medium)
                .color(p.faint()),
        )
        .children(count.map(|n| {
            text(n.to_string())
                .key("group-count")
                .font(p.tabular(p.meta()))
                .color(p.faint())
        }));
    col()
        .key(if working { "working" } else { "settled" })
        .gap(2.0)
        .child(heading)
        .children(
            hud.chats(working)
                .take(limit)
                .map(|task| chat_row(hud, p, state, task)),
        )
}

pub(super) fn task_key(ts: &str) -> String {
    format!("slippy-hud-chat-{ts}")
}

fn chat_row<S: 'static>(hud: &SlippyHud, p: Paint, state: HudState<S>, task: &Task) -> El {
    let selected = !hud.new_request && hud.snapshot.selection.as_deref() == Some(&task.ts);
    let unread = hud.snapshot.unread.contains(&task.ts);
    let age = age_for(hud, task.updated_at);
    let dot = status_color(p, task.status, unread);
    let trailing = row()
        .key("trailing")
        .gap(6.0)
        .center_y()
        .child(
            text(&age)
                .key("time")
                .font(p.tabular(p.meta()))
                .color(p.faint()),
        )
        .children(dot.map(|color| status_dot(color).key("status-dot").a11y_hidden()));
    let row = row()
        .key(task_key(&task.ts))
        .min_h(METRICS.row_h_compact)
        .px(METRICS.label_gap)
        .gap(METRICS.label_gap)
        .center_y()
        .radius(p.k.radius.md)
        .child(
            text(&task.title)
                .key("title")
                .font(if selected { p.strong() } else { p.row_title() })
                .grow(1.0)
                .shrink()
                .truncate(),
        )
        .child(trailing);
    if hud.mode == HudMode::Peeking {
        return row;
    }
    let ts = task.ts.clone();
    let status = tr(task.status.label());
    let label = if unread {
        format!("{}, {status}, {age}, {}", task.title, tr("Unread"))
    } else {
        format!("{}, {status}, {age}", task.title)
    };
    let row = if selected {
        row.fill(p.text().alpha(0.11))
    } else {
        row.hover(p.text().alpha(0.07))
    };
    row.role("button")
        .label(label)
        .focusable(true)
        .on_press(move |model: &mut S, tx: &mut Tx| state(model).select(ts.clone(), tx))
        .cursor(rune::Cursor::Pointer)
}

fn composer<S: 'static>(hud: &SlippyHud, p: Paint, state: HudState<S>) -> El {
    let reply = hud.selected().filter(|_| !hud.new_request);
    let empty = TextEdit::default();
    let label = if reply.is_some() {
        tr("Reply")
    } else {
        tr("New Slippy request")
    };
    let placeholder = match reply {
        Some(task) => tr_fill("Replying to {}", &task.title),
        None => tr("What should Slippy do?").to_owned(),
    };
    let mut field = text_input(hud.draft().unwrap_or(&empty), p.row_title())
        .key(COMPOSER)
        .w_full()
        .color(p.text())
        .placeholder(placeholder, p.faint())
        .caret(p.text(), p.k.selection())
        .label(label)
        .disabled(hud.sending());
    if !hud.sending() {
        field = field
            .on_edit(move |model| state(model).draft_mut())
            .on_input_change(move |model, _| state(model).keep_new_draft())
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
        .py(4.0)
        .child(rune::auto_grow(field, 1, 3));

    let send_label = if hud.sending() {
        tr("Sending to Slippy…")
    } else if reply.is_some() {
        tr("Reply")
    } else {
        tr("Send")
    };
    let send_btn = IconButton::new(&ARROW_UP)
        .variant(if hud.can_send() {
            IconButtonVariant::Submit
        } else {
            IconButtonVariant::GhostMuted
        })
        .control_size(ControlSize::Small)
        .label(send_label)
        .disabled(!hud.can_send())
        .on_press(move |model: &mut S, tx: &mut Tx| state(model).send(tx))
        .build(p.k)
        .key("slippy-hud-send");

    col()
        .gap(4.0)
        .child(
            row()
                .key("input-row")
                .gap(METRICS.label_gap)
                .center_y()
                .children((hud.new_request && hud.selected().is_some()).then(|| {
                    Button::new(tr("New request"))
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .help("⌘N")
                        .on_press(move |model: &mut S, tx: &mut Tx| state(model).toggle_new(tx))
                        .build(p.k)
                        .key("toggle-new")
                }))
                .child(input)
                .child(send_btn),
        )
        .children(hud.error().map(|error| {
            text(tr(error.message()))
                .key("send-error")
                .font(p.meta())
                .color(p.danger())
                .wrap()
        }))
}

pub(super) fn action_icon<S: 'static>(
    p: Paint,
    key: &str,
    icon: &'static rune::Icon,
    label: &str,
    press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    IconButton::new(icon)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(label)
        .on_press(press)
        .build(p.k)
        .key(key)
}

fn scroll_body(p: Paint, key: &str, content: El, stick_bottom: bool) -> El {
    col()
        .key(key)
        .shrink()
        .min_h(0.0)
        .max_h(SCROLL_MAX_H)
        .scroll(ScrollSpec { stick_bottom })
        .child(content)
        .scroll_bar(p.k)
}

pub(super) const FIXTURE_NOW: u64 = 1_800_000_000_000;
