//! A pinned sibling leaves the card (including its resize hit regions) anchored.
use super::super::{
    hud_tasks_view::{mini_pulsing_dot, single_glass, slate_accent},
    hud_view::{HudState, age_for, task_key},
};
use super::{
    HudMode, InkState, InputPhase, SlippyHud, Target,
    keys::{FILTER, RENAME},
};
use crate::{
    desktop::i18n::tr,
    rune_ui::controls::{Paint, status_dot},
    slippy::{DEFAULT_TS, Patch, Status, Task},
};
use rune::{Cursor, El, KeyEvent, ScrollSpec, Transition, Tx, col, icon, row, text, text_input};
use rune_kit::ScrollBar;
use rune_theme_opencode::icons::{CHEVRON_DOWN, CHEVRON_RIGHT, PLUS_SMALL, SIDEBAR};

const WIDTH: f32 = 222.;
const GAP: f32 = 8.;

fn key_badge(p: Paint, label: &str) -> El {
    row()
        .h(18.0)
        .px(5.0)
        .center()
        .radius(p.k.radius.sm)
        .fill(p.text().alpha(0.08))
        .border(p.hair, p.text().alpha(0.16))
        .a11y_hidden()
        .child(text(label).font(p.tabular(p.meta())).color(p.text()))
}

fn inline_key(p: Paint, label: &str) -> El {
    row()
        .px(4.0)
        .center()
        .radius(p.k.radius.sm)
        .fill(p.text().alpha(0.08))
        .border(p.hair, p.text().alpha(0.14))
        .a11y_hidden()
        .child(text(label).font(p.tabular(p.meta())).color(p.text()))
}

pub(in crate::rune_ui::labs::slippy) fn visible(hud: &SlippyHud) -> bool {
    hud.snapshot.threads_capable
        && hud.rail.open
        && hud.mode == HudMode::Interactive
        && !hud.capture.phase.shield()
        && (hud.capture.phase != InputPhase::Walk(InkState::Down)
            || hud.rail.rename.is_some()
            || hud.rail.filter.focused)
}

fn dot(hud: &SlippyHud, task: &Task, p: Paint, dark: bool) -> Option<El> {
    let color = match task.status {
        Status::Running => return Some(mini_pulsing_dot(p, dark)),
        Status::Waiting => p.warning(),
        Status::Failed => p.danger(),
        Status::Queued | Status::Done if hud.snapshot.unread.contains(&task.ts) => {
            slate_accent(p, dark)
        }
        Status::Queued | Status::Done => return None,
    };
    Some(status_dot(color).size(6., 6.).radius(3.))
}

pub(in crate::rune_ui::labs::slippy) fn header<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    state: HudState<S>,
) -> Option<El> {
    let show_keys = hud.cmd_held && hud.mode == HudMode::Interactive;
    if !hud.snapshot.threads_capable
        || (!show_keys
            && !hud.rail.open
            && hud.snapshot.tasks.iter().filter(|t| !t.archived).count() < 2
            && hud.local_targets().is_empty())
    {
        return None;
    }
    let title = hud
        .selected()
        .map_or(tr("New conversation"), |t| t.title.as_str());
    let unread = hud
        .snapshot
        .tasks
        .iter()
        .filter(|t| {
            !t.archived
                && Some(&t.ts) != hud.snapshot.selection.as_ref()
                && hud.snapshot.unread.contains(&t.ts)
        })
        .count();
    let toggle = row()
        .key("conversation-toggle")
        .h(26.)
        .center_y()
        .gap(6.)
        .px(10.)
        .max_w(hud.panel_width() - 88.)
        .radius(13.)
        .fill(p.text().alpha(0.06))
        .hover(p.k.c.hover)
        .role("button")
        .label(format!("{} · {title}", tr("Conversations")))
        .cursor(Cursor::Pointer)
        .on_press(move |m: &mut S, tx: &mut Tx| state(m).toggle_rail(tx))
        .child(if show_keys {
            key_badge(p, "⌘K")
        } else {
            icon(&SIDEBAR, 14.).color(p.muted()).a11y_hidden()
        })
        .children(hud.selected().and_then(|t| dot(hud, t, p, dark)))
        .child(
            text(title)
                .font(p.k.ty.ui_medium)
                .color(p.text())
                .shrink()
                .min_w(0.)
                .truncate(),
        )
        .children((unread > 0).then(|| {
            text(unread.to_string())
                .font(p.meta())
                .color(slate_accent(p, dark))
                .px(4.)
                .radius(8.)
                .fill(slate_accent(p, dark).alpha(0.12))
                .label(format!("{} {unread}", tr("Unread")))
        }));
    Some(row().pt(8.).px(44.).justify_center().child(toggle))
}

