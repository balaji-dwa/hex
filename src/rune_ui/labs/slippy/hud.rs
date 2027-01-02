//! Native presentation and account-scoped drafts for the Slippy HUD.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::Receiver;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSTimer};
use rune::{
    Align, Cx, DisplayTarget, Image, ImageCache, Key, KeyEvent, KeyPolicy, OverlayHandle,
    OverlayInput, OverlayOptions, OverlayPlacement, OverlaySpec, ScreenEdge, TextEdit, Tx, Waker,
};

use super::hud_gesture::{HudAction, HudGestureMachine, HudMode, InkState, InputPhase, SettledJob};
pub(crate) use super::hud_gesture::{TapDisposition, TapEvent};
use super::hud_insets::{self, ScreenInsets};
use super::hud_view;
use crate::audio::CaptureInstant;
use crate::rune_ui::Ui;
use crate::slippy::{self, ActiveTaskStatusItem, Detail, Error, FileKey, Snapshot, Task};

pub(super) const COMPOSER: &str = "slippy-hud-composer";
pub(super) const BG_ACTIVITY_ROTATE_INTERVAL: Duration = Duration::from_millis(3500);
static OVERLAY: OnceLock<OverlayHandle<SlippyHud>> = OnceLock::new();
static GESTURE: LazyLock<Mutex<HudGestureMachine>> =
    LazyLock::new(|| Mutex::new(HudGestureMachine::new()));

thread_local! {
    static DEADLINE: RefCell<Option<(CaptureInstant, Retained<NSTimer>)>> = const { RefCell::new(None) };
}

fn gesture<T>(f: impl FnOnce(&mut HudGestureMachine) -> T) -> T {
    let mut machine = GESTURE.lock().unwrap();
    machine.buttons = input::buttons();
    let result = f(&mut machine);
    input::arm(&machine);
    result
}

#[path = "hud_input.rs"]
mod input;
pub(in crate::rune_ui) use input::set_reauth_available;
pub(crate) use input::{
    close_if_open, interrupt, is_active, observe_command_held, observe_pointer, observing_pointer,
    revoke, shortcut_flags, tap_event, tick,
};
#[path = "hud_capture.rs"]
mod capture;
pub(super) use capture::{Capture, Control, Mark, Shape};
#[path = "hud_resize.rs"]
mod resize;
pub(super) use resize::{SCROLL_MAX_H, grip, handles as resize_handles, place as place_panel};

pub(super) fn install(app: &mut rune::App<Ui>) {
    let overlay = app.overlay(
        OverlaySpec::new("Hex Slippy HUD", (980.0, 760.0), |hud, cx| {
            hud_view::view(hud, cx, |hud| hud)
        })
        .edge(ScreenEdge::Top)
        .margin(0.0)
        .align(Align::Center)
        .inset(0.0)
        .interactive(true)
        .options(OverlayOptions {
            placement: Some(OverlayPlacement::FullScreen),
            display: DisplayTarget::UnderPointer,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::Regions,
            exclude_from_capture: true,
            level: rune::OverlayLevel::AboveOverlays,
            ..Default::default()
        })
        .srgb_blend(true)
        .setup(|hud, waker| hud.waker = Some(waker))
        .on_key(SlippyHud::key)
        .on_focus(SlippyHud::on_focus)
        .poll(|hud, _, tx| hud.refresh(tx))
        .release_gpu_when_hidden(),
        SlippyHud {
            size: resize::PanelSize::restored(),
            ..SlippyHud::default()
        },
    );
    let _ = OVERLAY.set(overlay);
    slippy::watch_hud(|| {
        if let Some(overlay) = OVERLAY.get() {
            overlay.update_if(SlippyHud::refresh);
        }
    });
    hud_insets::on_change(|| {
        if let Some(overlay) = OVERLAY.get() {
            overlay.update_if(SlippyHud::refresh);
        }
    });
    // A take's status change redraws at once instead of on the next poll.
    crate::capture_host::visual::set_hud_waker(std::sync::Arc::new(|| {
        if let Some(overlay) = OVERLAY.get() {
            overlay.update_if(SlippyHud::refresh);
        }
    }));
}

use slippy::Target;
#[path = "hud_keys.rs"]
mod keys;
#[path = "hud_rail.rs"]
pub(super) mod rail;

