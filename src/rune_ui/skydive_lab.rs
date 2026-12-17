//! Labs › Skydive Lab (`labs.skydive_lab`, `Audience::Dev`, macOS):
//! local simulated, browser, and observe-only Mac Watch computer-use console
//! backed strictly by the loopback `slippy-durable` Skydive Lab server.
//! Explicit interrupts only (Esc or voice stop); never moves the OS cursor or
//! injects OS input. Developer copy stays English.

mod panels;
mod presets;

use std::sync::Arc;

use rune::{El, SurfaceFit, Tx, Waker, col, el, row, text};

use super::controls::{ButtonKind, Choice, METRICS, Paint, button_enabled, segmented, select};
use super::lists::{Tone, status_pill};
use super::platform::PlatformRequest;
#[cfg(test)]
use super::skydive_lab_fixture::overlay_matches;
use super::skydive_lab_fixture::{fixture_preview_image, fixture_snapshot};
use super::{Menu, Ui};
use crate::slippy::skydive_frames::FrameStream;
use crate::slippy::skydive_lab::{self, BackgroundWorker, Command, SkydiveLabSnapshot};
#[cfg(test)]
use crate::slippy::skydive_lab::{OverlayBox, SimElement};
use crate::slippy::skydive_voice::{self, VoicePhase};
use panels::{connection_banner, hairline, is_halted, safety_banner};
use presets::{
    MODES, RESOLUTIONS, SIM_SCENARIOS, STRATEGIES, default_workflow_for_mode, normalize_mode,
    visible_modes, workflow_title, workflows_for_mode,
};

const RUNNING_POLL_INTERVAL_SECS: f64 = 0.3;
const IDLE_POLL_INTERVAL_SECS: f64 = 1.5;

pub(super) struct SkydiveLabPane {
    worker: Option<BackgroundWorker>,
    frame_stream: Option<FrameStream>,
    live_pixels: Option<rune::Pixels>,
    live_frame_seq: u64,
    waker: Option<Waker>,
    images: Option<rune::ImageCache>,
    frame_image: Option<rune::Image>,
    frame_key: Option<(u64, usize)>,
    pub(super) snapshot: SkydiveLabSnapshot,
    selected_mode: String,
    selected_scenario: String,
    selected_strategy: String,
    selected_resolution: String,
    voice_steering: bool,
    live_voice: bool,
    voice_phase: VoicePhase,
    voice_error: Option<String>,
    fullscreen: bool,
    busy: bool,
    last_revision: u64,
    last_poll_clock: f64,
    error: Option<String>,
    fixture_mode: bool,
}

impl Default for SkydiveLabPane {
    fn default() -> Self {
        Self {
            worker: None,
            frame_stream: None,
            live_pixels: None,
            live_frame_seq: 0,
            waker: None,
            images: None,
            frame_image: None,
            frame_key: None,
            snapshot: SkydiveLabSnapshot {
                mode: MODES[0].0.to_owned(),
                scenario_id: SIM_SCENARIOS[0].0.to_owned(),
                scenario_title: SIM_SCENARIOS[0].1.to_owned(),
                strategy: STRATEGIES[3].0.to_owned(),
                resolution: RESOLUTIONS[2].to_owned(),
                status: "idle".to_owned(),
                ..Default::default()
            },
            selected_mode: MODES[0].0.to_owned(),
            selected_scenario: SIM_SCENARIOS[0].0.to_owned(),
            selected_strategy: STRATEGIES[3].0.to_owned(),
            selected_resolution: RESOLUTIONS[2].to_owned(),
            voice_steering: false,
            live_voice: false,
            voice_phase: VoicePhase::Off,
            voice_error: None,
            fullscreen: false,
            busy: false,
            last_revision: 0,
            last_poll_clock: -IDLE_POLL_INTERVAL_SECS,
            error: None,
            fixture_mode: false,
        }
    }
}

