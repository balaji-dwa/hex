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
    fn capture_active(&self) -> bool {
        self.capture.phase.live()
            || self.capture.job != SettledJob::None
            || self.capture.staged.is_some()
            || self.capture.sending_inline()
    }

    pub(super) fn local_has_entry(&self, target: &Target) -> bool {
        self.drafts
            .get(target)
            .is_some_and(|draft| !draft.text.trim().is_empty())
            || self.pending.contains_key(target)
            || self.errors.contains_key(target)
            || (self.capture_active() && self.capture.target == *target)
    }

    pub(super) fn local_targets(&self) -> Vec<Target> {
        let mut ids: Vec<String> = self
            .session_locals
            .iter()
            .cloned()
            .chain(self.drafts.iter().filter_map(|(t, d)| match t {
                Target::Local(id) if !d.text.trim().is_empty() => Some(id.clone()),
                _ => None,
            }))
            .chain(self.pending.keys().filter_map(|t| match t {
                Target::Local(id) => Some(id.clone()),
                _ => None,
            }))
            .chain(self.errors.keys().filter_map(|t| match t {
                Target::Local(id) => Some(id.clone()),
                _ => None,
            }))
            .chain(
                self.capture_active()
                    .then_some(&self.capture.target)
                    .into_iter()
                    .filter_map(|t| match t {
                        Target::Local(id) => Some(id.clone()),
                        _ => None,
                    }),
            )
            .chain(match &self.snapshot.target {
                Target::Local(id) => Some(id.clone()),
                _ => None,
            })
            .collect();
        ids.sort();
        ids.dedup();
        ids.into_iter().map(Target::Local).collect()
    }

    pub(super) fn prune_empty_local_drafts(&mut self) {
        self.drafts
            .retain(|t, d| !matches!(t, Target::Local(_)) || !d.text.trim().is_empty());
    }

    pub(super) fn discard_empty_local_target(&mut self) {
        self.session_locals.clear();
        self.prune_empty_local_drafts();
        let Target::Local(id) = self.snapshot.target.clone() else {
            return;
        };
        if self.local_has_entry(&self.snapshot.target) {
            return;
        }
        if self.fixture {
            if let Some(next) = self.snapshot.tasks.iter().find(|t| !t.archived) {
                let ts = next.ts.clone();
                self.snapshot.target = Target::server(&ts);
                self.snapshot.selection = Some(ts);
            } else {
                self.snapshot.target = Target::Default;
                self.snapshot.selection = None;
            }
            self.snapshot.selection_generation += 1;
            self.snapshot.detail = None;
            self.snapshot.live_stream = None;
        } else if let Ok(handle) = slippy::handle() {
            handle.discard_draft(&id);
            self.snapshot = handle.snapshot();
            self.sync_thumbs();
        }
    }

    pub(in crate::rune_ui::labs::slippy) fn choose(&mut self, target: Target, tx: &mut Tx) {
        self.blur_draft();
        if let Target::Local(id) = &target
            && !self.session_locals.iter().any(|existing| existing == id)
        {
            self.session_locals.push(id.clone());
        }
        self.at_bottom = false;
        self.copied_message = None;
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
        if let Some(existing) = self
            .session_locals
            .iter()
            .find(|id| !self.local_has_entry(&Target::Local((*id).clone())))
            .cloned()
        {
            self.choose(Target::Local(existing), tx);
            self.rail.open = true;
            return;
        }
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
        let mods = event.mods;
        if mods.ctrl || mods.alt || mods.shift {
            return false;
        }
        if mods.cmd {
            if event.is_command('w') {
                if !tx.key_repeat() {
                    self.close(tx);
                }
                return true;
            }
            if event.is_command('d') && self.can_record() && !self.sending() {
                if !tx.key_repeat() {
                    self.control(Control::Record, tx);
                }
                return true;
            }
            if event.is_command('.') && self.capture.phase.live() {
                if !tx.key_repeat() {
                    self.control(Control::Cancel, tx);
                }
                return true;
            }
            if event.key == Key::Enter {
                if !tx.key_repeat() {
                    if self.capture.phase.live() && self.capture.phase != InputPhase::Unlocking {
                        self.control(Control::Send, tx);
                    } else if self.can_send() {
                        self.send(tx);
                    }
                }
                return true;
            }
        }
        if !self.snapshot.threads_capable {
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
        } else if matches!(event.key, Key::Up | Key::Down) {
            let mut targets = self.local_targets();
            targets.extend(
                self.snapshot
                    .tasks
                    .iter()
                    .filter(|t| !t.archived)
                    .map(|t| Target::server(&t.ts)),
            );
            let n = targets.len();
            if n == 0 {
                return false;
            }
            let index = targets.iter().position(|t| *t == self.snapshot.target);
            let next = if event.key == Key::Up {
                index.map_or(n - 1, |i| (i + n - 1) % n)
            } else {
                index.map_or(0, |i| (i + 1) % n)
            };
            if let Some(target) = targets.get(next)
                && *target != self.snapshot.target
            {
                self.choose(target.clone(), tx)
            }
        } else if let Some(i) = ('1'..='9').position(|c| event.is_command(c)) {
            let tasks: Vec<_> = self.snapshot.tasks.iter().filter(|t| !t.archived).collect();
            if let Some(task) = tasks.get(i) {
                self.choose(Target::server(&task.ts), tx)
            }
        } else {
            return false;
        }
        true
    }
}
