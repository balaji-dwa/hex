//! Interactive floating overlay of today's steps, toggled with ⌥⇧P or the menu bar.

use std::sync::Arc;

use rune::{Cursor, Cx, El, Key, KeyEvent, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant};
use rune_theme_opencode::icons;

use super::{Paint, Planner, model};

pub(super) const SIZE: (f32, f32) = (368., 540.);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PeekStep {
    pub index: usize,
    pub text: String,
    pub done: bool,
}

#[derive(Default)]
pub(super) struct Peek {
    pub shown: bool,
    pub committed: bool,
    pub date_label: String,
    pub focus: String,
    pub steps: Vec<PeekStep>,
    /// Highlighted row in display order when navigated with ↑/↓.
    pub selected: Option<usize>,
    pub on_toggle: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    pub on_open: Option<Arc<dyn Fn() + Send + Sync>>,
    pub on_close: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(target_os = "macos")]
    pub handle: Option<rune::OverlayHandle<Self>>,
}

impl Peek {
    pub(super) fn snapshot(planner: &Planner, away: bool, dictating: bool, pinned: bool) -> Self {
        let shown = pinned && !away && !dictating && !planner.visible && !planner.unreadable;
        if !shown {
            return Self::default();
        }
        let day = planner.ledger.day_ref(planner.date);
        let committed = day.is_some_and(|day| day.committed);
        let focus = day
            .map(|day| day.problem.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        let steps = day
            .into_iter()
            .flat_map(|day| day.steps.iter().enumerate())
            .filter(|(_, step)| !step.text.trim().is_empty())
            .map(|(index, step)| PeekStep {
                index,
                text: step.text.clone(),
                done: step.done,
            })
            .collect();
        Self {
            shown,
            committed,
            date_label: model::human_date_label(planner.date),
            focus,
            steps,
            selected: None,
            on_toggle: None,
            on_open: None,
            on_close: None,
            #[cfg(target_os = "macos")]
            handle: None,
        }
    }

    pub(super) fn same_data(&self, other: &Self) -> bool {
        self.shown == other.shown
            && self.committed == other.committed
            && self.date_label == other.date_label
            && self.focus == other.focus
            && self.steps == other.steps
    }

    /// Display order matches the ledger order so steps never jump under the pointer or highlight.
    fn ordered_indices(&self) -> Vec<usize> {
        self.steps.iter().map(|s| s.index).collect()
    }

    pub(super) fn toggle_step(&mut self, index: usize) {
        if !self.committed {
            return;
        }
        if let Some(pos) = self.steps.iter().position(|step| step.index == index) {
            self.steps[pos].done = !self.steps[pos].done;
            self.selected = Some(pos);
            #[cfg(target_os = "macos")]
            if let Some(handle) = &self.handle {
                handle.request_keys();
            }
        }
        if let Some(callback) = &self.on_toggle {
            callback(index);
        }
    }

    /// Unpins and hides the card now. The driver's next snapshot already
    /// reads hidden, so `present` sees no change and would never hide the
    /// window itself.
    pub(super) fn close(&mut self) {
        self.selected = None;
        if let Some(callback) = &self.on_close {
            callback();
        }
        self.shown = false;
        #[cfg(target_os = "macos")]
        if let Some(handle) = &self.handle {
            handle.hide();
        }
    }

    pub(super) fn open_planner(&self) {
        if let Some(callback) = &self.on_open {
            callback();
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn present(handle: &rune::OverlayHandle<Self>, next: Self) {
        let own = handle.clone();
        handle.update_if(move |state, tx| {
            if state.same_data(&next) {
                return false;
            }
            if state.shown != next.shown {
                if next.shown {
                    own.show();
                } else {
                    own.hide();
                }
            }
            state.shown = next.shown;
            state.committed = next.committed;
            state.date_label = next.date_label;
            state.focus = next.focus;
            state.steps = next.steps;
            if !next.shown || state.selected.is_some_and(|i| i >= state.steps.len()) {
                state.selected = None;
            }
            // Never request_keys() on open: glancing at Today's Steps must not swallow
            // typing in the active app. Keys are only taken after clicking inside a pinned card.
            tx.instant();
            true
        });
    }
}

pub(super) fn on_focus(state: &mut Peek, focused: bool, _: &mut Tx) {
    if !focused {
        state.selected = None;
    }
}

pub(super) fn on_key(state: &mut Peek, event: &KeyEvent, tx: &mut Tx) -> bool {
    if !state.shown || tx.key_repeat() {
        return false;
    }
    let order = state.ordered_indices();
    match event.key {
        Key::Escape => {
            state.close();
            true
        }
        Key::Down if !order.is_empty() => {
            tx.blur();
            let next = match state.selected {
                None => 0,
                Some(i) => (i + 1) % order.len(),
            };
            state.selected = Some(next);
            true
        }
        Key::Up if !order.is_empty() => {
            tx.blur();
            let next = match state.selected {
                None => order.len() - 1,
                Some(0) => order.len() - 1,
                Some(i) => i - 1,
            };
            state.selected = Some(next);
            true
        }
        Key::Text(ref t) if t == " " && state.committed && !order.is_empty() => {
            let pos = state.selected.unwrap_or(0).min(order.len() - 1);
            state.toggle_step(order[pos]);
            true
        }
        Key::Enter if state.committed && !order.is_empty() => {
            let pos = state.selected.unwrap_or(0).min(order.len() - 1);
            state.toggle_step(order[pos]);
            true
        }
        _ => false,
    }
}

fn checkbox_box(done: bool, p: Paint) -> El {
    let mut box_el = el()
        .key("checkbox-box")
        .size(18., 18.)
        .mt(1.)
        .center()
        .radius(5.)
        .a11y_hidden();
    if done {
        let (fill, check_color) = if p.k.dark {
            (p.k.c.success.fg, p.k.c.bg_base)
        } else {
            (p.k.c.success.icon, p.k.c.white)
        };
        box_el = box_el
            .fill(fill)
            .border(1., fill)
            .child(icon(&icons::CHECK, 12.).color(check_color));
    } else {
        box_el = box_el.fill(p.k.c.bg_base).border(1.5, p.k.c.border_strong);
    }
    box_el
}

fn step_row(step: &PeekStep, checkable: bool, highlighted: bool, p: Paint) -> El {
    let step_index = step.index;
    let mut label = text(&step.text)
        .key("task")
        .font(p.k.ty.ui)
        .color(if step.done { p.muted() } else { p.text() })
        .wrap_anywhere()
        .grow(1.)
        .shrink();
    if step.done {
        label = label.strikes(super::view::word_strikes(&step.text, p.muted()));
    }
    let border_color = if highlighted {
        p.k.c.border_focus
    } else if step.done {
        p.k.c.border_muted
    } else {
        p.k.c.border_base
    };
    let mut inner = row()
        .key(format!("todo-{step_index}"))
        .w_full()
        .gap(12.)
        .px(12.)
        .py(10.)
        .radius(p.k.radius.md)
        .fill(if step.done {
            p.k.c.bg_base
        } else {
            p.k.c.layer_01
        })
        .border(if highlighted { 1.5 } else { p.hair }, border_color);

    if checkable {
        inner = inner
            .role("checkbox")
            .label(&step.text)
            .checked(step.done)
            .cursor(Cursor::Pointer)
            .hit()
            .on_press(move |state: &mut Peek| state.toggle_step(step_index))
            .child(checkbox_box(step.done, p))
            .child(label);
        p.k.interactive(inner)
    } else {
        inner
            .child(
                el().size(6., 6.)
                    .mt(7.)
                    .radius(999.)
                    .fill(p.k.c.border_strong)
                    .a11y_hidden(),
            )
            .child(label)
    }
}

pub(super) fn view(state: &Peek, cx: &mut Cx<Peek>) -> El {
    let p = Paint::new(cx.system_dark(), cx.env().scale);
    let total = state.steps.len();
    let done = state.steps.iter().filter(|step| step.done).count();
    let all_done = state.committed && total > 0 && done == total;
    let is_draft = !state.committed && total > 0;

    let has_body_open_cta = is_draft || total == 0;
    let open_btn = Button::new("Open planner")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .on_press(|s: &mut Peek| s.open_planner())
        .build(p.k)
        .key("peek-open")
        .hit();

    let mut top_row = row()
        .w_full()
        .center_y()
        .gap(6.)
        .child(text("Today").font(p.k.ty.ui_medium).color(p.text()))
        .child(
            text(format!("· {}", state.date_label))
                .font(p.k.ty.small)
                .color(p.muted())
                .grow(1.)
                .shrink()
                .truncate(),
        );

    if !has_body_open_cta {
        top_row = top_row.child(open_btn);
    }
    top_row = top_row.child(
        IconButton::new(&icons::CLOSE)
            .label("Close today’s steps")
            .variant(IconButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(Peek::close)
            .build(p.k)
            .key("peek-close")
            .hit(),
    );

    let mut header = col()
        .key("peek-header")
        .w_full()
        .px(16.)
        .pt(14.)
        .pb(12.)
        .gap(8.)
        .child(top_row);

    if !state.focus.is_empty() {
        header = header.child(
            text(&state.focus)
                .key("peek-focus")
                .font(p.k.ty.ui)
                .color(p.text())
                .wrap_anywhere(),
        );
    }

    if is_draft {
        header = header.child(
            row()
                .key("peek-draft-banner")
                .w_full()
                .center_y()
                .gap(8.)
                .child(
                    row()
                        .px(8.)
                        .h(20.)
                        .center()
                        .radius(999.)
                        .fill(p.k.c.warning.bg)
                        .border(p.hair, p.k.c.warning.border)
                        .child(
                            text("Draft · not committed")
                                .font(p.k.ty.small_medium)
                                .color(super::view::warning_text(p)),
                        ),
                )
                .child(el().grow(1.))
                .child(
                    Button::new("Finish planning →")
                        .variant(ButtonVariant::Submit)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut Peek| s.open_planner())
                        .build(p.k)
                        .key("peek-finish-draft")
                        .hit(),
                ),
        );
    } else if total > 0 {
        let ratio = (done as f32 / total as f32).clamp(0.0, 1.0);
        header = header.child(
            row()
                .key("peek-progress")
                .w_full()
                .center_y()
                .gap(10.)
                .child(
                    row()
                        .grow(1.)
                        .h(4.)
                        .radius(999.)
                        .fill(p.k.c.layer_02)
                        .clip_soft(0.)
                        .child(el().h_full().w_frac(ratio).radius(999.).fill(if all_done {
                            p.k.c.success.fg
                        } else {
                            p.text()
                        })),
                )
                .child(
                    text(if all_done {
                        "All done".into()
                    } else {
                        format!("{done} of {total}")
                    })
                    .key("peek-count")
                    .font(p.k.ty.small_medium.features("'tnum' 1"))
                    .color(if all_done { p.success() } else { p.muted() }),
                ),
        );
    }

    let mut cards = col().key("todo-cards").w_full().gap(8.).px(12.).py(12.);

    if all_done {
        cards = cards.child(
            row()
                .key("all-done-banner")
                .w_full()
                .px(12.)
                .py(10.)
                .gap(8.)
                .center_y()
                .radius(p.k.radius.md)
                .fill(p.k.c.success.bg)
                .border(p.hair, p.k.c.success.border)
                .child(icon(&icons::CHECK, 14.).color(p.success()))
                .child(
                    text("All steps complete for today.")
                        .font(p.k.ty.ui_medium)
                        .color(p.success()),
                ),
        );
    }

    for (display_pos, step) in state.steps.iter().enumerate() {
        let hi = state.selected == Some(display_pos);
        cards = cards.child(step_row(step, state.committed, hi, p));
    }

    if state.steps.is_empty() {
        cards = cards.child(
            col()
                .key("no-todos")
                .w_full()
                .padding(16.)
                .gap(10.)
                .radius(p.k.radius.md)
                .fill(p.k.c.layer_01)
                .border(p.hair, p.k.c.border_base)
                .child(
                    text("No plan for today yet")
                        .font(p.k.ty.ui_medium)
                        .color(p.text()),
                )
                .child(
                    text("Take a few minutes to pick your focus and commit to today’s steps.")
                        .font(p.k.ty.small)
                        .color(p.muted())
                        .wrap(),
                )
                .child(
                    Button::new("Plan today")
                        .variant(ButtonVariant::Submit)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut Peek| s.open_planner())
                        .build(p.k)
                        .key("peek-plan-today")
                        .hit(),
                ),
        );
    }

    let footer_hint = if total == 0 {
        "⌥⇧P or × closes"
    } else if is_draft {
        "Commit to check off · ⌥⇧P or × closes"
    } else if state.selected.is_some() {
        "↑↓ + Space to check off · ⌥⇧P, Esc, or × closes"
    } else {
        "Click a step to check off · ⌥⇧P or × closes"
    };

    let surface = col()
        .key("peek-surface")
        .w_full()
        .max_h(SIZE.1 - 16.)
        .radius(p.k.radius.xl)
        .fill(p.k.c.bg_base)
        .border(p.hair, p.k.c.border_base)
        .clip_rounded(p.k.radius.xl)
        .hit()
        .child(header)
        .child(el().w_full().h(p.hair).fill(p.k.c.border_muted))
        .child(
            col()
                .key("todo-scroll")
                .w_full()
                .max_h(SIZE.1 - 168.)
                .shrink()
                .hit()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(cards),
        )
        .child(el().w_full().h(p.hair).fill(p.k.c.border_muted))
        .child(
            row()
                .key("peek-footer")
                .w_full()
                .px(16.)
                .py(9.)
                .center_y()
                .child(
                    text(footer_hint)
                        .font(p.k.ty.small)
                        .color(p.muted())
                        .truncate(),
                ),
        );

    col()
        .key("planner-todos")
        .role("region")
        .label("Today's tasks")
        .w_full()
        .h_full()
        .padding(8.)
        .child(p.k.elevate(surface, &p.k.elevation.floating))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::super::{Ledger, Step, model::Day};
    use super::*;
    use rune::{Env, Mods, Runtime, text::TextSystem};

    fn runtime_with(state: Peek, dark: bool) -> Runtime<Peek> {
        let text = TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES);
        let mut rt = super::super::super::offscreen::runtime(
            state,
            view,
            SIZE,
            Env {
                scale: 1.,
                system_dark: dark,
            },
            text,
        );
        rt.on_key = Some(on_key);
        rt.frame(0.);
        rt
    }

    fn runtime(steps: Vec<PeekStep>, dark: bool) -> Runtime<Peek> {
        runtime_with(
            Peek {
                shown: true,
                committed: !steps.is_empty(),
                date_label: "Fri, Nov 20".into(),
                focus: "Make the daily planning overlay feel effortless".into(),
                steps,
                selected: None,
                on_toggle: None,
                on_open: None,
                on_close: None,
                #[cfg(target_os = "macos")]
                handle: None,
            },
            dark,
        )
    }

    #[test]
    fn peek_reads_todays_steps_and_respects_visibility_rules() {
        let mut ledger = Ledger::default();
        for date in [99, 100] {
            ledger.days.push(Day {
                date,
                problem: format!("Focus {date}"),
                committed: true,
                steps: vec![
                    Step {
                        text: format!("Unfinished {date}"),
                        done: false,
                    },
                    Step {
                        text: "Already finished".into(),
                        done: true,
                    },
                ],
                ..Default::default()
            });
        }
        let mut planner = Planner::new(ledger, 100, None);
        let peek = Peek::snapshot(&planner, false, false, true);
        assert!(peek.shown);
        assert!(peek.committed);
        assert_eq!(peek.steps.len(), 2);
        assert_eq!(peek.steps[0].text, "Unfinished 100");
        assert!(!peek.steps[0].done);
        assert!(peek.steps[1].done);
        assert!(
            !Peek::snapshot(&planner, false, false, false).shown,
            "closed"
        );
        assert!(
            !Peek::snapshot(&planner, false, true, true).shown,
            "dictating"
        );
        assert!(
            !Peek::snapshot(&planner, true, false, true).shown,
            "lock/sleep"
        );
        planner.visible = true;
        assert!(
            !Peek::snapshot(&planner, false, false, true).shown,
            "full planner takes priority"
        );
        planner.visible = false;
        planner.unreadable = true;
        assert!(!Peek::snapshot(&planner, false, false, true).shown);
        planner.unreadable = false;
        planner.date = 101;
        assert!(
            Peek::snapshot(&planner, false, false, true)
                .steps
                .is_empty(),
            "never show yesterday as today"
        );
    }

    #[test]
    fn peek_steps_are_checkable_and_keyboard_controllable() {
        let toggled = Arc::new(AtomicUsize::new(usize::MAX));
        let opened = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let t = Arc::clone(&toggled);
        let o = Arc::clone(&opened);
        let c = Arc::clone(&closed);
        let mut rt = runtime(
            vec![
                PeekStep {
                    index: 0,
                    text: "Ship a daily checklist".into(),
                    done: false,
                },
                PeekStep {
                    index: 1,
                    text: "Verify dark and light renders".into(),
                    done: true,
                },
            ],
            true,
        );
        rt.state.on_toggle = Some(Arc::new(move |idx| {
            t.store(idx, Ordering::Release);
        }));
        rt.state.on_open = Some(Arc::new(move || {
            o.store(true, Ordering::Release);
        }));
        rt.state.on_close = Some(Arc::new(move || {
            c.store(true, Ordering::Release);
        }));

        let (x, y) = rt.find("todo-0").expect("todo-0 checkbox row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.01);
        assert!(rt.state.steps[0].done, "clicking step checks it off");
        assert_eq!(toggled.load(Ordering::Acquire), 0);
        assert!(rt.find("all-done-banner").is_some());

        assert_eq!(rt.state.selected, Some(0));
        assert!(rt.find("peek-close").is_some());
        on_focus(&mut rt.state, false, &mut Tx::default());

        // Down highlights step 0, then Space toggles it in place (pressing again undoes it cleanly).
        rt.key(KeyEvent {
            key: Key::Down,
            mods: Mods::default(),
        });
        rt.frame(0.01);
        assert_eq!(rt.state.selected, Some(0));
        rt.key(KeyEvent {
            key: Key::Text(" ".into()),
            mods: Mods::default(),
        });
        rt.frame(0.01);
        assert!(
            !rt.state.steps[0].done,
            "Space toggles highlighted step in place"
        );
        assert_eq!(
            rt.state.selected,
            Some(0),
            "highlight stays on the same step"
        );
        rt.key(KeyEvent {
            key: Key::Text(" ".into()),
            mods: Mods::default(),
        });
        rt.frame(0.01);
        assert!(rt.state.steps[0].done, "second Space undoes the same step");

        // Losing window focus clears keyboard selection so footer reverts from "↑↓ + Space".
        on_focus(&mut rt.state, false, &mut Tx::default());
        assert_eq!(rt.state.selected, None);

        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.01);
        assert!(closed.load(Ordering::Acquire));
        assert!(!rt.state.shown);

        let (ox, oy) = rt.find("peek-open").expect("open planner button");
        rt.pointer_down(ox, oy);
        rt.pointer_up(ox, oy);
        rt.frame(0.01);
        assert!(opened.load(Ordering::Acquire));
    }

    #[test]
    fn peek_marks_uncommitted_drafts_as_read_only() {
        let mut rt = runtime(
            vec![PeekStep {
                index: 0,
                text: "Uncommitted draft step".into(),
                done: false,
            }],
            true,
        );
        rt.state.committed = false;
        rt.invalidate();
        rt.frame(0.01);
        assert!(rt.find("peek-draft-banner").is_some());
        let (x, y) = rt.find("todo-0").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.01);
        assert!(
            !rt.state.steps[0].done,
            "draft steps are read-only until committed"
        );
    }