impl SkydiveLabPane {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        self.images = Some(rune::ImageCache::new(waker.clone()));
        self.waker = Some(waker);
    }

    pub(super) fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    pub(super) fn on_leave(&mut self) {
        self.disarm_and_stop();
    }

    pub(super) fn on_hide(&mut self) {
        self.disarm_and_stop();
    }

    fn disarm_and_stop(&mut self) {
        self.voice_steering = false;
        self.live_voice = false;
        self.voice_phase = VoicePhase::Off;
        self.voice_error = None;
        self.fullscreen = false;
        skydive_voice::stop();
        skydive_lab::set_voice_capture_active(false);
        self.frame_stream = None;
        self.worker = None;
        self.busy = false;
    }

    fn ensure_worker(&mut self) {
        if self.fixture_mode || self.worker.is_some() {
            return;
        }
        let wake: Option<Arc<dyn Fn() + Send + Sync>> = self.waker.clone().map(|waker| {
            let f: Arc<dyn Fn() + Send + Sync> = Arc::new(move || waker());
            f
        });
        let worker = BackgroundWorker::start(wake.clone());
        worker.dispatch(Command::Refresh);
        if let Ok(origin) = skydive_lab::configured_origin() {
            self.frame_stream = Some(FrameStream::start(origin, wake));
        }
        self.voice_steering = true;
        skydive_lab::set_voice_capture_active(true);
        self.busy = true;
        self.last_revision = 0;
        self.worker = Some(worker);
    }

    pub(super) fn dispatch(&mut self, command: Command) {
        if self.fixture_mode {
            self.apply_fixture_command(command);
            return;
        }
        self.ensure_worker();
        if let Some(worker) = &self.worker {
            self.busy = true;
            worker.dispatch(command);
        }
    }

    fn apply_fixture_command(&mut self, command: Command) {
        match command {
            Command::Step => {
                self.snapshot.step_count += 1;
                self.snapshot.frame_gen += 1;
                self.snapshot.status = "sensing".to_owned();
            }
            Command::Run { .. } => {
                self.snapshot.running = true;
                self.snapshot.status = "running".to_owned();
            }
            Command::Pause => {
                self.snapshot.running = false;
                self.snapshot.status = "idle".to_owned();
            }
            Command::SetMode {
                mode,
                workflow_id,
                goal,
            } => {
                let normalized = normalize_mode(&mode).to_owned();
                self.selected_mode = normalized.clone();
                self.snapshot.mode = normalized.clone();
                self.snapshot.read_only = normalized == "macos-watch";
                self.snapshot.running = false;
                self.snapshot.status = "idle".to_owned();
                self.snapshot.pending_confirm = None;
                let fallback = default_workflow_for_mode(&self.snapshot.workflows, &normalized);
                let wf_id = workflow_id
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| fallback.id.clone());
                self.selected_scenario = wf_id.clone();
                self.snapshot.scenario_id = wf_id.clone();
                self.snapshot.scenario_title =
                    workflow_title(&self.snapshot.workflows, &wf_id, &normalized, "");
                self.snapshot.goal = goal.filter(|g| !g.is_empty()).unwrap_or(fallback.goal);
            }
            Command::SetGoal { goal } => {
                self.snapshot.goal = goal;
            }
            Command::Reset {
                scenario_id,
                strategy,
                resolution,
            } => {
                self.snapshot.scenario_id = scenario_id.clone();
                self.snapshot.scenario_title = workflow_title(
                    &self.snapshot.workflows,
                    &scenario_id,
                    &self.selected_mode,
                    "",
                );
                self.snapshot.strategy = strategy;
                self.snapshot.resolution = resolution;
                self.snapshot.status = "idle".to_owned();
                self.snapshot.running = false;
                self.snapshot.step_count = 0;
                self.snapshot.goal_met = false;
                self.snapshot.pending_confirm = None;
                self.snapshot.action_trace.clear();
            }
            Command::Takeover { .. } => {
                self.snapshot.running = false;
                self.snapshot.status = "halted".to_owned();
                self.snapshot.preemption_epoch += 1;
            }
            Command::Resume => self.snapshot.status = "idle".to_owned(),
            Command::Confirm { approved, .. } => {
                self.snapshot.pending_confirm = None;
                self.snapshot.status = if approved { "sensing" } else { "halted" }.to_owned();
            }
            Command::SendVoice { text, .. } => {
                self.snapshot.live_transcript = text;
                self.snapshot.speech_epoch += 1;
                self.snapshot.preemption_epoch += 1;
            }
            Command::SetConfig {
                strategy,
                resolution,
            } => {
                self.snapshot.strategy = strategy;
                self.snapshot.resolution = resolution;
            }
            Command::Refresh | Command::Shutdown => {}
        }
    }

    pub(super) fn needs_fast_tick(&self) -> bool {
        self.live_voice || self.snapshot.running || self.busy
    }

    fn apply_snapshot(&mut self, snapshot: SkydiveLabSnapshot) {
        let mode = snapshot.effective_mode().to_owned();
        self.selected_mode = mode.clone();
        let mode_workflows = workflows_for_mode(&snapshot.workflows, &mode);
        if !snapshot.scenario_id.is_empty()
            && mode_workflows
                .iter()
                .any(|wf| wf.id == snapshot.scenario_id)
        {
            self.selected_scenario = snapshot.scenario_id.clone();
        } else if !snapshot.goal.is_empty()
            && let Some(matched) = mode_workflows.iter().find(|wf| wf.goal == snapshot.goal)
        {
            self.selected_scenario = matched.id.clone();
        } else if !snapshot.scenario_id.is_empty() {
            self.selected_scenario = snapshot.scenario_id.clone();
        }
        if !snapshot.strategy.is_empty() {
            self.selected_strategy = snapshot.strategy.clone();
        }
        if !snapshot.resolution.is_empty() {
            self.selected_resolution = snapshot.resolution.clone();
        }
        self.snapshot = snapshot;
        self.sync_frame_image();
    }

    fn sync_from_worker(&mut self) -> bool {
        let mut changed = false;
        if let Some(frame) = self
            .frame_stream
            .as_ref()
            .and_then(|stream| stream.take_newer(self.live_frame_seq))
        {
            self.live_frame_seq = frame.seq;
            self.live_pixels = Some(rune::Pixels::from_rgba(
                frame.width,
                frame.height,
                frame.rgba,
            ));
            changed = true;
        }
        let Some(worker) = &self.worker else {
            return changed;
        };
        if worker.revision() == self.last_revision {
            return changed;
        }
        let update = worker.latest();
        self.last_revision = update.revision;
        self.busy = update.busy;
        self.error = update.error;
        if let Some(snapshot) = update.snapshot {
            self.apply_snapshot(snapshot);
        }
        true
    }

    fn sync_frame_image(&mut self) {
        if self.live_pixels.is_some() {
            return;
        }
        let Some(b64) = self.snapshot.frame_png_base64.as_deref() else {
            return;
        };
        let key = (self.snapshot.frame_gen, b64.len());
        if self.frame_key == Some(key) {
            return;
        }
        let Some(bytes) = skydive_lab::decode_base64(b64) else {
            return;
        };
        let cache = self
            .images
            .get_or_insert_with(|| rune::ImageCache::new(Arc::new(|| {})));
        self.frame_image = Some(cache.load(bytes));
        self.frame_key = Some(key);
    }

    /// Deterministic fixture for `--snap --scene mac-skydive-lab` and UI tests.
    pub(super) fn fixture() -> Self {
        let (cache, preview) = fixture_preview_image();
        let snapshot = fixture_snapshot();
        Self {
            worker: None,
            frame_stream: None,
            live_pixels: None,
            live_frame_seq: 0,
            waker: None,
            images: Some(cache),
            frame_image: Some(preview),
            frame_key: Some((14, 0)),
            selected_mode: snapshot.effective_mode().to_owned(),
            selected_scenario: snapshot.scenario_id.clone(),
            selected_strategy: snapshot.strategy.clone(),
            selected_resolution: snapshot.resolution.clone(),
            snapshot,
            voice_steering: true,
            live_voice: false,
            voice_phase: VoicePhase::Off,
            voice_error: None,
            fullscreen: false,
            busy: false,
            last_revision: 0,
            last_poll_clock: 0.0,
            error: None,
            fixture_mode: true,
        }
    }
}

