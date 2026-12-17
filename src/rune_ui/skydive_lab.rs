//! Labs › Skydive Lab (`labs.skydive_lab`, `Audience::Dev`, macOS):
//! local simulated, browser, and observe-only Mac Watch computer-use console
//! backed strictly by the loopback `slippy-durable` Skydive Lab server.
//! Explicit interrupts only (Esc or voice stop); never moves the OS cursor or
//! injects OS input. Developer copy stays English.

mod panels;
mod presets;

use std::sync::Arc;

use rune::{El, SurfaceFit, Tx, Waker, col, el, row, text};

use super::controls::{
    ButtonKind, Choice, METRICS, Paint, bare_page, button_enabled, card_surface, segmented, select,
};
use super::lists::{Tone, small_button, status_pill, tone_tag};
use super::skydive_lab_fixture::{fixture_preview_image, fixture_snapshot, overlay_matches};
use super::{Menu, Ui};
use crate::slippy::skydive_lab::{
    self, BackgroundWorker, Command, OverlayBox, SimElement, SkydiveLabSnapshot,
};
use panels::{
    action_trace_card, connection_banner, field_label, hairline, is_halted, metric_pair,
    safety_banner, telemetry_strip, voice_strip,
};
use presets::{
    DEFAULT_RUN_MAX_STEPS, MODES, RESOLUTIONS, SIM_SCENARIOS, STRATEGIES,
    default_workflow_for_mode, normalize_mode, visible_modes, workflow_field_label, workflow_title,
    workflows_for_mode,
};

const RUNNING_POLL_INTERVAL_SECS: f64 = 0.3;
const IDLE_POLL_INTERVAL_SECS: f64 = 1.5;
const VIEWPORT_W: f32 = 352.0;
const VIEWPORT_H: f32 = 220.0;
const CURSOR_DOT: f32 = 8.0;

pub(super) struct SkydiveLabPane {
    worker: Option<BackgroundWorker>,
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
            waker: None,
            images: None,
            frame_image: None,
            frame_key: None,
            snapshot: SkydiveLabSnapshot {
                mode: MODES[0].0.to_owned(),
                scenario_id: SIM_SCENARIOS[0].0.to_owned(),
                scenario_title: SIM_SCENARIOS[0].1.to_owned(),
                strategy: STRATEGIES[3].0.to_owned(),
                resolution: RESOLUTIONS[1].to_owned(),
                status: "idle".to_owned(),
                ..Default::default()
            },
            selected_mode: MODES[0].0.to_owned(),
            selected_scenario: SIM_SCENARIOS[0].0.to_owned(),
            selected_strategy: STRATEGIES[3].0.to_owned(),
            selected_resolution: RESOLUTIONS[1].to_owned(),
            voice_steering: false,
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

    pub(super) fn on_leave(&mut self) {
        self.disarm_and_stop();
    }

    pub(super) fn on_hide(&mut self) {
        self.disarm_and_stop();
    }