struct Submission {
    visual: bool,
    text: String,
    response: Receiver<Result<Task, Error>>,
}

#[derive(Default)]
pub(in crate::rune_ui) struct SlippyHud {
    pub(super) mode: HudMode,
    pub(super) capture: Capture,
    pub(super) rail: keys::Rail,
    at_bottom: bool,
    pub(super) chat_hovered: bool,
    pub(super) close_focused: bool,
    pub(super) cmd_held: bool,
    pub(super) snapshot: Snapshot,

    pub(super) decoded: HashMap<FileKey, Image>,
    pub(super) insets: ScreenInsets,
    pub(super) size: resize::PanelSize,
    display_id: Option<u32>,
    session_locals: Vec<String>,
    drafts: HashMap<Target, TextEdit>,
    pending: HashMap<Target, Submission>,
    errors: HashMap<Target, Error>,
    images: Option<ImageCache>,
    waker: Option<Waker>,
    had_keys: bool,
    bg_activity_task_id: Option<String>,
    bg_activity_rotated_at: Option<Instant>,
    pub(super) copied_message: Option<(String, Instant)>,
    pub(super) fixture: bool,
    /// Whether a fixture stands in for the visual capture Lab being on.
    pub(super) fixture_capture: bool,
}

impl SlippyHud {
    fn sync_insets(&mut self, fresh_display: bool) -> bool {
        if self.fixture {
            return false;
        }
        let metrics = if fresh_display {
            let next = hud_insets::display_for_pointer();
            self.display_id = next.map(|m| m.id);
            next
        } else {
            self.display_id
                .and_then(hud_insets::display_by_id)
                .or_else(|| {
                    let next = hud_insets::display_for_pointer();
                    self.display_id = next.map(|m| m.id);
                    next
                })
        };
        let Some(metrics) = metrics else {
            return false;
        };
        let dock = hud_insets::latest_dock_rect();
        let next = ScreenInsets::resolve(metrics.frame, metrics.visible, dock);
        if next == self.insets {
            return false;
        }
        tracing::debug!(
            target: "hex::slippy",
            display_id = metrics.id,
            insets = ?next,
            dock = ?dock,
            "Slippy HUD screen insets updated"
        );
        self.insets = next;
        true
    }

    pub(super) fn set_cmd_held(&mut self, held: bool) -> bool {
        let next = held && self.mode == HudMode::Interactive && (self.fixture || self.had_keys);
        if self.cmd_held == next {
            return false;
        }
        self.cmd_held = next;
        true
    }

    fn present(&mut self, mode: HudMode, tx: &mut Tx) -> bool {
        if self.mode == mode {
            return false;
        }
        let was_hidden = self.mode == HudMode::Hidden;
        self.mode = mode;
        if mode != HudMode::Interactive {
            self.rail.collapse();
        }
        let overlay = OVERLAY.get().filter(|_| !self.fixture);
        if !self.fixture {
            if mode != HudMode::Interactive {
                input::set_focused(false);
            }
            self.cmd_held = mode == HudMode::Interactive && self.had_keys && input::command_held();
        } else if mode != HudMode::Interactive {
            self.cmd_held = false;
        }
        if overlay.is_some() {
            slippy::set_hud_open(mode != HudMode::Hidden);
            hud_insets::set_watching(mode != HudMode::Hidden);
        }
        match mode {
            HudMode::Hidden => {
                self.had_keys = false;
                self.display_id = None;
                self.insets = ScreenInsets::default();
                self.bg_activity_rotated_at = None;
                self.copied_message = None;
                self.blur_draft();
                self.discard_empty_local_target();
                tx.blur();
                if let Some(overlay) = overlay {
                    overlay.hide();
                    overlay.set_display(DisplayTarget::UnderPointer);
                }
            }
            HudMode::Capture => {
                self.had_keys = false;
                self.blur_draft();
                tx.blur();
                if let Some(overlay) = overlay {
                    overlay.release_keys();
                    if let Some(display) = self.capture.display {
                        self.display_id = Some(display.id);
                        overlay.set_display(DisplayTarget::Native(rune::NativeDisplayId::MacOS(
                            display.id,
                        )));
                    }
                    self.sync_insets(false);
                    overlay.show();
                }
                tx.wake_after(Duration::ZERO);
            }
            HudMode::Peeking => {
                self.sync_insets(was_hidden);
                self.refresh(tx);
                if let Some(overlay) = overlay {
                    overlay.show();
                }
            }
            HudMode::Interactive => {
                self.sync_insets(was_hidden);
                self.refresh(tx);
                if let Some(overlay) = overlay {
                    overlay.show();
                    overlay.request_keys();
                }
                tx.focus_when_shown(COMPOSER, false);
            }
        }
        true
    }