pub(in crate::rune_ui::labs::slippy) fn attach<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    panel: El,
    state: HudState<S>,
) -> El {
    if !visible(hud) {
        return panel;
    }
    let flip = hud.card_left() - (WIDTH + GAP) < hud.insets.left;
    let x = if flip {
        hud.panel_width() + GAP
    } else {
        -WIDTH - GAP
    };
    let show_keys = hud.cmd_held && hud.mode == HudMode::Interactive;
    let new_button = row()
        .key("conversation-new")
        .role("button")
        .label(tr("New conversation"))
        .cursor(Cursor::Pointer)
        .h(24.)
        .px(4.)
        .gap(4.)
        .center_y()
        .radius(p.k.radius.md)
        .hover(p.k.c.hover)
        .on_press(move |m: &mut S, tx: &mut Tx| state(m).new_chat(tx));
    let new_button = if show_keys {
        new_button.child(key_badge(p, "⌘N"))
    } else {
        new_button
            .child(icon(&PLUS_SMALL, 12.).color(p.text()).a11y_hidden())
            .child(text(tr("New")).font(p.description()).color(p.text()))
    };
    let rail = single_glass(p, dark, "conversation-rail", WIDTH)
        .pin(Some(x), Some(0.), None, Some(0.))
        .transition(
            Transition::offset(if flip { -16. } else { 16. }, 0.).combined(Transition::opacity()),
        )
        .padding(8.)
        .gap(6.)
        .child(
            row()
                .px(4.)
                .h(28.)
                .center_y()
                .gap(4.)
                .child(
                    text(tr("Conversations"))
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .truncate()
                        .font(p.strong())
                        .color(p.text()),
                )
                .child(new_button),
        )
        .child(input(hud, p, state, false))
        .child(directory(hud, p, dark, state))
        .children(hud.snapshot.error.map(|e| {
            text(tr(e.message()))
                .font(p.meta())
                .color(p.danger())
                .wrap()
        }))
        .children(
            hud.rail
                .undo
                .as_ref()
                .and_then(|(ts, _)| {
                    hud.snapshot
                        .tasks
                        .iter()
                        .find(|t| t.archived && &t.ts == ts)
                })
                .map(|task| {
                    let task = task.clone();
                    row()
                        .key("archive-undo")
                        .role("button")
                        .label(tr("Undo"))
                        .h(28.)
                        .px(8.)
                        .center_y()
                        .gap(8.)
                        .radius(p.k.radius.md)
                        .fill(p.k.c.layer_02)
                        .hover(p.k.c.hover)
                        .cursor(Cursor::Pointer)
                        .child(
                            text(tr("Archived"))
                                .grow(1.)
                                .font(p.description())
                                .color(p.muted()),
                        )
                        .child(text(tr("Undo")).font(p.strong()).color(p.text()))
                        .on_press(move |m: &mut S, tx: &mut Tx| {
                            state(m).patch(&task, Patch::Archived(false), tx)
                        })
                }),
        );
    col()
        .key("conversation-stack")
        .shrink()
        .min_h(0.)
        .child(panel)
        .child(rail)
}