    fn disarm_and_stop(&mut self) {
        self.voice_steering = false;
        skydive_lab::set_voice_capture_active(false);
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
        let worker = BackgroundWorker::start(wake);
        worker.dispatch(Command::Refresh);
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
        self.snapshot.running || self.busy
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
        let Some(worker) = &self.worker else {
            return false;
        };
        if worker.revision() == self.last_revision {
            return false;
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
    ui.skydive_lab.dispatch(Command::Takeover {
        reason: reason.to_owned(),
    });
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
            ui.skydive_lab.on_hide();
        }
        return false;
    }
    if ui.skydive_lab.fixture_mode || !ui.live() {
        return false;
    }
    ui.skydive_lab.ensure_worker();
    let changed = ui.skydive_lab.sync_from_worker();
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

pub(super) fn pane(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> (Vec<El>, El) {
    let lab = &ui.skydive_lab;
    let snap = &lab.snapshot;
    let halted = is_halted(&snap.status);
    let has_confirm = snap.pending_confirm.is_some();
    let running = snap.running;

    let actions = vec![
        button_enabled(
            p,
            "skydive-reset",
            "Reset",
            ButtonKind::Secondary,
            !lab.busy && !running,
            |ui: &mut Ui, _: &mut Tx| {
                let scenario_id = ui.skydive_lab.selected_scenario.clone();
                let strategy = ui.skydive_lab.selected_strategy.clone();
                let resolution = ui.skydive_lab.selected_resolution.clone();
                ui.skydive_lab.dispatch(Command::Reset {
                    scenario_id,
                    strategy,
                    resolution,
                });
            },
        ),
        if halted {
            button_enabled(
                p,
                "skydive-resume",
                "Resume",
                ButtonKind::Secondary,
                !lab.busy,
                |ui: &mut Ui, _: &mut Tx| ui.skydive_lab.dispatch(Command::Resume),
            )
        } else {
            // Stop (Esc) stays enabled even while sensing/busy so it always interrupts out-of-band.
            button_enabled(
                p,
                "skydive-takeover",
                "Stop (Esc)",
                ButtonKind::Danger,
                true,
                |ui: &mut Ui, _: &mut Tx| trigger_takeover(ui, "ui_button"),
            )
        },
        button_enabled(
            p,
            "skydive-step",
            "Step",
            ButtonKind::Secondary,
            !lab.busy && !running && !has_confirm && !halted,
            |ui: &mut Ui, _: &mut Tx| ui.skydive_lab.dispatch(Command::Step),
        ),
        if running {
            // Pause is a high-priority interrupt alongside Stop (Esc) and voice stop.
            button_enabled(
                p,
                "skydive-pause",
                "Pause",
                ButtonKind::Secondary,
                !halted && !has_confirm,
                |ui: &mut Ui, _: &mut Tx| ui.skydive_lab.dispatch(Command::Pause),
            )
        } else {
            button_enabled(
                p,
                "skydive-play",
                "Play",
                if has_confirm {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Primary
                },
                !lab.busy && !halted && !has_confirm,
                |ui: &mut Ui, _: &mut Tx| {
                    ui.skydive_lab.dispatch(Command::Run {
                        max_steps: DEFAULT_RUN_MAX_STEPS,
                    });
                },
            )
        },
    ];

    let mut content = bare_page("content")
        .gap(12.0)
        .pb(12.0)
        .child(controls_card(ui, p, layer));

    if let Some(error) = &lab.error {
        content = content.child(connection_banner(p, error));
    }
    if let Some(confirm) = &snap.pending_confirm {
        content = content.child(safety_banner(p, confirm, lab.busy));
    }

    content = content
        .child(viewport_card(ui, p))
        .child(action_trace_card(p, snap))
        .child(voice_strip(ui, p))
        .child(telemetry_strip(p, snap));

    (
        actions,
        super::scroll_body(p.k, "skydive-lab-scroll", content),
    )
}

fn controls_card(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let lab = &ui.skydive_lab;
    let active_mode = normalize_mode(&lab.selected_mode);
    let modes = visible_modes(&lab.snapshot.available_modes, active_mode);
    let mode_labels: Vec<&str> = modes.iter().map(|&(_, label)| label).collect();
    let mode_slugs: Vec<&'static str> = modes.iter().map(|&(slug, _)| slug).collect();
    let selected_mode_idx = modes
        .iter()
        .position(|&(slug, _)| slug == active_mode)
        .unwrap_or(0);
    let mode_control = segmented(
        p,
        "skydive-mode",
        &mode_labels,
        selected_mode_idx,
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
    );

    let workflows = workflows_for_mode(&lab.snapshot.workflows, active_mode);
    let workflow_choices: Vec<Choice> = workflows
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
                detail: Some(wf.id.clone()),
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

    let current_workflow_title = workflow_title(
        &lab.snapshot.workflows,
        &lab.selected_scenario,
        active_mode,
        &lab.snapshot.scenario_title,
    );
    let workflow_label = workflow_field_label(active_mode);
    let scenario_select = select(
        p,
        "skydive-scenario",
        workflow_label,
        &current_workflow_title,
        ui.open == Some(Menu::Pick("skydive-scenario")),
        workflow_choices,
        |ui: &mut Ui| toggle_pick(ui, "skydive-scenario"),
        layer,
    );

    let res_choices: Vec<Choice> = RESOLUTIONS
        .iter()
        .map(|&res| {
            let chosen = res.to_owned();
            Choice {
                label: res.to_owned(),
                detail: None,
                selected: lab.selected_resolution == res,
                choose: Box::new(move |ui: &mut Ui| {
                    ui.open = None;
                    ui.skydive_lab.selected_resolution = chosen.clone();
                    let strategy = ui.skydive_lab.selected_strategy.clone();
                    ui.skydive_lab.dispatch(Command::SetConfig {
                        strategy,
                        resolution: chosen.clone(),
                    });
                }),
            }
        })
        .collect();

    let res_select = select(
        p,
        "skydive-resolution",
        "Resolution",
        &lab.selected_resolution,
        ui.open == Some(Menu::Pick("skydive-resolution")),
        res_choices,
        |ui: &mut Ui| toggle_pick(ui, "skydive-resolution"),
        layer,
    );

    let strategy_idx = STRATEGIES
        .iter()
        .position(|(slug, _)| *slug == lab.selected_strategy)
        .unwrap_or(3);
    let strategy_labels: [&str; 5] = STRATEGIES.map(|(_, label)| label);
    let strategy_control = segmented(
        p,
        "skydive-strategy",
        &strategy_labels,
        strategy_idx,
        |ui: &mut Ui, index: usize| {
            let slug = STRATEGIES[index].0.to_owned();
            ui.skydive_lab.selected_strategy = slug.clone();
            let resolution = ui.skydive_lab.selected_resolution.clone();
            ui.skydive_lab.dispatch(Command::SetConfig {
                strategy: slug,
                resolution,
            });
        },
    );

    let mut card = card_surface(p, "skydive-controls")
        .child(
            row()
                .key("skydive-mode-row")
                .min_h(METRICS.row_h)
                .px(METRICS.row_px)
                .py(8.0)
                .gap(16.0)
                .center_y()
                .flex_wrap()
                .child(
                    row()
                        .key("skydive-mode-group")
                        .gap(12.0)
                        .center_y()
                        .grow(1.0)
                        .shrink()
                        .child(field_label(p, "Mode"))
                        .child(mode_control),
                )
                .child(
                    row()
                        .key("skydive-resolution-group")
                        .gap(8.0)
                        .center_y()
                        .child(field_label(p, "Viewport"))
                        .child(res_select),
                ),
        )
        .child(hairline(p, "skydive-mode-sep"))
        .child(
            row()
                .key("skydive-controls-top")
                .min_h(METRICS.row_h)
                .px(METRICS.row_px)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .child(field_label(p, workflow_label))
                .child(scenario_select),
        );

    if active_mode == "macos-watch" {
        let mut quick_row = row().key("skydive-watch-presets-list").gap(8.0).flex_wrap();
        for (idx, wf) in workflows.iter().take(6).enumerate() {
            let id = wf.id.clone();
            let goal = if wf.goal.is_empty() {
                wf.title.clone()
            } else {
                wf.goal.clone()
            };
            let label = if wf.title.is_empty() {
                wf.id.as_str()
            } else {
                wf.title.as_str()
            };
            quick_row = quick_row.child(small_button(
                p,
                &format!("skydive-watch-preset-{idx}"),
                label,
                move |ui: &mut Ui, _: &mut Tx| {
                    ui.skydive_lab.selected_scenario = id.clone();
                    ui.skydive_lab.dispatch(Command::SetMode {
                        mode: "macos-watch".to_owned(),
                        workflow_id: Some(id.clone()),
                        goal: Some(goal.clone()),
                    });
                },
            ));
        }
        card = card.child(hairline(p, "skydive-watch-sep")).child(
            row()
                .key("skydive-watch-presets-row")
                .min_h(METRICS.row_h)
                .px(METRICS.row_px)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .flex_wrap()
                .child(field_label(p, "Quick goals"))
                .child(quick_row),
        );
    }

    card.child(hairline(p, "skydive-controls-sep")).child(
        row()
            .key("skydive-strategy-row")
            .min_h(METRICS.row_h)
            .px(METRICS.row_px)
            .py(8.0)
            .gap(12.0)
            .center_y()
            .flex_wrap()
            .child(field_label(p, "Strategy"))
            .child(strategy_control),
    )
}

fn viewport_card(ui: &Ui, p: Paint) -> El {
    let lab = &ui.skydive_lab;
    let snap = &lab.snapshot;
    let default_app = match snap.effective_mode() {
        "browser" => "Browser Workspace",
        "macos-watch" => "Mac Watch",
        _ => "Simulated OS",
    };
    let app_name = snap
        .active_app
        .as_deref()
        .filter(|name| !name.is_empty())
        .or_else(|| {
            snap.elements
                .iter()
                .find_map(|el| el.app.as_deref().filter(|a| !a.is_empty()))
        })
        .unwrap_or(default_app);
    let (status_label, status_tone) = status_badge(snap);
    let step_label = if snap.goal_met {
        format!("Step {} · Goal met", snap.step_count)
    } else {
        format!("Step {}", snap.step_count)
    };

    let mut title_line = row().key("skydive-app-line").gap(8.0).center_y().child(
        text(app_name)
            .key("skydive-active-app")
            .font(p.strong())
            .color(p.text()),
    );
    if let Some(url) = snap.browser_url.as_deref().filter(|u| !u.is_empty()) {
        title_line = title_line.child(
            text(url)
                .key("skydive-browser-url")
                .font(p.k.ty.mono)
                .color(p.faint())
                .shrink()
                .truncate(),
        );
    }

    let mut header_status = row()
        .key("skydive-viewport-badges")
        .gap(8.0)
        .center_y()
        .flex_wrap();
    if snap.is_read_only() {
        header_status = header_status.child(status_pill(
            p,
            "skydive-readonly-pill",
            "Observe only (no actions executed)",
            Tone::Warning,
        ));
    }
    header_status = header_status
        .child(
            text(step_label)
                .key("skydive-step-count")
                .font(p.tabular(p.meta()))
                .color(p.muted()),
        )
        .child(status_pill(
            p,
            "skydive-status-pill",
            status_label,
            status_tone,
        ));

    card_surface(p, "skydive-viewport-card")
        .child(
            row()
                .key("skydive-viewport-header")
                .px(METRICS.row_px)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .flex_wrap()
                .child(
                    col()
                        .key("skydive-viewport-title")
                        .gap(2.0)
                        .grow(1.0)
                        .shrink()
                        .child(title_line)
                        .child(
                            text(if snap.goal.is_empty() {
                                "Press Play or Step to inspect the active workspace"
                            } else {
                                &snap.goal
                            })
                            .key("skydive-goal")
                            .font(p.description())
                            .color(p.muted())
                            .wrap(),
                        ),
                )
                .child(header_status),
        )
        .child(hairline(p, "skydive-viewport-sep"))
        .child(
            row()
                .key("skydive-viewport-body")
                .padding(12.0)
                .gap(16.0)
                .items_start()
                .flex_wrap()
                .child(simulated_frame(lab, p))
                .child(structured_state_column(p, snap)),
        )
}

fn simulated_frame(lab: &SkydiveLabPane, p: Paint) -> El {
    let snap = &lab.snapshot;
    let res = parse_resolution(&snap.resolution);
    let placeholder_title = match snap.effective_mode() {
        "browser" => "Browser Workspace",
        "macos-watch" => "Mac Watch Capture",
        _ => "Simulated Desktop",
    };
    let mut canvas = el()
        .key("skydive-frame-canvas")
        .role("img")
        .label("Skydive Lab viewport preview")
        .size(VIEWPORT_W, VIEWPORT_H)
        .radius(p.k.radius.md)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak)
        .clip_soft(0.0);

    if let Some(image) = lab
        .frame_image
        .as_ref()
        .filter(|img| img.is_ready() && img.error().is_none())
    {
        canvas = canvas.pixels_fit(image.pixels(), SurfaceFit::Fit);
    } else {
        canvas = canvas.child(
            col()
                .key("skydive-frame-placeholder")
                .size(VIEWPORT_W, VIEWPORT_H)
                .center()
                .gap(4.0)
                .child(
                    text(placeholder_title)
                        .key("title")
                        .font(p.strong())
                        .color(p.muted()),
                )
                .child(
                    text(format!("{} · frame #{}", snap.resolution, snap.frame_gen))
                        .key("meta")
                        .font(p.tabular(p.meta()))
                        .color(p.faint()),
                ),
        );
    }

    if let Some(box_rect) = snap.overlay_box {
        let (left, top, bw, bh) = project_box(box_rect, res);
        canvas = canvas.child(
            el().key("skydive-overlay-box")
                .absolute(left, top)
                .size(bw, bh)
                .radius(p.k.radius.sm)
                .fill(p.k.c.info.bg)
                .border(2.0, p.k.c.info.fg)
                .a11y_hidden(),
        );
    }

    let (cx, cy) = project_cursor(snap.cursor.x, snap.cursor.y, res);
    canvas.child(
        el().key("skydive-virtual-cursor")
            .absolute(cx, cy)
            .size(CURSOR_DOT, CURSOR_DOT)
            .radius(CURSOR_DOT / 2.0)
            .fill(p.accent())
            .border(1.0, p.k.c.bg_base)
            .a11y_hidden(),
    )
}

fn structured_state_column(p: Paint, snap: &SkydiveLabSnapshot) -> El {
    let res = parse_resolution(&snap.resolution);
    let (px_x, px_y) = to_pixel_point(snap.cursor.x, snap.cursor.y, res);
    let cursor_str = format!("({px_x:.0}, {px_y:.0})");
    let box_str = match snap.overlay_box {
        Some(b) => {
            let (l, t) = to_pixel_point(b.left, b.top, res);
            let (r, bot) = to_pixel_point(b.right, b.bottom, res);
            format!("L{l:.0} T{t:.0} → R{r:.0} B{bot:.0}")
        }
        None => "None".to_owned(),
    };

    let mut elements_col = col().key("skydive-elements-list").gap(4.0);
    if snap.elements.is_empty() {
        elements_col = elements_col.child(
            text("No visible UI elements reported")
                .key("empty")
                .font(p.description())
                .color(p.faint()),
        );
    } else {
        for (idx, element, targeted) in
            select_visible_elements(&snap.elements, snap.overlay_box, res, 5)
        {
            let tone = if element.irreversible {
                Tone::Danger
            } else if targeted {
                Tone::Accent
            } else {
                Tone::Neutral
            };
            elements_col = elements_col.child(
                row()
                    .key(format!("skydive-el-{idx}"))
                    .px(8.0)
                    .py(4.0)
                    .gap(8.0)
                    .center_y()
                    .radius(p.k.radius.sm)
                    .fill(if targeted {
                        p.k.c.info.bg
                    } else {
                        p.k.c.layer_01
                    })
                    .border(
                        p.hair,
                        if targeted {
                            p.k.c.info.border
                        } else {
                            p.k.c.border_weak
                        },
                    )
                    .child(tone_tag(
                        p,
                        &format!("role-{idx}"),
                        element.display_role(),
                        tone,
                    ))
                    .child(
                        text(element.display_label())
                            .key("label")
                            .font(if targeted {
                                p.strong()
                            } else {
                                p.description()
                            })
                            .color(p.text())
                            .grow(1.0)
                            .shrink()
                            .truncate(),
                    ),
            );
        }
    }

    col()
        .key("skydive-structured-col")
        .gap(12.0)
        .grow(1.0)
        .min_w(240.0)
        .child(
            row()
                .key("skydive-coords")
                .gap(16.0)
                .flex_wrap()
                .child(metric_pair(p, "cursor", "Virtual cursor", &cursor_str))
                .child(metric_pair(p, "overlay", "Target box", &box_str)),
        )
        .child(
            col()
                .key("skydive-elements-section")
                .gap(8.0)
                .child(field_label(
                    p,
                    &format!("Visible elements ({})", snap.elements.len()),
                ))
                .child(elements_col),
        )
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

fn parse_resolution(raw: &str) -> (f64, f64) {
    let Some((w, h)) = raw.split_once('x').or_else(|| raw.split_once('×')) else {
        return (960.0, 600.0);
    };
    let w = w.trim().parse::<f64>().unwrap_or(960.0).max(1.0);
    let h = h.trim().parse::<f64>().unwrap_or(600.0).max(1.0);
    (w, h)
}

fn to_pixel_point(x: f64, y: f64, res: (f64, f64)) -> (f64, f64) {
    if x <= 1.0 && y <= 1.0 && x >= 0.0 && y >= 0.0 {
        (x * res.0, y * res.1)
    } else {
        (x, y)
    }
}

fn project_box(box_rect: OverlayBox, res: (f64, f64)) -> (f32, f32, f32, f32) {
    let normalized = box_rect.right <= 1.0
        && box_rect.bottom <= 1.0
        && box_rect.left >= 0.0
        && box_rect.top >= 0.0;
    let (scale_x, scale_y) = if normalized {
        (VIEWPORT_W as f64, VIEWPORT_H as f64)
    } else {
        (VIEWPORT_W as f64 / res.0, VIEWPORT_H as f64 / res.1)
    };
    let left = (box_rect.left * scale_x) as f32;
    let top = (box_rect.top * scale_y) as f32;
    let right = (box_rect.right * scale_x) as f32;
    let bottom = (box_rect.bottom * scale_y) as f32;
    let left = left.clamp(0.0, VIEWPORT_W);
    let top = top.clamp(0.0, VIEWPORT_H);
    let right = right.clamp(left, VIEWPORT_W);
    let bottom = bottom.clamp(top, VIEWPORT_H);
    (
        left,
        top,
        (right - left).max(16.0),
        (bottom - top).max(12.0),
    )
}

fn project_cursor(x: f64, y: f64, res: (f64, f64)) -> (f32, f32) {
    let (nx, ny) = if x <= 1.0 && y <= 1.0 && x >= 0.0 && y >= 0.0 {
        (x, y)
    } else {
        (x / res.0, y / res.1)
    };
    let cx = (nx as f32 * VIEWPORT_W - CURSOR_DOT / 2.0).clamp(0.0, VIEWPORT_W - CURSOR_DOT);
    let cy = (ny as f32 * VIEWPORT_H - CURSOR_DOT / 2.0).clamp(0.0, VIEWPORT_H - CURSOR_DOT);
    (cx, cy)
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
        assert_eq!(actions.len(), 4);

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
        assert_eq!(actions.len(), 4);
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
        assert_eq!(slugs, vec!["sim", "macos-watch"]);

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