    fn on_focus(&mut self, focused: bool, tx: &mut Tx) {
        if self.mode != HudMode::Interactive {
            return;
        }
        if self.capture.phase.live() && !self.fixture {
            gesture(|m| m.composer_focused = focused);
        }
        if focused {
            self.had_keys = true;
            if !self.fixture {
                input::set_focused(true);
                self.cmd_held = input::command_held();
            }
            self.read_after_render();
            tx.focus(COMPOSER, false);
        } else {
            self.had_keys = false;
            if !self.fixture {
                input::set_focused(false);
            }
            self.cmd_held = false;
            self.blur_draft();
            tx.blur();
        }
    }

    fn refresh(&mut self, tx: &mut Tx) -> bool {
        if self.fixture || !input::hud_active() {
            return false;
        }
        let capture_changed = self.poll_capture(tx);
        if self.mode == HudMode::Capture
            || (self.mode == HudMode::Hidden && self.pending.is_empty())
        {
            return capture_changed;
        }
        let mut changed = self.expire_undo(tx) | self.expire_copied(tx) | capture_changed;
        if self.mode != HudMode::Hidden {
            changed |= self.sync_insets(false);
        }
        let completed = self
            .pending
            .iter()
            .filter_map(|(target, pending)| {
                Some((target.clone(), super::result(&pending.response)?))
            })
            .collect::<Vec<_>>();
        for (target, result) in completed {
            let pending = self.pending.remove(&target).unwrap();
            match result {
                Ok(task) => {
                    if pending.visual {
                        self.remove_context();
                    }
                    self.promote_draft(&target, &task.ts);
                }
                Err(error) => {
                    let draft = self.drafts.entry(target.clone()).or_default();
                    let next = if draft.text.is_empty() {
                        pending.text
                    } else {
                        format!("{}\n{}", pending.text, draft.text)
                    };
                    *draft = TextEdit::new(next);
                    self.errors.insert(target, error);
                }
            }
            changed = true;
        }
        let snapshot = slippy::snapshot();
        if snapshot.version != self.snapshot.version {
            let target = self.snapshot.target.clone();
            self.snapshot = snapshot;
            if let Target::Local(id) = &target
                && !matches!(self.snapshot.target, Target::Local(_))
            {
                self.session_locals.retain(|existing| existing != id);
            }
            if self.mode == HudMode::Interactive && self.snapshot.target != target {
                tx.focus(COMPOSER, false);
            }
            self.retarget_capture();
            self.sync_thumbs();
            self.read_after_render();
            changed = true;
        }
        if self.mode == HudMode::Interactive {
            let (rotated, wake_in) = self.sync_bg_activity_at(Instant::now());
            changed |= rotated;
            if let Some(remaining) = wake_in {
                tx.wake_after(remaining);
            }
        } else {
            self.bg_activity_rotated_at = None;
        }
        changed
    }

    fn sync_thumbs(&mut self) {
        let Some(detail) = self.detail() else {
            self.decoded.clear();
            return;
        };
        let ts = detail.task.ts.clone();
        self.decoded.retain(|key, _| {
            key.0 == ts && self.snapshot.thumbs.get(key).is_some_and(Option::is_some)
        });
        let Some(waker) = &self.waker else { return };
        for (key, bytes) in &self.snapshot.thumbs {
            if key.0 == ts
                && let Some(bytes) = bytes
            {
                let cache = self
                    .images
                    .get_or_insert_with(|| ImageCache::new(waker.clone()));
                self.decoded
                    .entry(key.clone())
                    .or_insert_with(|| cache.load(bytes.clone()));
            }
        }
    }

    pub(super) fn selected(&self) -> Option<&Task> {
        let ts = self.snapshot.selection.as_ref()?;
        self.snapshot.tasks.iter().find(|task| &task.ts == ts)
    }