pub(super) fn refresh_if_live(ui: &mut Ui) {
    if ui.live() && ui.is_on_screen() && crate::labs::skydive_lab_enabled(&ui.settings) {
        ui.skydive_lab.dispatch(Command::Refresh);
    }
}

pub(super) fn needs_fast_tick(ui: &Ui) -> bool {
    ui.pane == super::Pane::SkydiveLab && !ui.labs_open && ui.skydive_lab.needs_fast_tick()
}

pub(super) fn trigger_takeover(ui: &mut Ui, reason: &str) {
    if ui.skydive_lab.live_voice {
        stop_live_voice(ui);
    }
    if reason == "escape_key"
        && ui.skydive_lab.fullscreen
        && !ui.skydive_lab.snapshot.running
        && !ui.skydive_lab.busy
    {
        ui.skydive_lab.fullscreen = false;
        return;
    }
    ui.skydive_lab.dispatch(Command::Takeover {
        reason: reason.to_owned(),
    });
}

fn start_live_voice(ui: &mut Ui) {
    ui.skydive_lab.ensure_worker();
    ui.skydive_lab.voice_steering = true;
    ui.skydive_lab.live_voice = true;
    ui.skydive_lab.voice_phase = VoicePhase::Listening;
    ui.skydive_lab.voice_error = None;
    skydive_lab::set_voice_capture_active(true);
    ui.ask(PlatformRequest::SkydiveVoice(true));
}

fn stop_live_voice(ui: &mut Ui) {
    ui.skydive_lab.live_voice = false;
    ui.skydive_lab.voice_phase = VoicePhase::Off;
    ui.skydive_lab.voice_error = None;
    skydive_voice::stop();
    ui.ask(PlatformRequest::SkydiveVoice(false));
}

fn toggle_live_voice(ui: &mut Ui) {
    if ui.skydive_lab.live_voice {
        stop_live_voice(ui);
    } else {
        start_live_voice(ui);
    }
}

fn poll_interval_secs(running: bool) -> f64 {
    if running {
        RUNNING_POLL_INTERVAL_SECS
    } else {
        IDLE_POLL_INTERVAL_SECS
    }
}