    #[test]
    fn peek_wraps_and_scrolls_every_task() {
        let steps: Vec<_> = (0..100)
            .map(|i| PeekStep {
                index: i,
                text: format!("Task {i}: {}", "a long step that wraps ".repeat(5)),
                done: false,
            })
            .collect();
        let mut rt = runtime(steps, true);
        let elements = rt.elements();
        assert_eq!(
            elements
                .iter()
                .filter(|e| e.key.as_deref() == Some("task"))
                .count(),
            100
        );
        let task = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("task"))
            .unwrap();
        assert!(task.rect[3] > 40. && task.rect[0] + task.rect[2] <= SIZE.0 - 12.);
        let scroll = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("todo-scroll"))
            .unwrap()
            .rect;
        assert!(scroll[3] <= SIZE.1 - 168.);
        assert!(
            !rt.hit_regions().is_empty(),
            "cards and scroll receive the pointer without keyboard focus"
        );
        rt.wheel(scroll[0] + 30., scroll[1] + 30., -100_000.);
        rt.settle_all();
        rt.frame(1.);
        let last = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("todo-99"))
            .unwrap();
        assert!(
            last.rect[1] + last.rect[3] <= SIZE.1,
            "last task is reachable by scrolling"
        );
        let empty = runtime(Vec::new(), false);
        assert!(empty.find("no-todos").is_some());
        assert!(empty.find("peek-plan-today").is_some());
    }

    #[test]
    fn peek_copy_and_actions_follow_content_and_keyboard_focus() {
        let footer = |rt: &Runtime<Peek>| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("peek-footer"))
                .and_then(|_| {
                    rt.elements()
                        .into_iter()
                        .rev()
                        .find(|e| e.text.is_some())
                        .and_then(|e| e.text)
                })
                .unwrap_or_default()
        };

        let rt_empty = runtime_with(
            Peek {
                shown: true,
                committed: false,
                date_label: "Fri, Nov 20".into(),
                ..Default::default()
            },
            true,
        );
        assert!(rt_empty.find("peek-plan-today").is_some());
        assert!(
            rt_empty.find("peek-open").is_none(),
            "empty state hides duplicate header Open planner button"
        );
        assert_eq!(footer(&rt_empty), "⌥⇧P or × closes");

        let rt_menu = runtime_with(
            Peek {
                shown: true,
                committed: true,
                date_label: "Fri, Nov 20".into(),
                steps: vec![PeekStep {
                    index: 0,
                    text: "Ship clean build".into(),
                    done: false,
                }],
                ..Default::default()
            },
            true,
        );
        assert!(rt_menu.find("peek-open").is_some());
        assert_eq!(
            footer(&rt_menu),
            "Click a step to check off · ⌥⇧P or × closes"
        );

        // Only advertise Escape once a step has keyboard focus.
        let rt_menu_selected = runtime_with(
            Peek {
                shown: true,
                committed: true,
                date_label: "Fri, Nov 20".into(),
                steps: vec![PeekStep {
                    index: 0,
                    text: "Ship clean build".into(),
                    done: false,
                }],
                selected: Some(0),
                ..Default::default()
            },
            true,
        );
        assert_eq!(
            footer(&rt_menu_selected),
            "↑↓ + Space to check off · ⌥⇧P, Esc, or × closes"
        );

        // Draft state hides duplicate header Open planner button.
        let rt_draft = runtime_with(
            Peek {
                shown: true,
                committed: false,
                date_label: "Fri, Nov 20".into(),
                steps: vec![PeekStep {
                    index: 0,
                    text: "Draft step".into(),
                    done: false,
                }],
                ..Default::default()
            },
            true,
        );
        assert_eq!(footer(&rt_draft), "Commit to check off · ⌥⇧P or × closes");
        assert!(rt_draft.find("peek-finish-draft").is_some());
        assert!(
            rt_draft.find("peek-open").is_none(),
            "draft state hides duplicate header Open planner button"
        );
    }

    #[test]
    fn peek_renders() {
        #[cfg(target_os = "linux")]
        let _goldens = super::super::super::tests::Goldens::collect();
        let folder = std::env::var_os("HEX_PLANNER_RENDERS").map(std::path::PathBuf::from);
        if !cfg!(target_os = "linux") && folder.is_none() {
            return;
        }
        #[cfg(target_os = "linux")]
        let gpu = super::super::super::tests::gpu().expect("Planner cards need a GPU");
        #[cfg(not(target_os = "linux"))]
        let gpu = rune::render::Gpu::try_new(rune::render::Gpu::instance(), None).unwrap();
        let sample_steps = || {
            vec![
                PeekStep {
                    index: 0,
                    text: "Finish the smallest useful Planner improvement".into(),
                    done: false,
                },
                PeekStep {
                    index: 1,
                    text: "Review the Rune renders in light and dark mode".into(),
                    done: false,
                },
                PeekStep {
                    index: 2,
                    text: "Install the verified build and keep shortcuts working".into(),
                    done: true,
                },
            ]
        };
        for dark in [false, true] {
            let suffix = if dark { "dark" } else { "light" };
            let mut rt = runtime(sample_steps(), dark);
            let pixels =
                super::super::super::offscreen::draw(&gpu, &mut rt, SIZE.0 as u32, SIZE.1 as u32);
            if let Some(folder) = &folder {
                std::fs::create_dir_all(folder).unwrap();
                rune::render::write_png(
                    &folder.join(format!("planner-todos-{suffix}.png")),
                    SIZE.0 as u32,
                    SIZE.1 as u32,
                    &pixels,
                )
                .unwrap();
            }
            #[cfg(target_os = "linux")]
            super::super::super::tests::check_render(
                "planner-todos",
                dark,
                Some((SIZE.0 as u32, SIZE.1 as u32, pixels)),
            );

            // Also render all pinned and edge states when generating review PNGs.
            if let Some(folder) = &folder {
                type PeekVariant = (&'static str, fn(&mut Peek));
                let variants: [PeekVariant; 4] = [
                    ("planner-todos-pinned-selected", |s| {
                        s.selected = Some(0);
                    }),
                    ("planner-todos-all-done", |s| {
                        for step in &mut s.steps {
                            step.done = true;
                        }
                    }),
                    ("planner-todos-draft", |s| {
                        s.committed = false;
                        for step in &mut s.steps {
                            step.done = false;
                        }
                    }),
                    ("planner-todos-empty", |s| {
                        s.committed = false;
                        s.focus.clear();
                        s.steps.clear();
                    }),
                ];
                for (name, configure) in variants {
                    let mut state = Peek {
                        shown: true,
                        committed: true,
                        date_label: "Fri, Nov 20".into(),
                        focus: "Make the daily planning overlay feel effortless".into(),
                        steps: sample_steps(),
                        selected: None,
                        on_toggle: None,
                        on_open: None,
                        on_close: None,
                        #[cfg(target_os = "macos")]
                        handle: None,
                    };
                    configure(&mut state);
                    let mut rt = runtime_with(state, dark);
                    let px = super::super::super::offscreen::draw(
                        &gpu,
                        &mut rt,
                        SIZE.0 as u32,
                        SIZE.1 as u32,
                    );
                    rune::render::write_png(
                        &folder.join(format!("{name}-{suffix}.png")),
                        SIZE.0 as u32,
                        SIZE.1 as u32,
                        &px,
                    )
                    .unwrap();
                }
            }
        }
    }
}