    pub(super) fn detail(&self) -> Option<&Detail> {
        let detail = self.snapshot.detail.as_ref()?.as_ref().ok()?;
        (self.snapshot.selection.as_ref() == Some(&detail.task.ts)).then_some(detail)
    }

    fn promote_draft(&mut self, target: &Target, ts: &str) {
        if let Target::Local(id) = target {
            self.session_locals.retain(|existing| existing != id);
            if let Some(draft) = self.drafts.remove(target) {
                self.drafts.entry(Target::server(ts)).or_insert(draft);
            }
        }
    }

    pub(super) fn draft(&self) -> Option<&TextEdit> {
        self.drafts.get(&self.snapshot.target)
    }
    pub(super) fn draft_mut(&mut self) -> &mut TextEdit {
        self.drafts.entry(self.snapshot.target.clone()).or_default()
    }

    pub(super) fn at_bottom(&mut self, at: bool) {
        self.at_bottom = at;
        if at {
            self.read_after_render();
        }
    }
    fn read_after_render(&self) {
        if self.fixture || !self.had_keys || self.mode != HudMode::Interactive {
            return;
        }
        let Some(detail) = self.detail() else { return };
        let ts = detail.task.ts.clone();
        let generation = self.snapshot.selection_generation;
        let seq = detail.task.seq;
        if !detail.messages.is_empty()
            && self.snapshot.unread.contains(&ts)
            && self.selected().is_some_and(|t| t.seq <= seq)
            && let Some(overlay) = OVERLAY.get()
        {
            overlay.after_presented(move |hud, outcome, _| {
                if outcome.is_presented()
                    && hud.at_bottom
                    && hud.mode == HudMode::Interactive
                    && hud.had_keys
                    && hud.snapshot.selection_generation == generation
                    && hud.snapshot.selection.as_ref() == Some(&ts)
                    && let Ok(handle) = slippy::handle()
                {
                    handle.mark_read(&ts, generation, seq);
                }
            });
        }
    }

    fn blur_draft(&mut self) {
        if let Some(draft) = self.drafts.get_mut(&self.snapshot.target.clone()) {
            draft.focused = false;
        }
    }

    pub(super) fn sending(&self) -> bool {
        self.pending.contains_key(&self.snapshot.target) || self.pending_visual().is_some()
    }

    /// The typed text still on its way, and whether it is a visual note.
    pub(super) fn pending_note(&self) -> Option<(&str, bool)> {
        self.pending
            .get(&self.snapshot.target)
            .map(|pending| (pending.text.as_str(), pending.visual))
    }

    pub(super) fn live_stream(&self) -> Option<&slippy::LiveStream> {
        let ts = self.snapshot.selection.as_ref()?;
        self.snapshot
            .live_stream
            .as_ref()
            .filter(|live| live.ts == *ts)
    }

    pub(super) fn active_background_tasks(&self) -> Vec<ActiveTaskStatusItem> {
        let raw: &[ActiveTaskStatusItem] = if let Some(live) = self.live_stream() {
            &live.active_tasks
        } else if let Some(detail) = self.detail().filter(|d| {
            self.selected()
                .is_none_or(|task| task.seq <= d.task.seq && task.change_seq <= d.task.change_seq)
        }) {
            if !detail.active_tasks.is_empty() || self.snapshot.threads_capable {
                &detail.active_tasks
            } else if detail.task.active_tasks.is_empty() {
                self.selected().map_or(&[], |t| t.active_tasks.as_slice())
            } else {
                &detail.task.active_tasks
            }
        } else {
            self.selected().map_or(&[], |t| t.active_tasks.as_slice())
        };

        let mut deduped: Vec<ActiveTaskStatusItem> = Vec::with_capacity(raw.len());
        for item in raw {
            if item.task_id.trim().is_empty() || item.label.trim().is_empty() {
                continue;
            }
            if let Some(existing) = deduped
                .iter_mut()
                .find(|entry| entry.task_id == item.task_id)
            {
                let item_running = is_running_status(&item.status);
                let existing_running = is_running_status(&existing.status);
                let replace = (item_running && !existing_running)
                    || (item_running == existing_running && item.updated_at >= existing.updated_at);
                if replace {
                    *existing = item.clone();
                }
            } else {
                deduped.push(item.clone());
            }
        }
        deduped.sort_by_key(|item| !is_running_status(&item.status));
        deduped
    }