fn input<S: 'static>(hud: &SlippyHud, p: Paint, state: HudState<S>, rename: bool) -> El {
    let (key, label, edit) = if rename {
        (RENAME, tr("Rename"), &hud.rail.rename.as_ref().unwrap().1)
    } else {
        (FILTER, tr("Filter…"), &hud.rail.filter)
    };
    let field = text_input(
        edit,
        if rename {
            p.k.ty.ui_medium
        } else {
            p.description()
        },
    )
    .key(key)
    .label(label)
    .placeholder(label, p.faint())
    .w_full()
    .min_w(0.)
    .color(p.text())
    .caret(p.text(), p.k.selection())
    .on_edit(move |m: &mut S| {
        let rail = &mut state(m).rail;
        if rename {
            &mut rail.rename.as_mut().unwrap().1
        } else {
            &mut rail.filter
        }
    })
    .on_input_key(move |m: &mut S, event: &KeyEvent, tx| state(m).key(event, tx));
    if rename {
        return field.shrink();
    }
    row()
        .h(28.)
        .px(8.)
        .center_y()
        .radius(p.k.radius.md)
        .fill(p.text().alpha(0.05))
        .border(p.hair, p.k.c.border_weak)
        .child(field)
}

fn directory<S: 'static>(hud: &SlippyHud, p: Paint, dark: bool, state: HudState<S>) -> El {
    let query = hud.rail.filter.text.trim().to_lowercase();
    let matches = |t: &&Task| t.title.to_lowercase().contains(&query);
    let mut list = col().key("conversation-rows").gap(2.);
    for target in hud.local_targets() {
        let Target::Local(ref id) = target else {
            continue;
        };
        let title = hud
            .drafts
            .get(&target)
            .map(|d| d.text.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(tr("New conversation"));
        if !title.to_lowercase().contains(&query) {
            continue;
        }
        let active = target == hud.snapshot.target;
        let subtitle = if hud.pending.contains_key(&target) {
            tr("Sending…")
        } else {
            tr("Draft")
        };
        let show_keys = hud.cmd_held && hud.mode == HudMode::Interactive;
        let item = col()
            .key(format!("local-{id}"))
            .role("button")
            .label(title)
            .px(8.)
            .py(6.)
            .gap(2.)
            .radius(p.k.radius.md)
            .hover(p.k.c.hover)
            .cursor(Cursor::Pointer)
            .child(
                text(title)
                    .font(p.k.ty.ui_medium)
                    .color(p.text())
                    .truncate(),
            )
            .child(if show_keys {
                row().center_y().child(inline_key(p, "⌘↑↓"))
            } else {
                text(subtitle).font(p.meta()).color(p.muted())
            })
            .on_press(move |m: &mut S, tx: &mut Tx| state(m).choose(target.clone(), tx));
        list = list.child(if active {
            item.fill(p.k.c.layer_02)
        } else {
            item
        });
    }
    for (i, task) in hud
        .snapshot
        .tasks
        .iter()
        .filter(|t| !t.archived)
        .enumerate()
    {
        if !matches(&task) {
            continue;
        }
        list = list.child(thread(hud, p, dark, state, task, i));
    }
    let expanded = hud.rail.archived;
    list = list.child(
        row()
            .key("conversation-archived")
            .role("button")
            .label(tr("Archived"))
            .gap(6.)
            .px(6.)
            .h(28.)
            .center_y()
            .radius(p.k.radius.md)
            .hover(p.k.c.hover)
            .cursor(Cursor::Pointer)
            .child(
                icon(
                    if expanded {
                        &CHEVRON_DOWN
                    } else {
                        &CHEVRON_RIGHT
                    },
                    14.,
                )
                .color(p.muted())
                .a11y_hidden(),
            )
            .child(text(tr("Archived")).font(p.description()).color(p.muted()))
            .on_press(move |m: &mut S| state(m).rail.archived = !expanded),
    );
    if expanded {
        for task in hud
            .snapshot
            .tasks
            .iter()
            .filter(|t| t.archived)
            .filter(matches)
        {
            let task = task.clone();
            list = list.child(
                row()
                    .key(format!("restore-{}", task.ts))
                    .role("button")
                    .label(format!("{} {}", tr("Restore"), task.title))
                    .px(6.)
                    .h(32.)
                    .gap(6.)
                    .center_y()
                    .radius(p.k.radius.md)
                    .hover(p.k.c.hover)
                    .cursor(Cursor::Pointer)
                    .child(
                        text(task.title.clone())
                            .font(p.description())
                            .color(p.muted())
                            .grow(1.)
                            .shrink()
                            .min_w(0.)
                            .truncate(),
                    )
                    .child(text(tr("Restore")).font(p.meta()).color(p.text()))
                    .on_press(move |m: &mut S, tx: &mut Tx| {
                        state(m).patch(&task, Patch::Archived(false), tx)
                    }),
            );
        }
    }
    col()
        .key("conversation-scroll")
        .grow(1.)
        .shrink()
        .min_h(0.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list)
        .scroll_bar(p.k)
}

