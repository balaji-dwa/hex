//! Labs › Skydive Lab (`labs.skydive_lab`, `Audience::Dev`, macOS):
//! local simulated computer-use console backed strictly by the loopback
//! `slippy-durable` Skydive Lab server. Developer copy stays English.

use std::sync::Arc;

use rune::{El, SurfaceFit, Tx, Waker, col, el, row, text};

use super::controls::{
    ButtonKind, Choice, METRICS, Paint, bare_page, button_enabled, card_surface, segmented, select,
};
use super::lists::{Tone, status_pill, tone_tag};
use super::skydive_lab_fixture::{fixture_preview_image, fixture_snapshot, overlay_matches};
use super::{Menu, Ui};
use crate::slippy::skydive_lab::{
    self, BackgroundWorker, Command, OverlayBox, PendingConfirm, SkydiveLabSnapshot,
};

const POLL_INTERVAL_SECS: f64 = 1.0;
const VIEWPORT_W: f32 = 352.0;
const VIEWPORT_H: f32 = 220.0;
const CURSOR_DOT: f32 = 8.0;
const TEST_REDIRECT_PHRASE: &str = "Wait, switch to Settings and turn on Do Not Disturb";

const STRATEGIES: [(&str, &str); 5] = [
    ("jev-vision", "Jev Vision"),
    ("jev-ax", "Jev AX"),
    ("hybrid", "Hybrid"),
    ("hybrid-planner", "Hybrid + Terra"),
    ("legacy-screenshot", "Baseline"),
];

const SCENARIOS: [(&str, &str); 10] = [
    ("finder-archive", "Finder: Archive Q4-Forecast.pdf"),
    ("settings-dnd", "Settings: Enable Do Not Disturb"),
    ("notes-create", "Notes: Create Skydive Memo"),
    ("mail-compose-draft", "Mail: Draft Board Update"),
    ("calendar-new-event", "Calendar: Save Demo Review"),
    (
        "cross-app-switch",
        "Cross-App: Finder to Settings Auto-Update",
    ),
    ("dynamic-popup-recovery", "Dynamic Popup: Dismiss & Archive"),
    (
        "voice-redirect-midtask",
        "Voice Redirect: Notes to Settings DND",
    ),
    ("hardware-takeover-abort", "Takeover: Instant Abort"),
    (
        "irreversible-delete-gate",
        "Safety Gate: Delete Permanently",
    ),
];

const RESOLUTIONS: [&str; 3] = ["640x400", "960x600", "1280x800"];

