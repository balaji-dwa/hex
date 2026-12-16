use super::*;
use slippy::{DEFAULT_TS, Patch};

pub(super) const FILTER: &str = "conversation-filter";
pub(super) const RENAME: &str = "conversation-rename";

#[derive(Default)]
pub(in crate::rune_ui::labs::slippy) struct Rail {
    pub(super) open: bool,
    pub(super) archived: bool,
    pub(super) filter: TextEdit,
    pub(super) rename: Option<(Task, TextEdit)>,
    pub(super) undo: Option<(String, Instant)>,
}
impl Rail {
    pub(super) fn collapse(&mut self) {
        self.open = false;
        self.rename = None;
        self.filter = TextEdit::default();
    }
}

impl SlippyHud {
    pub(super) fn choose(&mut self, target: Target, tx: &mut Tx) {
        self.blur_draft();
        self.at_bottom = false;
        self.rail.rename = None;
        self.rail.filter = TextEdit::default();
        let ts = match &target {
            Target::Local(_) => None,
            Target::Default => Some(DEFAULT_TS.to_owned()),
            Target::Existing(ts) => Some(ts.clone()),
        };
        if self.fixture {
            self.snapshot.target = target;
            self.snapshot.selection = ts.clone();
            self.snapshot.selection_generation += 1;
            self.snapshot.detail = None;
            self.snapshot.live_stream = None;
        } else if let Ok(handle) = slippy::handle() {
            if let Target::Local(id) = target {
                handle.new_draft(id)
            } else if let Some(ts) = &ts {
                handle.select(ts.clone())
            }
            self.snapshot = handle.snapshot();
            self.sync_thumbs();
        }
        self.retarget_capture();
        tx.focus(COMPOSER, false);
        if let Some(ts) = ts {
            tx.scroll_into_view(hud_view::task_key(&ts));
        }
    }

    pub(super) fn new_chat(&mut self, tx: &mut Tx) {
        if let Ok(id) = slippy::idempotency_key() {
            self.choose(Target::Local(id), tx);
            self.rail.open = true;
        }
    }

    pub(super) fn toggle_rail(&mut self, tx: &mut Tx) {
        if self.rail.open {
            self.rail.collapse();
            tx.focus(COMPOSER, false);
        } else {
            self.rail.open = true;
            tx.focus_when_shown(FILTER, false);
        }
    }

    pub(super) fn rename(&mut self, task: Task, tx: &mut Tx) {
        self.rail.open = true;
        self.rail.filter.clear();
        let mut input = TextEdit::new(task.title.clone());
        input.set_selection(0, task.title.len());
        self.rail.rename = Some((task, input));
        tx.focus_when_shown(RENAME, true);
        tx.scroll_into_view(RENAME);
    }

    pub(super) fn patch(&mut self, task: &Task, change: Patch, tx: &mut Tx) {
        if matches!(change, Patch::Archived(true)) {
            if task.ts == DEFAULT_TS {
                return;
            }
            self.rail.open = true;
            self.rail.rename = None;
            let duration = Duration::from_secs(5);
            self.rail.undo = Some((task.ts.clone(), Instant::now() + duration));
            tx.wake_after(duration);
        } else if matches!(change, Patch::Archived(false)) {
            self.rail.undo = None;
        }
        if self.fixture {
            if let Some(row) = self.snapshot.tasks.iter_mut().find(|t| t.ts == task.ts) {
                match change {
                    Patch::Title(title) => row.title = title,
                    Patch::Archived(value) => row.archived = value,
                }
            }
            if self.selected().is_some_and(|t| t.archived)
                && let Some(next) = self.snapshot.tasks.iter().find(|t| !t.archived)
            {
                self.choose(Target::server(&next.ts), tx);
            }
        } else if let Ok(handle) = slippy::handle() {
            handle.patch_thread(task, change);
        }
        tx.focus(COMPOSER, false);
    }

    pub(super) fn expire_undo(&mut self, tx: &mut Tx) -> bool {
        if let Some((_, deadline)) = &self.rail.undo {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.rail.undo = None;
                return true;
            }
            tx.wake_after(left);
        }
        false
    }

    pub(in crate::rune_ui::labs::slippy) fn key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.mode != HudMode::Interactive {
            return false;
        }
        if event.key == Key::Escape {
            if self.capture.phase.live() {
                self.control(Control::Cancel, tx);
            } else if self.rail.rename.take().is_some() {
                tx.focus(COMPOSER, false);
            } else if self.rail.filter.focused || !self.rail.filter.text.is_empty() {
                self.rail.filter = TextEdit::default();
                tx.focus(COMPOSER, false);
            } else if self.rail.open {
                self.toggle_rail(tx);
            } else {
                self.close(tx);
            }
            return true;
        }
        if !self.snapshot.threads_capable {
            return false;
        }
        let mods = event.mods;
        if mods.ctrl || mods.alt || mods.shift {
            return false;
        }
        if event.key == Key::Enter && !mods.cmd {
            if let Some((task, edit)) = self.rail.rename.take() {
                let title = edit.text.trim();
                if title.is_empty() {
                    self.rail.rename = Some((task, edit));
                } else {
                    self.patch(&task, Patch::Title(title.into()), tx);
                }
                return true;
            }
            if self.rail.filter.focused {
                let query = self.rail.filter.text.to_lowercase();
                if let Some(task) = self
                    .snapshot
                    .tasks
                    .iter()
                    .find(|t| !t.archived && t.title.to_lowercase().contains(&query))
                {
                    self.choose(Target::server(&task.ts), tx);
                }
                return true;
            }
        }
        if !mods.cmd {
            return false;
        }
        if event.is_command('n') {
            if !tx.key_repeat() {
                self.new_chat(tx)
            }
        } else if event.is_command('k') {
            if !tx.key_repeat() {
                self.toggle_rail(tx)
            }
        } else if event.is_command('r') {
            if let Some(task) = self.selected().cloned() {
                self.rename(task, tx)
            }
        } else if event.key == Key::Backspace {
            if !tx.key_repeat()
                && let Some(task) = self.selected().cloned()
            {
                self.patch(&task, Patch::Archived(true), tx)
            }
        } else {
            let tasks: Vec<_> = self.snapshot.tasks.iter().filter(|t| !t.archived).collect();
            let n = tasks.len();
            if n == 0 {
                return false;
            }
            let index = tasks
                .iter()
                .position(|t| Some(&t.ts) == self.snapshot.selection.as_ref());
            let next = if event.is_command('[') {
                index.map_or(n - 1, |i| (i + n - 1) % n)
            } else if event.is_command(']') {
                index.map_or(0, |i| (i + 1) % n)
            } else if let Some(i) = ('1'..='9').position(|c| event.is_command(c)) {
                i
            } else {
                return false;
            };
            if let Some(task) = tasks.get(next) {
                self.choose(Target::server(&task.ts), tx)
            }
        }
        true
    }
}