    pub(super) fn current_bg_activity(&self) -> Option<(ActiveTaskStatusItem, usize, usize)> {
        let tasks = self.active_background_tasks();
        let total = tasks.len();
        if total == 0 {
            return None;
        }
        let idx = self
            .bg_activity_task_id
            .as_deref()
            .and_then(|id| tasks.iter().position(|task| task.task_id == id))
            .unwrap_or(0);
        Some((tasks[idx].clone(), idx, total))
    }

    pub(super) fn sync_bg_activity_at(&mut self, now: Instant) -> (bool, Option<Duration>) {
        let tasks = self.active_background_tasks();
        if tasks.is_empty() {
            let changed = self.bg_activity_task_id.take().is_some()
                | self.bg_activity_rotated_at.take().is_some();
            return (changed, None);
        }
        if tasks.len() == 1 {
            let only_id = tasks[0].task_id.clone();
            let changed = self.bg_activity_task_id.as_deref() != Some(only_id.as_str());
            self.bg_activity_task_id = Some(only_id);
            self.bg_activity_rotated_at = None;
            return (changed, None);
        }

        let current_idx = self
            .bg_activity_task_id
            .as_deref()
            .and_then(|id| tasks.iter().position(|task| task.task_id == id));
        match current_idx {
            None => {
                self.bg_activity_task_id = Some(tasks[0].task_id.clone());
                self.bg_activity_rotated_at = Some(now);
                (true, Some(BG_ACTIVITY_ROTATE_INTERVAL))
            }
            Some(idx) => match self.bg_activity_rotated_at {
                None => {
                    self.bg_activity_rotated_at = Some(now);
                    (false, Some(BG_ACTIVITY_ROTATE_INTERVAL))
                }
                Some(rotated_at) => {
                    let elapsed = now.saturating_duration_since(rotated_at);
                    if elapsed >= BG_ACTIVITY_ROTATE_INTERVAL {
                        let next_idx = (idx + 1) % tasks.len();
                        self.bg_activity_task_id = Some(tasks[next_idx].task_id.clone());
                        self.bg_activity_rotated_at = Some(now);
                        (true, Some(BG_ACTIVITY_ROTATE_INTERVAL))
                    } else {
                        (false, Some(BG_ACTIVITY_ROTATE_INTERVAL - elapsed))
                    }
                }
            },
        }
    }

    pub(super) fn error(&self) -> Option<Error> {
        self.errors.get(&self.snapshot.target).copied()
    }

    pub(super) fn can_send(&self) -> bool {
        !self.sending()
            && self
                .draft()
                .is_some_and(|draft| !draft.text.trim().is_empty())
    }

    pub(super) fn send(&mut self, tx: &mut Tx) {
        if self.mode != HudMode::Interactive || !self.can_send() {
            return;
        }
        // A typed message replaces a walkthrough started from the chat.
        if self.capture.phase.live() {
            self.discard_walkthrough(tx);
        }
        if self.fixture || !is_active() {
            return;
        }
        let target = self.snapshot.target.clone();
        let text = self.draft().unwrap().text.trim().to_owned();
        self.errors.remove(&target);
        let visual = self.staged_visible();
        let response = if visual {
            self.capture.target = target.clone();
            self.capture.submit_note(&text, target.destination())
        } else {
            slippy::handle().and_then(|handle| handle.send_to(target.clone(), text.clone(), None))
        };
        match response {
            Ok(response) => {
                self.drafts.remove(&target);
                self.pending.insert(
                    target,
                    Submission {
                        visual,
                        text,
                        response,
                    },
                );
            }
            Err(error) => {
                self.errors.insert(target, error);
            }
        }
        tx.focus(COMPOSER, false);
    }

    pub(super) fn open(&mut self, tx: &mut Tx) {
        if self.fixture || is_active() {
            if !self.fixture {
                gesture(HudGestureMachine::promote);
            }
            self.present(HudMode::Interactive, tx);
        }
    }