fn thread<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    state: HudState<S>,
    task: &Task,
    index: usize,
) -> El {
    let selected = hud.snapshot.selection.as_ref() == Some(&task.ts);
    let target = Target::server(&task.ts);
    let subtitle = if hud.pending.contains_key(&target) {
        tr("Sending…").into()
    } else if hud.drafts.get(&target).is_some_and(|d| !d.text.is_empty()) {
        tr("Draft").into()
    } else if !task.active_tasks.is_empty() {
        tr("Running").into()
    } else if task.status.working() {
        tr(task.status.label()).into()
    } else {
        age_for(hud, task.updated_at)
    };
    let editing = hud
        .rail
        .rename
        .as_ref()
        .is_some_and(|(t, _)| t.ts == task.ts);
    let mut title = if editing {
        input(hud, p, state, true)
    } else {
        text(task.title.clone())
            .font(p.k.ty.ui_medium)
            .color(p.text())
            .shrink()
            .min_w(0.)
            .truncate()
    };
    if selected && !editing {
        let rename = task.clone();
        title = title
            .key("thread-rename")
            .role("button")
            .label(format!("{} {}", tr("Rename"), task.title))
            .shortcut_hint("⌘R")
            .cursor(Cursor::Pointer)
            .on_press(move |m: &mut S, tx: &mut Tx| state(m).rename(rename.clone(), tx));
    }
    let show_keys = hud.cmd_held && hud.mode == HudMode::Interactive;
    let footer = if show_keys {
        let mut keys = row().gap(4.).center_y();
        if index < 9 {
            keys = keys.child(inline_key(p, &format!("⌘{}", index + 1)));
        } else if !selected {
            keys = keys.child(inline_key(p, "⌘↑↓"));
        }
        if selected {
            keys = keys.child(inline_key(p, "⌘R"));
            if task.ts != DEFAULT_TS {
                keys = keys.child(inline_key(p, "⌘⌫"));
            }
        }
        keys
    } else {
        row().gap(8.).center_y().child(
            text(subtitle.clone())
                .font(p.tabular(p.meta()))
                .color(p.muted())
                .shrink()
                .truncate(),
        )
    };
    let mut item = col()
        .key(task_key(&task.ts))
        .label(task.title.clone())
        .description(&subtitle)
        .px(8.)
        .py(6.)
        .gap(2.)
        .radius(p.k.radius.md)
        .child(
            row()
                .center_y()
                .justify_between()
                .gap(8.)
                .child(title)
                .children(dot(hud, task, p, dark)),
        )
        .child(footer);
    if selected {
        item = item.role("group").fill(p.k.c.layer_02);
    } else {
        item = item
            .role("button")
            .hover(p.k.c.hover)
            .cursor(Cursor::Pointer)
            .on_press(move |m: &mut S, tx: &mut Tx| state(m).choose(target.clone(), tx));
    }
    if task.ts != DEFAULT_TS {
        let archive = task.clone();
        item = item.a11y_action("archive", tr("Archive"), move |m: &mut S, tx| {
            state(m).patch(&archive, Patch::Archived(true), tx)
        });
    }
    item
}