pub(super) struct SkydiveLabPane {
    worker: Option<BackgroundWorker>,
    waker: Option<Waker>,
    images: Option<rune::ImageCache>,
    frame_image: Option<rune::Image>,
    frame_key: Option<(u64, usize)>,
    pub(super) snapshot: SkydiveLabSnapshot,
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
                scenario_id: SCENARIOS[0].0.to_owned(),
                scenario_title: SCENARIOS[0].1.to_owned(),
                strategy: STRATEGIES[3].0.to_owned(),
                resolution: RESOLUTIONS[1].to_owned(),
                status: "idle".to_owned(),
                ..Default::default()
            },
            selected_scenario: SCENARIOS[0].0.to_owned(),
            selected_strategy: STRATEGIES[3].0.to_owned(),
            selected_resolution: RESOLUTIONS[1].to_owned(),
            voice_steering: false,
            busy: false,
            last_revision: 0,
            last_poll_clock: -POLL_INTERVAL_SECS,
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
        self.busy = true;
        self.last_revision = 0;
        self.worker = Some(worker);
    }

    fn dispatch(&mut self, command: Command) {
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
            Command::Reset {
                scenario_id,
                strategy,
                resolution,
            } => {
                self.snapshot.scenario_id = scenario_id.clone();
                self.snapshot.scenario_title = scenario_title(&scenario_id).to_owned();
                self.snapshot.strategy = strategy;
                self.snapshot.resolution = resolution;
                self.snapshot.status = "idle".to_owned();
                self.snapshot.step_count = 0;
                self.snapshot.goal_met = false;
                self.snapshot.pending_confirm = None;
            }
            Command::Takeover { .. } => {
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
        Self {
            worker: None,
            waker: None,
            images: Some(cache),
            frame_image: Some(preview),
            frame_key: Some((14, 0)),
            snapshot: fixture_snapshot(),
            selected_scenario: "irreversible-delete-gate".into(),
            selected_strategy: "hybrid-planner".into(),
            selected_resolution: "960x600".into(),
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

pub(super) fn trigger_takeover(ui: &mut Ui, reason: &str) {
    ui.skydive_lab.dispatch(Command::Takeover {
        reason: reason.to_owned(),
    });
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
    let mut changed = false;
    if let Some(update) = ui.skydive_lab.worker.as_ref().map(BackgroundWorker::latest) {
        if update.revision != ui.skydive_lab.last_revision {
            ui.skydive_lab.last_revision = update.revision;
            ui.skydive_lab.busy = update.busy;
            ui.skydive_lab.error = update.error;
            if let Some(snapshot) = update.snapshot {
                if !snapshot.scenario_id.is_empty() {
                    ui.skydive_lab.selected_scenario = snapshot.scenario_id.clone();
                }
                if !snapshot.strategy.is_empty() {
                    ui.skydive_lab.selected_strategy = snapshot.strategy.clone();
                }
                if !snapshot.resolution.is_empty() {
                    ui.skydive_lab.selected_resolution = snapshot.resolution.clone();
                }
                ui.skydive_lab.snapshot = snapshot;
                ui.skydive_lab.sync_frame_image();
            }
            changed = true;
        }
        if !ui.skydive_lab.busy
            && clock >= ui.skydive_lab.last_poll_clock + POLL_INTERVAL_SECS
            && let Some(worker) = &ui.skydive_lab.worker
        {
            ui.skydive_lab.last_poll_clock = clock;
            worker.dispatch(Command::Refresh);
        }
    }
    changed
}

pub(super) fn pane(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> (Vec<El>, El) {
    let lab = &ui.skydive_lab;
    let snap = &lab.snapshot;
    let halted = is_halted(&snap.status);
    let has_confirm = snap.pending_confirm.is_some();

    let actions = vec![
        button_enabled(
            p,
            "skydive-reset",
            "Reset",
            ButtonKind::Secondary,
            !lab.busy,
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
            // Take Over stays enabled even while sensing/busy so it always interrupts out-of-band.
            button_enabled(
                p,
                "skydive-takeover",
                "Take Over",
                ButtonKind::Danger,
                true,
                |ui: &mut Ui, _: &mut Tx| trigger_takeover(ui, "ui_button"),
            )
        },
        button_enabled(
            p,
            "skydive-step",
            "Step",
            if has_confirm {
                ButtonKind::Secondary
            } else {
                ButtonKind::Primary
            },
            !lab.busy && !has_confirm && !halted,
            |ui: &mut Ui, _: &mut Tx| ui.skydive_lab.dispatch(Command::Step),
        ),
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
        .child(voice_strip(ui, p))
        .child(telemetry_strip(p, snap));

    (
        actions,
        super::scroll_body(p.k, "skydive-lab-scroll", content),
    )
}

fn controls_card(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let lab = &ui.skydive_lab;
    let scenario_choices: Vec<Choice> = SCENARIOS
        .iter()
        .map(|&(id, title)| {
            let chosen_id = id.to_owned();
            Choice {
                label: title.to_owned(),
                detail: Some(id.to_owned()),
                selected: lab.selected_scenario == id,
                choose: Box::new(move |ui: &mut Ui| {
                    ui.open = None;
                    ui.skydive_lab.selected_scenario = chosen_id.clone();
                    let strategy = ui.skydive_lab.selected_strategy.clone();
                    let resolution = ui.skydive_lab.selected_resolution.clone();
                    ui.skydive_lab.dispatch(Command::Reset {
                        scenario_id: chosen_id.clone(),
                        strategy,
                        resolution,
                    });
                }),
            }
        })
        .collect();

    let scenario_select = select(
        p,
        "skydive-scenario",
        "Scenario",
        scenario_title(&lab.selected_scenario),
        ui.open == Some(Menu::Pick("skydive-scenario")),
        scenario_choices,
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

    card_surface(p, "skydive-controls")
        .child(
            row()
                .key("skydive-controls-top")
                .min_h(METRICS.row_h)
                .px(METRICS.row_px)
                .py(8.0)
                .gap(16.0)
                .center_y()
                .child(
                    row()
                        .key("skydive-scenario-group")
                        .gap(8.0)
                        .center_y()
                        .grow(1.0)
                        .shrink()
                        .child(field_label(p, "Scenario"))
                        .child(scenario_select),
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
        .child(hairline(p, "skydive-controls-sep"))
        .child(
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

fn safety_banner(p: Paint, confirm: &PendingConfirm, busy: bool) -> El {
    let approve_id = confirm.action_id.clone();
    let deny_id = confirm.action_id.clone();
    row()
        .key("skydive-safety-banner")
        .role("alert")
        .label("Safety confirmation required")
        .px(METRICS.row_px)
        .py(12.0)
        .gap(16.0)
        .center_y()
        .radius(p.k.radius.lg)
        .fill(p.k.c.warning.bg)
        .border(p.hair, p.k.c.warning.border)
        .child(
            col()
                .key("skydive-safety-copy")
                .gap(4.0)
                .grow(1.0)
                .shrink()
                .child(
                    row()
                        .key("skydive-safety-header")
                        .gap(8.0)
                        .center_y()
                        .child(tone_tag(
                            p,
                            "skydive-confirm-tag",
                            "Approval required",
                            Tone::Warning,
                        ))
                        .child(
                            text(&confirm.kind)
                                .key("skydive-confirm-kind")
                                .font(p.k.ty.mono)
                                .color(p.muted()),
                        ),
                )
                .child(
                    text(&confirm.reason)
                        .key("skydive-confirm-reason")
                        .font(p.strong())
                        .color(p.text())
                        .wrap(),
                ),
        )
        .child(
            row()
                .key("skydive-safety-actions")
                .gap(8.0)
                .center_y()
                .child(button_enabled(
                    p,
                    "skydive-deny",
                    "Deny",
                    ButtonKind::Secondary,
                    !busy,
                    move |ui: &mut Ui, _: &mut Tx| {
                        ui.skydive_lab.dispatch(Command::Confirm {
                            action_id: deny_id.clone(),
                            approved: false,
                        });
                    },
                ))
                .child(button_enabled(
                    p,
                    "skydive-approve",
                    "Approve",
                    ButtonKind::Primary,
                    !busy,
                    move |ui: &mut Ui, _: &mut Tx| {
                        ui.skydive_lab.dispatch(Command::Confirm {
                            action_id: approve_id.clone(),
                            approved: true,
                        });
                    },
                )),
        )
}

fn connection_banner(p: Paint, error: &str) -> El {
    let origin =
        skydive_lab::configured_origin().unwrap_or_else(|_| skydive_lab::DEFAULT_ORIGIN.to_owned());
    row()
        .key("skydive-connection-banner")
        .role("status")
        .label("Skydive Lab backend status")
        .px(METRICS.row_px)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .radius(p.k.radius.md)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak)
        .child(
            col()
                .key("skydive-connection-copy")
                .gap(2.0)
                .grow(1.0)
                .shrink()
                .child(
                    text(error)
                        .key("skydive-connection-error")
                        .font(p.description())
                        .color(p.muted())
                        .wrap(),
                )
                .child(
                    text(format!("Loopback target: {origin}"))
                        .key("skydive-connection-origin")
                        .font(p.k.ty.mono)
                        .color(p.faint()),
                ),
        )
        .child(button_enabled(
            p,
            "skydive-retry",
            "Retry",
            ButtonKind::Secondary,
            true,
            |ui: &mut Ui, _: &mut Tx| {
                ui.skydive_lab.dispatch(Command::Refresh);
            },
        ))
}

fn viewport_card(ui: &Ui, p: Paint) -> El {
    let lab = &ui.skydive_lab;
    let snap = &lab.snapshot;
    let app_name = snap
        .active_app
        .as_deref()
        .filter(|name| !name.is_empty())
        .or_else(|| {
            snap.elements
                .iter()
                .find_map(|el| el.app.as_deref().filter(|a| !a.is_empty()))
        })
        .unwrap_or("Simulated OS");
    let (status_label, status_tone) = status_badge(snap);
    let step_label = if snap.goal_met {
        format!("Step {} · Goal met", snap.step_count)
    } else {
        format!("Step {}", snap.step_count)
    };

    card_surface(p, "skydive-viewport-card")
        .child(
            row()
                .key("skydive-viewport-header")
                .px(METRICS.row_px)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .child(
                    col()
                        .key("skydive-viewport-title")
                        .gap(2.0)
                        .grow(1.0)
                        .shrink()
                        .child(
                            text(app_name)
                                .key("skydive-active-app")
                                .font(p.strong())
                                .color(p.text()),
                        )
                        .child(
                            text(if snap.goal.is_empty() {
                                "Reset or step a scenario to inspect the simulated desktop"
                            } else {
                                &snap.goal
                            })
                            .key("skydive-goal")
                            .font(p.description())
                            .color(p.muted())
                            .wrap(),
                        ),
                )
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
                )),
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
    let mut canvas = el()
        .key("skydive-frame-canvas")
        .role("img")
        .label("Simulated OS viewport preview")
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
                    text("Simulated Desktop")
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
            text("No simulated UI elements reported")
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

fn voice_strip(ui: &Ui, p: Paint) -> El {
    let lab = &ui.skydive_lab;
    let snap = &lab.snapshot;
    let model = crate::transcription::models::definition(ui.settings.transcription.model);
    let halted = is_halted(&snap.status);
    let esc_label = if halted {
        "Halted · Resume to continue"
    } else {
        "Esc armed for instant take over"
    };
    let steer_label = if lab.voice_steering {
        "Voice steering: On"
    } else {
        "Voice steering: Off"
    };

    card_surface(p, "skydive-voice-card")
        .child(
            row()
                .key("skydive-voice-header")
                .min_h(METRICS.row_h)
                .px(METRICS.row_px)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .flex_wrap()
                .child(
                    row()
                        .key("skydive-speech-model")
                        .gap(8.0)
                        .center_y()
                        .grow(1.0)
                        .shrink()
                        .child(tone_tag(p, "skydive-model-tag", &model.name, Tone::Accent))
                        .child(status_pill(
                            p,
                            "skydive-esc-status",
                            esc_label,
                            if halted { Tone::Danger } else { Tone::Neutral },
                        )),
                )
                .child(
                    row()
                        .key("skydive-voice-actions")
                        .gap(8.0)
                        .center_y()
                        .child(button_enabled(
                            p,
                            "skydive-voice-capture",
                            steer_label,
                            ButtonKind::Secondary,
                            true,
                            |ui: &mut Ui, _: &mut Tx| {
                                ui.skydive_lab.voice_steering = !ui.skydive_lab.voice_steering;
                                skydive_lab::set_voice_capture_active(
                                    ui.skydive_lab.voice_steering,
                                );
                            },
                        ))
                        .child(button_enabled(
                            p,
                            "skydive-voice-redirect",
                            "Test voice redirect",
                            ButtonKind::Secondary,
                            true,
                            |ui: &mut Ui, _: &mut Tx| {
                                ui.skydive_lab.dispatch(Command::SendVoice {
                                    text: TEST_REDIRECT_PHRASE.to_owned(),
                                    is_final: true,
                                    asr_latency_ms: 48.0,
                                });
                            },
                        )),
                ),
        )
        .child(hairline(p, "skydive-voice-sep"))
        .child(
            row()
                .key("skydive-transcript-row")
                .px(METRICS.row_px)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .child(field_label(p, "Live transcript"))
                .child(
                    text(if snap.live_transcript.is_empty() {
                        "Speak with Hex dictation or click Test voice redirect"
                    } else {
                        &snap.live_transcript
                    })
                    .key("skydive-live-transcript")
                    .font(p.description())
                    .color(if snap.live_transcript.is_empty() {
                        p.faint()
                    } else {
                        p.text()
                    })
                    .grow(1.0)
                    .shrink()
                    .wrap(),
                )
                .child(
                    text(format!("speech #{}", snap.speech_epoch))
                        .key("skydive-speech-epoch")
                        .font(p.tabular(p.meta()))
                        .color(p.faint()),
                ),
        )
}

fn telemetry_strip(p: Paint, snap: &SkydiveLabSnapshot) -> El {
    let t = snap.last_timings;
    let ms = |value: Option<f64>| value.map_or_else(|| "—".to_owned(), |v| format!("{v:.1} ms"));
    card_surface(p, "skydive-telemetry-card").child(
        row()
            .key("skydive-telemetry-row")
            .px(METRICS.row_px)
            .py(8.0)
            .gap(16.0)
            .center_y()
            .flex_wrap()
            .child(metric_pair(
                p,
                "capture",
                "Capture",
                &ms(t.map(|v| v.capture_ms)),
            ))
            .child(metric_pair(p, "diff", "Diff", &ms(t.map(|v| v.diff_ms))))
            .child(metric_pair(p, "asr", "ASR", &ms(t.map(|v| v.asr_ms))))
            .child(metric_pair(
                p,
                "decision",
                "Decision",
                &ms(t.map(|v| v.decision_ms)),
            ))
            .child(metric_pair(p, "exec", "Exec", &ms(t.map(|v| v.exec_ms))))
            .child(metric_pair(p, "total", "Total", &ms(t.map(|v| v.total_ms))))
            .child(metric_pair(
                p,
                "frame-gen",
                "Frame gen",
                &format!("#{}", snap.frame_gen),
            ))
            .child(metric_pair(
                p,
                "preempt-epoch",
                "Preempt epoch",
                &format!("#{}", snap.preemption_epoch),
            )),
    )
}

fn metric_pair(p: Paint, key: &str, label: &str, value: &str) -> El {
    col()
        .key(format!("metric-{key}"))
        .gap(2.0)
        .child(text(label).key("label").font(p.meta()).color(p.muted()))
        .child(
            text(value)
                .key("value")
                .font(p.tabular(p.strong()))
                .color(p.text()),
        )
}

fn field_label(p: Paint, label: &str) -> El {
    text(label)
        .key("label")
        .font(p.k.ty.small_medium)
        .color(p.muted())
}

fn hairline(p: Paint, key: &str) -> El {
    el().key(key).h(p.hair).fill(p.k.c.border_muted)
}

fn toggle_pick(ui: &mut Ui, key: &'static str) {
    ui.open = if ui.open == Some(Menu::Pick(key)) {
        None
    } else {
        Some(Menu::Pick(key))
    };
}

fn is_halted(status: &str) -> bool {
    matches!(status, "halted" | "paused" | "preempted")
}

fn scenario_title(id: &str) -> &str {
    SCENARIOS
        .iter()
        .find_map(|&(slug, title)| (slug == id).then_some(title))
        .unwrap_or(if id.is_empty() { SCENARIOS[0].1 } else { id })
}

/// Matches the overlay target across ALL `elements` before limiting to `max`
/// rows, guaranteeing every matched target element (even at index >= `max`)
/// stays visible in original order.
fn select_visible_elements(
    elements: &[crate::slippy::skydive_lab::SimElement],
    overlay: Option<OverlayBox>,
    res: (f64, f64),
    max: usize,
) -> Vec<(usize, &crate::slippy::skydive_lab::SimElement, bool)> {
    let tagged: Vec<(usize, &crate::slippy::skydive_lab::SimElement, bool)> = elements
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

        assert_eq!(
            ui.skydive_lab.snapshot.scenario_id,
            "irreversible-delete-gate"
        );
        assert_eq!(ui.skydive_lab.snapshot.strategy, "hybrid-planner");
        assert_eq!(ui.skydive_lab.snapshot.resolution, "960x600");
        assert_eq!(status_badge(&ui.skydive_lab.snapshot).0, "Awaiting confirm");

        let p = Paint::window(true, 2.0);
        let mut layer = Vec::new();
        let (actions, _body) = pane(&ui, p, &mut layer);
        assert_eq!(actions.len(), 3);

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
    }

    #[test]
    fn target_element_beyond_five_rows_is_matched_and_included() {
        use crate::slippy::skydive_lab::{ElementBounds, SimElement};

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
}