pub(super) fn poll(ui: &mut Ui, clock: f64, on_screen: bool) -> bool {
    let enabled = crate::labs::skydive_lab_enabled(&ui.settings);
    let active_view = enabled && on_screen && ui.pane == super::Pane::SkydiveLab && !ui.labs_open;
    if !active_view {
        if !ui.skydive_lab.fixture_mode {
            if ui.skydive_lab.live_voice {
                stop_live_voice(ui);
            }
            ui.skydive_lab.on_hide();
        }
        return false;
    }
    if ui.skydive_lab.fixture_mode || !ui.live() {
        return false;
    }
    ui.skydive_lab.ensure_worker();
    let mut changed = ui.skydive_lab.sync_from_worker();

    let voice = skydive_voice::status();
    if voice.active {
        if ui.skydive_lab.voice_phase != voice.phase {
            ui.skydive_lab.voice_phase = voice.phase;
            changed = true;
        }
        if ui.skydive_lab.voice_error != voice.error {
            ui.skydive_lab.voice_error = voice.error;
            changed = true;
        }
    } else if !ui.skydive_lab.live_voice && ui.skydive_lab.voice_phase != VoicePhase::Off {
        ui.skydive_lab.voice_phase = VoicePhase::Off;
        ui.skydive_lab.voice_error = None;
        changed = true;
    }

    let interval = poll_interval_secs(ui.skydive_lab.snapshot.running);
    if !ui.skydive_lab.busy
        && clock >= ui.skydive_lab.last_poll_clock + interval
        && let Some(worker) = &ui.skydive_lab.worker
    {
        ui.skydive_lab.last_poll_clock = clock;
        worker.dispatch(Command::Refresh);
    }
    changed
}

pub(super) fn mode_switch(ui: &Ui, p: Paint) -> El {
    let lab = &ui.skydive_lab;
    let active_mode = normalize_mode(&lab.selected_mode);
    let modes = visible_modes(&lab.snapshot.available_modes, active_mode);
    let mode_labels: Vec<&str> = modes.iter().map(|&(_, label)| label).collect();
    let mode_slugs: Vec<&'static str> = modes.iter().map(|&(slug, _)| slug).collect();
    let selected_idx = modes
        .iter()
        .position(|&(slug, _)| slug == active_mode)
        .unwrap_or(0);
    segmented(
        p,
        "skydive-mode",
        &mode_labels,
        selected_idx,
        move |ui: &mut Ui, index: usize| {
            let Some(&slug) = mode_slugs.get(index) else {
                return;
            };
            let mode = slug.to_owned();
            let wf = default_workflow_for_mode(&ui.skydive_lab.snapshot.workflows, &mode);
            ui.skydive_lab.selected_mode = mode.clone();
            ui.skydive_lab.selected_scenario = wf.id.clone();
            let goal = (!wf.goal.is_empty()).then_some(wf.goal);
            ui.skydive_lab.dispatch(Command::SetMode {
                mode,
                workflow_id: Some(wf.id),
                goal,
            });
        },
    )
}

fn site_picker(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let lab = &ui.skydive_lab;
    let active_mode = normalize_mode(&lab.selected_mode);
    let workflows = workflows_for_mode(&lab.snapshot.workflows, active_mode);
    let choices: Vec<Choice> = workflows
        .iter()
        .map(|wf| {
            let chosen_id = wf.id.clone();
            let chosen_goal = wf.goal.clone();
            let chosen_mode = active_mode.to_owned();
            Choice {
                label: if wf.title.is_empty() {
                    wf.id.clone()
                } else {
                    wf.title.clone()
                },
                detail: None,
                selected: lab.selected_scenario == wf.id,
                choose: Box::new(move |ui: &mut Ui| {
                    ui.open = None;
                    ui.skydive_lab.selected_scenario = chosen_id.clone();
                    if chosen_mode == "sim" {
                        let strategy = ui.skydive_lab.selected_strategy.clone();
                        let resolution = ui.skydive_lab.selected_resolution.clone();
                        ui.skydive_lab.dispatch(Command::Reset {
                            scenario_id: chosen_id.clone(),
                            strategy,
                            resolution,
                        });
                    } else {
                        let goal = (!chosen_goal.is_empty()).then(|| chosen_goal.clone());
                        ui.skydive_lab.dispatch(Command::SetMode {
                            mode: chosen_mode.clone(),
                            workflow_id: Some(chosen_id.clone()),
                            goal,
                        });
                    }
                }),
            }
        })
        .collect();
    let current = lab
        .snapshot
        .browser_url
        .as_deref()
        .filter(|u| !u.is_empty() && active_mode == "browser")
        .map(short_host)
        .unwrap_or_else(|| {
            workflow_title(
                &lab.snapshot.workflows,
                &lab.selected_scenario,
                active_mode,
                &lab.snapshot.scenario_title,
            )
        });
    select(
        p,
        "skydive-scenario",
        "Site",
        &current,
        ui.open == Some(Menu::Pick("skydive-scenario")),
        choices,
        |ui: &mut Ui| toggle_pick(ui, "skydive-scenario"),
        layer,
    )
}