    pub(super) fn close(&mut self, tx: &mut Tx) {
        if self.capture.phase.live() {
            let chat = self.mode == HudMode::Interactive;
            self.control(Control::Cancel, tx);
            if !chat || self.capture.phase.live() {
                return;
            }
        }
        let mode = if self.fixture {
            HudMode::Hidden
        } else {
            gesture(|m| {
                m.hide();
                m.mode()
            })
        };
        self.present(mode, tx);
    }

    fn prepare_capture_target(&mut self, tx: &mut Tx) {
        if !self.fixture {
            self.snapshot = slippy::snapshot();
        }
        if self.mode != HudMode::Interactive && self.snapshot.threads_capable {
            self.new_chat(tx);
        }
        self.rail.collapse();
    }

    fn retarget_capture(&mut self) {
        if self.capture.phase.live() || self.capture.job == SettledJob::Paused {
            self.capture.target = self.snapshot.target.clone();
            if let Some(handle) = &self.capture.handle {
                handle.retarget(self.capture.target.destination());
            }
        }
    }

    pub(super) fn staged_visible(&self) -> bool {
        self.capture.staged.is_some()
            && (!self.errors.contains_key(&self.capture.target)
                || self.snapshot.target == self.capture.target)
            && !self
                .pending
                .iter()
                .any(|(t, p)| p.visual && *t != self.snapshot.target)
    }
}

fn is_running_status(status: &str) -> bool {
    status.eq_ignore_ascii_case("running")
}

pub(in crate::rune_ui) fn fixture_view(ui: &Ui, cx: &mut Cx<Ui>) -> Option<rune::El> {
    Some(hud_view::view(ui.slippy_hud_preview.as_ref()?, cx, |ui| {
        ui.slippy_hud_preview.as_mut().unwrap()
    }))
}

pub(in crate::rune_ui) fn fixture(peek: bool) -> SlippyHud {
    use crate::slippy::{Message, Origin, Role, Status};

    let now = hud_view::FIXTURE_NOW;
    let tasks = [
        ("Draft the launch brief", Status::Waiting, 2),
        ("Review onboarding notes", Status::Running, 6),
        ("Compare pricing pages", Status::Done, 21),
        ("Summarize customer calls", Status::Done, 45),
        ("Export the research list", Status::Failed, 75),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (title, status, minutes))| Task {
        change_seq: 0,
        meta_version: 0,
        archived: false,
        attention_seq: None,
        latest_assistant_seq: None,
        title_source: None,
        ts: format!("9900000000.{:06}", index + 1),
        origin: Origin::Dictation,
        title: title.into(),
        status,
        seq: 1,
        created_at: now - 3_600_000,
        updated_at: now - minutes * 60_000,
        active_tasks: Vec::new(),
    })
    .collect::<Vec<_>>();
    let thread = tasks[0].clone();
    let messages = [
        (Role::User, "Draft a short launch brief from the customer notes. Include what ships and who it helps."),
        (Role::Assistant, "I have the outline. Should I include the rollout dates or leave timing for the announcement?"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (role, text))| Message {
        seq:None,
        ts: format!("1800000001.{index:06}"),
        role,
        text: text.into(),
        files: Vec::new(),
    })
    .collect();
    SlippyHud {
        mode: if peek {
            HudMode::Peeking
        } else {
            HudMode::Interactive
        },
        snapshot: Snapshot {
            selection: Some(thread.ts.clone()),
            detail: Some(Ok(Detail {
                task: thread,
                messages,
                active_tasks: Vec::new(),
            })),
            unread: [tasks[1].ts.clone(), tasks[2].ts.clone()].into(),
            tasks,
            ..Snapshot::default()
        },
        fixture: true,
        ..SlippyHud::default()
    }
}

pub(in crate::rune_ui) fn rail_fixture(scene: &str) -> SlippyHud {
    let mut hud = fixture(false);
    hud.snapshot.threads_capable = true;
    hud.rail.open = true;
    hud.snapshot.tasks.last_mut().unwrap().archived = true;
    if scene == "slippy-hud-rail-flipped" {
        hud.fixture_left();
    }
    if scene == "slippy-hud-new" {
        hud.snapshot.selection = None;
        hud.snapshot.target = Target::Local("draft".into());
        hud.snapshot.detail = None;
    }
    hud
}

pub(in crate::rune_ui) use capture::capture_fixture;

#[cfg(test)]
#[path = "hud_tests.rs"]
mod tests;