fn talk_button(ui: &Ui, p: Paint) -> El {
    let live = ui.skydive_lab.live_voice;
    let label = if !live {
        "Talk"
    } else {
        match ui.skydive_lab.voice_phase {
            VoicePhase::Hearing => "Hearing you…",
            VoicePhase::Thinking => "Thinking…",
            VoicePhase::Listening | VoicePhase::Off => "Listening…",
        }
    };
    let kind = if live {
        ButtonKind::Danger
    } else {
        ButtonKind::Primary
    };
    button_enabled(
        p,
        "skydive-talk",
        label,
        kind,
        true,
        |ui: &mut Ui, _: &mut Tx| toggle_live_voice(ui),
    )
}

pub(super) fn pane(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> (Vec<El>, El) {
    let lab = &ui.skydive_lab;
    let snap = &lab.snapshot;
    let halted = is_halted(&snap.status);

    let mut actions = vec![button_enabled(
        p,
        "skydive-fullscreen",
        "Full screen",
        ButtonKind::Secondary,
        true,
        |ui: &mut Ui, _: &mut Tx| {
            ui.skydive_lab.fullscreen = true;
        },
    )];

    if halted {
        actions.push(button_enabled(
            p,
            "skydive-resume",
            "Resume",
            ButtonKind::Secondary,
            !lab.busy,
            |ui: &mut Ui, _: &mut Tx| ui.skydive_lab.dispatch(Command::Resume),
        ));
    } else if snap.running {
        actions.push(button_enabled(
            p,
            "skydive-takeover",
            "Stop",
            ButtonKind::Danger,
            true,
            |ui: &mut Ui, _: &mut Tx| trigger_takeover(ui, "ui_button"),
        ));
    }
    actions.push(talk_button(ui, p));

    (actions, workspace_body(ui, p, false, Some(layer)))
}

pub(super) fn fullscreen_view(ui: &Ui, p: Paint) -> El {
    let lab = &ui.skydive_lab;
    let snap = &lab.snapshot;
    let halted = is_halted(&snap.status);
    let url_text = snap
        .browser_url
        .as_deref()
        .filter(|u| !u.is_empty())
        .or(snap.active_app.as_deref())
        .unwrap_or("Skydive");

    let mut top_bar = row()
        .key("skydive-fs-bar")
        .px(14.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .fill(p.k.c.bg_base)
        .child(mode_switch(ui, p))
        .child(
            text(url_text)
                .key("skydive-fs-url")
                .font(p.k.ty.mono)
                .color(p.muted())
                .grow(1.0)
                .shrink()
                .truncate(),
        );

    if halted {
        top_bar = top_bar.child(button_enabled(
            p,
            "skydive-fs-resume",
            "Resume",
            ButtonKind::Secondary,
            !lab.busy,
            |ui: &mut Ui, _: &mut Tx| ui.skydive_lab.dispatch(Command::Resume),
        ));
    } else if snap.running {
        top_bar = top_bar.child(button_enabled(
            p,
            "skydive-fs-stop",
            "Stop",
            ButtonKind::Danger,
            true,
            |ui: &mut Ui, _: &mut Tx| trigger_takeover(ui, "ui_button"),
        ));
    }

    top_bar = top_bar.child(talk_button(ui, p)).child(button_enabled(
        p,
        "skydive-fs-exit",
        "Exit full screen",
        ButtonKind::Secondary,
        true,
        |ui: &mut Ui, _: &mut Tx| {
            ui.skydive_lab.fullscreen = false;
        },
    ));

    col()
        .key("skydive-fullscreen-root")
        .grow(1.0)
        .shrink()
        .fill(p.k.c.bg_deep)
        .child(top_bar)
        .child(hairline(p, "skydive-fs-sep"))
        .child(workspace_body(ui, p, true, None))
}

fn workspace_body(ui: &Ui, p: Paint, fullscreen: bool, layer: Option<&mut Vec<El>>) -> El {
    let lab = &ui.skydive_lab;
    let snap = &lab.snapshot;
    let pad = if fullscreen { 8.0 } else { 12.0 };
    let mut root = col()
        .key("skydive-workspace")
        .grow(1.0)
        .shrink()
        .px(pad)
        .pt(if fullscreen { 8.0 } else { 4.0 })
        .pb(pad)
        .gap(8.0);

    if let Some(error) = &lab.error {
        root = root.child(connection_banner(p, error));
    }
    if let Some(confirm) = &snap.pending_confirm {
        root = root.child(safety_banner(p, confirm, lab.busy));
    }

    root.child(hero_viewport(lab, p))
        .child(minimal_footer(ui, p, layer))
}

fn hero_viewport(lab: &SkydiveLabPane, p: Paint) -> El {
    let snap = &lab.snapshot;
    let mut canvas = el()
        .key("skydive-frame-canvas")
        .role("img")
        .label("Skydive live viewport")
        .grow(1.0)
        .shrink()
        .min_h(440.0)
        .radius(p.k.radius.lg)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak)
        .clip_soft(0.0);

    if let Some(pixels) = lab.live_pixels.as_ref() {
        canvas = canvas.pixels_fit(pixels, SurfaceFit::Fit);
    } else if let Some(image) = lab
        .frame_image
        .as_ref()
        .filter(|img| img.is_ready() && img.error().is_none())
    {
        canvas = canvas.pixels_fit(image.pixels(), SurfaceFit::Fit);
    } else {
        let hint = if snap.is_read_only() {
            "Click Talk and ask about what is on your screen"
        } else {
            "Connecting to browser…"
        };
        canvas = canvas.child(
            col()
                .key("skydive-frame-placeholder")
                .grow(1.0)
                .center()
                .gap(6.0)
                .child(text(hint).key("title").font(p.strong()).color(p.muted())),
        );
    }
    canvas
}

fn minimal_footer(ui: &Ui, p: Paint, layer: Option<&mut Vec<El>>) -> El {
    let lab = &ui.skydive_lab;
    let snap = &lab.snapshot;
    let prompt_text = if let Some(err) = lab.voice_error.as_deref() {
        format!("Mic: {err}")
    } else if lab.live_voice && lab.voice_phase == VoicePhase::Hearing {
        "Hearing you live…".to_owned()
    } else if lab.live_voice && lab.voice_phase == VoicePhase::Thinking {
        "Transcribing…".to_owned()
    } else if !snap.live_transcript.is_empty() {
        format!("\"{}\"", snap.live_transcript)
    } else if lab.live_voice {
        "Listening live… just talk".to_owned()
    } else {
        "Click Talk and just speak".to_owned()
    };

    let last_step = snap.action_trace.last().map(|item| {
        let target = if !item.target_label.is_empty() {
            item.target_label.as_str()
        } else {
            item.action_kind.as_str()
        };
        format!("{} · {:.0} ms", target, item.decision_ms)
    });

    let (badge_label, badge_tone) = if lab.live_voice {
        match lab.voice_phase {
            VoicePhase::Hearing => ("Hearing", Tone::Danger),
            VoicePhase::Thinking => ("Thinking", Tone::Warning),
            VoicePhase::Listening | VoicePhase::Off => ("Listening", Tone::Danger),
        }
    } else if snap.is_read_only() {
        ("Observe only", Tone::Warning)
    } else {
        status_badge(snap)
    };

    let mut bar = row()
        .key("skydive-footer")
        .px(METRICS.row_px)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .radius(p.k.radius.md)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak);

    if let Some(layer) = layer {
        bar = bar.child(site_picker(ui, p, layer));
    }

    bar = bar.child(
        text(prompt_text)
            .key("skydive-footer-prompt")
            .font(p.description())
            .color(p.text())
            .grow(1.0)
            .shrink()
            .truncate(),
    );

    if let Some(step_summary) = last_step {
        bar = bar.child(
            text(step_summary)
                .key("skydive-footer-step")
                .font(p.tabular(p.meta()))
                .color(p.muted())
                .truncate(),
        );
    }

    bar.child(status_pill(
        p,
        "skydive-status-pill",
        badge_label,
        badge_tone,
    ))
}

fn short_host(url: &str) -> String {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = stripped.split('/').next().unwrap_or(stripped);
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

fn toggle_pick(ui: &mut Ui, key: &'static str) {
    ui.open = if ui.open == Some(Menu::Pick(key)) {
        None
    } else {
        Some(Menu::Pick(key))
    };
}

/// Matches the overlay target across ALL `elements` before limiting to `max`
/// rows, guaranteeing every matched target element (even at index >= `max`)
/// stays visible in original order.
#[cfg(test)]
fn select_visible_elements(
    elements: &[SimElement],
    overlay: Option<OverlayBox>,
    res: (f64, f64),
    max: usize,
) -> Vec<(usize, &SimElement, bool)> {
    let tagged: Vec<(usize, &SimElement, bool)> = elements
        .iter()
        .enumerate()
        .map(|(idx, el)| {
            let box_match = el
                .bounds
                .zip(overlay)
                .is_some_and(|(bounds, ov)| overlay_matches(bounds.to_overlay_box(), ov, res));
            (idx, el, el.focused || box_match)
        })
        .collect();
    if tagged.len() <= max {
        return tagged;
    }
    let mut picked = vec![false; tagged.len()];
    let mut count = 0usize;
    for (i, &(_, _, targeted)) in tagged.iter().enumerate() {
        if targeted && count < max {
            picked[i] = true;
            count += 1;
        }
    }
    for slot in &mut picked {
        if count >= max {
            break;
        }
        if !*slot {
            *slot = true;
            count += 1;
        }
    }
    tagged
        .into_iter()
        .enumerate()
        .filter_map(|(i, item)| picked[i].then_some(item))
        .collect()
}

fn status_badge(snap: &SkydiveLabSnapshot) -> (&'static str, Tone) {
    match snap.status.as_str() {
        "halted" | "paused" | "preempted" => ("Halted", Tone::Danger),
        "awaiting_confirm" => ("Awaiting confirm", Tone::Warning),
        "error" => ("Error", Tone::Danger),
        _ if snap.running => ("Running", Tone::Success),
        _ if snap.goal_met => ("Goal met", Tone::Success),
        "idle" => ("Ready", Tone::Accent),
        "sensing" | "running" => ("Sensing", Tone::Success),
        _ => ("Ready", Tone::Accent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slippy::skydive_lab::{ActionTraceItem, ElementBounds, WorkflowOption};

    #[test]
    fn skydive_lab_pane_is_hidden_by_default_and_shown_when_dev_lab_is_on() {
        let off = super::super::scenes::mac_fixture();
        assert!(!super::super::Pane::SkydiveLab.shown(&off));

        let mut on = super::super::scenes::mac_fixture();
        on.settings.labs.skydive_lab = true;
        assert_eq!(
            super::super::Pane::SkydiveLab.shown(&on),
            crate::dev_build::is_dev_build()
        );
    }

    #[test]
    fn skydive_lab_fixture_renders_canonical_state_and_statuses() {
        let mut ui = super::super::scenes::mac_fixture();
        ui.settings.labs.skydive_lab = true;
        ui.pane = super::super::Pane::SkydiveLab;
        ui.skydive_lab = SkydiveLabPane::fixture();

        assert_eq!(ui.skydive_lab.snapshot.mode, "sim");
        assert_eq!(
            ui.skydive_lab.snapshot.scenario_id,
            "irreversible-delete-gate"
        );
        assert_eq!(ui.skydive_lab.snapshot.strategy, "hybrid-planner");
        assert_eq!(ui.skydive_lab.snapshot.resolution, "960x600");
        assert_eq!(ui.skydive_lab.snapshot.action_trace.len(), 4);
        assert_eq!(status_badge(&ui.skydive_lab.snapshot).0, "Awaiting confirm");

        let p = Paint::window(true, 2.0);
        let mut layer = Vec::new();
        let (actions, _body) = pane(&ui, p, &mut layer);
        assert_eq!(actions.len(), 2);

        for (raw, label, with_goal_met) in [
            ("idle", "Ready", "Goal met"),
            ("sensing", "Sensing", "Goal met"),
            ("awaiting_confirm", "Awaiting confirm", "Awaiting confirm"),
            ("halted", "Halted", "Halted"),
        ] {
            let mut s = SkydiveLabSnapshot {
                status: raw.into(),
                ..Default::default()
            };
            assert_eq!(status_badge(&s).0, label);
            s.goal_met = true;
            assert_eq!(status_badge(&s).0, with_goal_met);
        }

        let running_snap = SkydiveLabSnapshot {
            running: true,
            status: "running".into(),
            ..Default::default()
        };
        assert_eq!(status_badge(&running_snap).0, "Running");
    }

    #[test]
    fn mode_workflows_fall_back_when_offline_and_prefer_server_list_when_present() {
        assert_eq!(workflows_for_mode(&[], "sim").len(), 10);
        assert_eq!(workflows_for_mode(&[], "browser").len(), 7);
        assert_eq!(workflows_for_mode(&[], "macos-watch").len(), 6);

        let server_workflows = vec![WorkflowOption {
            id: "custom-browser-wf".into(),
            title: "Custom Browser Flow".into(),
            goal: "Run custom flow".into(),
            mode: "browser".into(),
        }];
        let browser = workflows_for_mode(&server_workflows, "browser");
        assert_eq!(browser.len(), 1);
        assert_eq!(browser[0].id, "custom-browser-wf");
        // Other modes still fall back cleanly to their canonical presets.
        assert_eq!(workflows_for_mode(&server_workflows, "sim").len(), 10);
        assert_eq!(
            workflows_for_mode(&server_workflows, "macos-watch").len(),
            6
        );
    }

    #[test]
    fn fixture_commands_update_play_pause_mode_and_read_only_watch() {
        let mut lab = SkydiveLabPane::fixture();
        lab.dispatch(Command::Run { max_steps: 15 });
        assert!(lab.snapshot.running);
        assert_eq!(poll_interval_secs(lab.snapshot.running), 0.3);

        lab.dispatch(Command::Pause);
        assert!(!lab.snapshot.running);
        assert_eq!(poll_interval_secs(lab.snapshot.running), 1.5);

        lab.dispatch(Command::SetMode {
            mode: "macos-watch".into(),
            workflow_id: Some("mac-watch-excel-sheet-edit".into()),
            goal: Some("Locate target formula cell".into()),
        });
        assert_eq!(lab.selected_mode, "macos-watch");
        assert!(lab.snapshot.is_read_only());
        assert_eq!(lab.snapshot.goal, "Locate target formula cell");

        lab.dispatch(Command::SetGoal {
            goal: "Find Q4-Forecast.pdf in Finder".into(),
        });
        assert_eq!(lab.snapshot.goal, "Find Q4-Forecast.pdf in Finder");

        // Rendering Mac Watch mode produces the observe-only pill and quick goal presets cleanly.
        let mut ui = super::super::scenes::mac_fixture();
        ui.settings.labs.skydive_lab = true;
        ui.pane = super::super::Pane::SkydiveLab;
        ui.skydive_lab = lab;
        let p = Paint::window(true, 2.0);
        let mut layer = Vec::new();
        let (actions, _body) = pane(&ui, p, &mut layer);
        assert_eq!(actions.len(), 2);
    }

    #[test]
    fn action_trace_outcomes_classify_executed_trace_only_and_blocked() {
        let executed = ActionTraceItem {
            executed: true,
            read_only: false,
            ..Default::default()
        };
        assert_eq!(
            panels::trace_outcome(&executed),
            ("Executed", Tone::Success)
        );

        let trace_only = ActionTraceItem {
            executed: false,
            read_only: true,
            ..Default::default()
        };
        assert_eq!(
            panels::trace_outcome(&trace_only),
            ("Trace only", Tone::Warning)
        );

        let blocked = ActionTraceItem {
            executed: false,
            read_only: false,
            irreversible: true,
            ..Default::default()
        };
        assert_eq!(panels::trace_outcome(&blocked), ("Blocked", Tone::Danger));
    }

    #[test]
    fn target_element_beyond_five_rows_is_matched_and_included() {
        let mut elements: Vec<SimElement> = (0..10)
            .map(|i| SimElement {
                id: format!("el-{i}"),
                label: format!("Item {i}"),
                role: "button".into(),
                bounds: Some(ElementBounds {
                    x: 0.05,
                    y: (i as f32) * 0.08,
                    width: 0.2,
                    height: 0.06,
                }),
                ..Default::default()
            })
            .collect();
        elements[8].label = "Dock Settings".into();
        let target_overlay = elements[8].bounds.unwrap().to_overlay_box();

        let visible = select_visible_elements(&elements, Some(target_overlay), (960.0, 600.0), 5);
        assert_eq!(visible.len(), 5);
        assert!(
            visible
                .iter()
                .any(|&(idx, el, targeted)| idx == 8 && el.label == "Dock Settings" && targeted),
            "matched target element at index 8 must be included in visible rows"
        );
    }

    #[test]
    fn visible_modes_honors_server_available_modes() {
        assert_eq!(visible_modes(&[], "sim").len(), 3);

        let no_browser = vec!["sim".to_owned(), "macos-watch".to_owned()];
        let modes = visible_modes(&no_browser, "sim");
        let slugs: Vec<&str> = modes.iter().map(|&(slug, _)| slug).collect();
        assert_eq!(slugs, vec!["macos-watch", "sim"]);

        let sim_only = vec!["sim".to_owned()];
        let modes = visible_modes(&sim_only, "sim");
        assert_eq!(modes, vec![("sim", "Sim")]);
    }

    #[test]
    fn interrupt_badge_reflects_voice_steering_state() {
        assert_eq!(
            panels::interrupt_badge_label(false, false),
            "Esc stop armed"
        );
        assert_eq!(
            panels::interrupt_badge_label(false, true),
            "Esc + voice stop armed"
        );
        assert_eq!(
            panels::interrupt_badge_label(true, false),
            "Halted · Resume to continue"
        );
        assert_eq!(
            panels::interrupt_badge_label(true, true),
            "Halted · Resume to continue"
        );
    }

    #[test]
    fn apply_snapshot_keeps_mac_watch_selection_and_idle_tick_quiet() {
        let mut lab = SkydiveLabPane::fixture();
        assert!(!lab.needs_fast_tick());
        lab.snapshot.running = true;
        assert!(lab.needs_fast_tick());
        lab.snapshot.running = false;
        lab.busy = true;
        assert!(lab.needs_fast_tick());
        lab.busy = false;
        assert!(!lab.needs_fast_tick());

        // Polling a Mac Watch snapshot whose scenario_id is still from Sim must match by goal.
        lab.apply_snapshot(SkydiveLabSnapshot {
            mode: "macos-watch".into(),
            read_only: true,
            scenario_id: "finder-archive".into(),
            goal: "Locate the target formula cell in Excel (observe only)".into(),
            ..Default::default()
        });
        assert_eq!(lab.selected_mode, "macos-watch");
        assert_eq!(lab.selected_scenario, "mac-watch-excel-sheet-edit");
    }
}
