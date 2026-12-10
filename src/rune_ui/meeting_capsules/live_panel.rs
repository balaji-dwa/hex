//! Native non-activating macOS overlay for the Slippy Live Meeting Assistant:
//! - Independent `Live assistant` card (`Live` | `Brief` tabs + `×` close) and
//!   detached scrollable `LIVE TRANSCRIPT` card (`8px` underneath + own `×` close).
//! - Shifts smoothly below the top-right recording pill whenever the pill opens on hover.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use rune::{
    Align, Anim, Color, Cursor, Cx, El, Key, KeyEvent, KeyPolicy, OverlayHandle, OverlayInput,
    OverlayOptions, OverlaySpec, ScreenEdge, ScrollSpec, Shadow, SystemMaterial, TextEdit, Tx, col,
    el, row, text, text_input,
};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant};
use rune_theme_opencode::icons::CLOSE_SMALL;

use super::Capsule;
use super::metrics::{
    CAPSULE_INSET, MENU_BAR, PANEL_RADIUS, REST_HEIGHT, ROW_GAP, ROW_HEIGHT, WINDOW_MARGIN,
};
use crate::meeting::{MeetingSource, TranscriptEntry};
use crate::rune_ui::controls::{CAPSULE, Paint, status_dot};
use crate::slippy::meetings::live::{self, CardKind, LiveCard, Snapshot, StreamingAsk};

const LIVE_PANEL_WIDTH: f32 = 348.0;
const LIVE_WINDOW_WIDTH: f32 = LIVE_PANEL_WIDTH + 2.0 * CAPSULE_INSET;
const LIVE_WINDOW_HEIGHT: f32 = 580.0;
const BASE_TOP_MARGIN: f32 = WINDOW_MARGIN + MENU_BAR + REST_HEIGHT + 8.0;
const FEED_MAX_HEIGHT: f32 = 250.0;
const BRIEF_MAX_HEIGHT: f32 = 290.0;
const TRANSCRIPT_MAX_HEIGHT: f32 = 124.0;
const DETACHED_GAP: f32 = 8.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Tab {
    #[default]
    Live,
    Brief,
}

#[derive(Default)]
pub(super) struct LivePanel {
    recording_id: Option<String>,
    assistant_open: bool,
    transcript_open: bool,
    tab: Tab,
    draft: TextEdit,
    entries: Arc<[TranscriptEntry]>,
    snapshot: Snapshot,
    feedback_by_seq: HashMap<u64, bool>,
    hide: Option<Arc<dyn Fn() + Send + Sync>>,
    show: Option<Arc<dyn Fn() + Send + Sync>>,
}

static OVERLAY: OnceLock<OverlayHandle<LivePanel>> = OnceLock::new();

pub(super) fn install<S: 'static>(app: &mut rune::App<S>) {
    let spec = OverlaySpec {
        name: "Hex live meeting",
        size: (LIVE_WINDOW_WIDTH, LIVE_WINDOW_HEIGHT),
        edge: ScreenEdge::Top,
        margin: BASE_TOP_MARGIN,
        align: Align::End,
        inset: WINDOW_MARGIN,
        interactive: true,
        view,
    }
    .options(OverlayOptions {
        keys: KeyPolicy::OnDemand,
        input: OverlayInput::Regions,
        exclude_from_capture: {
            #[cfg(hex_capture)]
            {
                !crate::capture_host::own_windows_recorded()
            }
            #[cfg(not(hex_capture))]
            {
                true
            }
        },
        ..Default::default()
    })
    .release_gpu_when_hidden();

    let handle = app.overlay(spec, LivePanel::default());
    let hide_h = handle.clone();
    let show_h = handle.clone();
    handle.update(move |panel, _| {
        panel.hide = Some(Arc::new(move || hide_h.hide()));
        panel.show = Some(Arc::new(move || show_h.show()));
    });

    let notify_h = handle.clone();
    live::set_notifier(Arc::new(move || {
        let next = live::snapshot();
        notify_h.update(move |panel, _| {
            panel.snapshot = next;
        });
    }));

    let _ = OVERLAY.set(handle);
}

#[cfg(hex_capture)]
pub(super) fn show_in_recordings(shown: bool) {
    if let Some(handle) = OVERLAY.get() {
        handle.set_exclude_from_capture(!shown);
    }
}

/// Shifts the live overlay cleanly below the recording pill when the pill expands on hover.
pub(super) fn set_pill_clearance(extra_height: f32) {
    if !crate::labs::team_auth_for_recording() {
        return;
    }
    if let Some(handle) = OVERLAY.get() {
        handle.place(ScreenEdge::Top, BASE_TOP_MARGIN + extra_height.max(0.0));
    }
}

pub(super) fn start_recording(local_id: String, title: String) {
    if !crate::labs::team_auth_for_recording() {
        return;
    }
    let server_recording_id = crate::slippy::meetings::recording_id_for_local(&local_id)
        .unwrap_or_else(|| local_id.clone());
    let (attendees, occurrence_start_ms, uid_hash, call_hash) = crate::meeting::root()
        .ok()
        .and_then(|root| crate::meeting::read_manifest(&root.join(&local_id)).ok())
        .and_then(|manifest| manifest.calendar)
        .map(|cal| {
            let (uid_hash, call_hash) = crate::slippy::meetings::calendar_hashes(&cal);
            (cal.attendees, cal.scheduled_start_ms, uid_hash, call_hash)
        })
        .unwrap_or_default();
    live::start(
        local_id.clone(),
        server_recording_id,
        title,
        attendees,
        occurrence_start_ms,
        uid_hash,
        call_hash,
    );
    if let Some(handle) = OVERLAY.get() {
        let snap = live::snapshot();
        handle.place(ScreenEdge::Top, BASE_TOP_MARGIN);
        handle.update(move |panel, _| {
            panel.recording_id = Some(local_id);
            panel.assistant_open = true;
            panel.transcript_open = true;
            panel.tab = Tab::Live;
            panel.draft.clear();
            panel.entries = Arc::from([]);
            panel.snapshot = snap;
            panel.feedback_by_seq.clear();
        });
        handle.show();
    }
}

pub(super) fn retitle(title: String) {
    if !crate::labs::team_auth_for_recording() {
        return;
    }
    live::retitle(title);
}

pub(super) fn update_entries(recording_id: &str, entries: Arc<[TranscriptEntry]>) {
    if !crate::labs::team_auth_for_recording() {
        return;
    }
    live::push_entries(recording_id, Arc::clone(&entries));
    if let Some(handle) = OVERLAY.get() {
        let id = recording_id.to_owned();
        handle.update(move |panel, _| {
            if panel.recording_id.as_deref() == Some(id.as_str()) {
                panel.entries = entries;
            }
        });
    }
}

pub(super) fn stop_recording() {
    live::stop();
    if let Some(handle) = OVERLAY.get() {
        handle.place(ScreenEdge::Top, BASE_TOP_MARGIN);
        handle.update(|panel, _| {
            panel.recording_id = None;
            panel.assistant_open = false;
            panel.transcript_open = false;
            panel.draft.clear();
            panel.entries = Arc::from([]);
            panel.snapshot = Snapshot::default();
            panel.feedback_by_seq.clear();
        });
        handle.hide();
    }
}

pub(super) fn toggle_rows_height() -> f32 {
    if crate::labs::team_auth_for_recording() {
        2.0 * (ROW_HEIGHT + ROW_GAP)
    } else {
        0.0
    }
}

pub(super) fn toggle_rows(p: Paint, capsule: &Capsule, open: bool) -> Vec<El> {
    if !crate::labs::team_auth_for_recording() {
        return Vec::new();
    }
    let presence = capsule.action_presence(1).opacity;
    vec![
        super::panel::panel_row(
            p,
            "live-assistant-toggle",
            &crate::rune_ui::icons::SPARKLES_OUTLINE,
            "Live assistant",
            None,
            true,
            false,
            open,
            presence,
            |_, _| toggle_assistant(),
        ),
        super::panel::panel_row(
            p,
            "live-transcript-toggle",
            &crate::rune_ui::icons::WAVE,
            "Live transcript",
            None,
            true,
            false,
            open,
            presence,
            |_, _| toggle_transcript(),
        ),
    ]
}

pub(super) fn toggle_assistant() {
    if !crate::labs::team_auth_for_recording() {
        return;
    }
    if let Some(handle) = OVERLAY.get() {
        handle.update(|panel, _| {
            if panel.recording_id.is_none() {
                return;
            }
            panel.assistant_open = !panel.assistant_open;
            panel.sync_window_visibility();
        });
    }
}

pub(super) fn toggle_transcript() {
    if !crate::labs::team_auth_for_recording() {
        return;
    }
    if let Some(handle) = OVERLAY.get() {
        handle.update(|panel, _| {
            if panel.recording_id.is_none() {
                return;
            }
            panel.transcript_open = !panel.transcript_open;
            panel.sync_window_visibility();
        });
    }
}

impl LivePanel {
    fn sync_window_visibility(&self) {
        if self.assistant_open || self.transcript_open {
            if let Some(show) = &self.show {
                show();
            }
        } else if let Some(hide) = &self.hide {
            hide();
        }
    }

    fn close_assistant(&mut self) {
        self.assistant_open = false;
        self.sync_window_visibility();
    }

    fn close_transcript(&mut self) {
        self.transcript_open = false;
        self.sync_window_visibility();
    }

    fn submit_ask(&mut self) {
        let question = self.draft.text.trim().to_owned();
        if question.is_empty() || self.snapshot.asking {
            return;
        }
        self.draft.clear();
        live::ask(question);
    }

    fn rate_card(&mut self, seq: u64, helpful: bool) {
        self.feedback_by_seq.insert(seq, helpful);
        live::send_feedback(seq, helpful);
    }
}

fn glass_card(p: Paint, key: &'static str) -> El {
    let border = p.text().alpha(0.10);
    let contact = Shadow::core_animation(0.0, 1.0, 2.0, Color::BLACK.alpha(0.32));
    let ambient = Shadow::core_animation(0.0, 12.0, 22.0, Color::BLACK.alpha(0.38));
    col()
        .key(key)
        .w(LIVE_PANEL_WIDTH)
        .radius(PANEL_RADIUS)
        .continuous_corners()
        .clip_rounded(PANEL_RADIUS)
        .system_material(SystemMaterial::Glass)
        .fill(p.k.c.bg_base.alpha(0.90))
        .border(p.hair, border)
        .box_shadow(contact)
        .box_shadow(ambient)
        .hit()
}

fn divider(p: Paint) -> El {
    el().w_full()
        .h(p.hair)
        .fill(p.text().alpha(0.09))
        .a11y_hidden()
}

fn view(panel: &LivePanel, cx: &mut Cx<LivePanel>) -> El {
    let p = Paint::new(true, cx.env().scale);
    cx.foreground(p.text());
    if !panel.assistant_open && !panel.transcript_open {
        return col().key("live-panel-hidden");
    }

    let mut stack = col()
        .key("live-panel-root")
        .w_full()
        .h_full()
        .padding(CAPSULE_INSET)
        .items_end()
        .justify_start()
        .gap(DETACHED_GAP)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT);

    if panel.assistant_open {
        stack = stack.child(main_card(panel, p));
    }
    if panel.transcript_open {
        stack = stack.child(transcript_card(panel, p));
    }

    stack
}

fn main_card(panel: &LivePanel, p: Paint) -> El {
    let header = row()
        .key("live-header")
        .px(12.0)
        .py(8.0)
        .center_y()
        .justify_between()
        .child(
            row()
                .key("live-tabs")
                .gap(4.0)
                .center_y()
                .child(tab_button(
                    p,
                    "tab-live",
                    "Live",
                    panel.tab == Tab::Live,
                    |m| {
                        m.tab = Tab::Live;
                    },
                ))
                .child(tab_button(
                    p,
                    "tab-brief",
                    "Brief",
                    panel.tab == Tab::Brief,
                    |m| {
                        m.tab = Tab::Brief;
                    },
                )),
        )
        .child(
            IconButton::new(&CLOSE_SMALL)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label("Close")
                .on_press(|m: &mut LivePanel| m.close_assistant())
                .build(p.k)
                .key("live-close"),
        );

    let body = match panel.tab {
        Tab::Live => live_tab(panel, p),
        Tab::Brief => brief_tab(panel, p),
    };

    glass_card(p, "live-main-card")
        .child(header)
        .child(divider(p))
        .child(body)
}

fn tab_button(
    p: Paint,
    key: &'static str,
    label: &'static str,
    active: bool,
    on_press: impl Fn(&mut LivePanel) + 'static,
) -> El {
    let mut tab = row()
        .key(key)
        .h(26.0)
        .px(10.0)
        .radius(CAPSULE.inner(6.0))
        .center_y()
        .role("tab")
        .label(label)
        .cursor(Cursor::Pointer)
        .child(
            text(label)
                .font(if active { p.k.ty.ui_medium } else { p.k.ty.ui })
                .color(if active { p.text() } else { p.muted() }),
        )
        .on_press(on_press);
    if active {
        tab = tab.fill(p.text().alpha(0.11));
    } else {
        tab = tab.hover(p.text().alpha(0.06));
    }
    tab
}

fn live_tab(panel: &LivePanel, p: Paint) -> El {
    let mut feed = col()
        .key("live-feed")
        .px(12.0)
        .py(10.0)
        .gap(10.0)
        .max_h(FEED_MAX_HEIGHT)
        .scroll(ScrollSpec { stick_bottom: true });

    if panel.snapshot.cards.is_empty() && panel.snapshot.streaming_ask.is_none() {
        feed = feed.child(
            text("Listening for math, CRM context, prior notes, and research topics…")
                .key("live-empty")
                .font(p.k.ty.text_small)
                .color(p.faint())
                .wrap(),
        );
    } else {
        for card in &panel.snapshot.cards {
            let rated = panel.feedback_by_seq.get(&card.seq).copied();
            feed = feed.child(card_row(card, rated, p));
        }
        if let Some(streaming) = &panel.snapshot.streaming_ask {
            feed = feed.child(streaming_ask_row(streaming, p));
        }
    }

    if let Some(error) = &panel.snapshot.error {
        feed = feed.child(
            text(error.clone())
                .key("live-error")
                .font(p.k.ty.text_xsmall)
                .color(p.warning())
                .wrap(),
        );
    }

    let mut content = col().key("live-tab-body").child(feed);

    if !panel.snapshot.active_tasks.is_empty() {
        content = content.child(divider(p));
        let mut tasks = col().key("live-tasks").px(12.0).py(8.0).gap(6.0);
        for task in &panel.snapshot.active_tasks {
            let task_id = task.id.clone();
            let status_label = if task.status == "stabilizing" {
                "Watching"
            } else {
                "Running"
            };
            tasks = tasks.child(
                row()
                    .key(format!("task-{}", task.id))
                    .gap(8.0)
                    .center_y()
                    .child(status_dot(p.accent()))
                    .child(
                        text(format!("Slippy · {} ({status_label})", task.topic))
                            .font(p.k.ty.text_xsmall)
                            .color(p.muted())
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        Button::new("Cancel")
                            .variant(ButtonVariant::GhostMuted)
                            .control_size(ControlSize::Small)
                            .on_press(move |_: &mut LivePanel| {
                                live::cancel_task(task_id.clone());
                            })
                            .build(p.k)
                            .key(format!("task-cancel-{}", task.id)),
                    ),
            );
        }
        content = content.child(tasks);
    }

    content = content.child(divider(p)).child(composer_row(panel, p));
    content
}

fn streaming_ask_row(streaming: &StreamingAsk, p: Paint) -> El {
    let mut item = col().key("live-card-streaming").gap(4.0);
    if !streaming.question.is_empty() {
        item = item.child(
            row()
                .key("live-streaming-header")
                .gap(8.0)
                .center_y()
                .child(status_dot(p.accent()))
                .child(
                    text(streaming.question.clone())
                        .font(p.k.ty.text_xsmall)
                        .color(p.faint())
                        .max_lines(2)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }
    let body_text = if streaming.text.is_empty() {
        "Thinking…".to_owned()
    } else {
        streaming.text.clone()
    };
    item.child(
        text(body_text)
            .key("live-streaming-text")
            .font(p.k.ty.text_small)
            .color(if streaming.text.is_empty() {
                p.muted()
            } else {
                p.text()
            })
            .wrap(),
    )
}

fn card_row(card: &LiveCard, rated: Option<bool>, p: Paint) -> El {
    let seq = card.seq;
    let feedback_controls = row()
        .key(format!("card-fb-{seq}"))
        .gap(4.0)
        .center_y()
        .child(feedback_chip(
            p,
            format!("card-up-{seq}"),
            "Helpful",
            rated == Some(true),
            move |m| m.rate_card(seq, true),
        ))
        .child(feedback_chip(
            p,
            format!("card-dn-{seq}"),
            "Skip",
            rated == Some(false),
            move |m| m.rate_card(seq, false),
        ));

    let mut item = col().key(format!("live-card-{seq}")).gap(4.0);
    if matches!(card.kind, CardKind::PdfReady) {
        item = item.child(
            text("Brief ready")
                .font(p.k.ty.text_xsmall)
                .color(p.success()),
        );
    }
    if let Some(question) = &card.question {
        item = item.child(
            text(question.clone())
                .font(p.k.ty.text_xsmall)
                .color(if matches!(card.kind, CardKind::Finding) {
                    p.success()
                } else {
                    p.faint()
                })
                .max_lines(2)
                .wrap(),
        );
    }
    item = item.child(
        text(card.text.clone())
            .font(p.k.ty.text_small)
            .color(p.text())
            .wrap(),
    );

    let mut footer = row()
        .key(format!("card-ft-{seq}"))
        .center_y()
        .justify_between()
        .gap(6.0);
    if !card.sources.is_empty() {
        footer = footer.child(
            text(card.sources.join(" · "))
                .font(p.k.ty.text_xsmall)
                .color(p.faint())
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    } else {
        footer = footer.child(el().grow(1.0));
    }
    footer = footer.child(feedback_controls);
    item.child(footer)
}

fn feedback_chip(
    p: Paint,
    key: String,
    label: &'static str,
    selected: bool,
    on_press: impl Fn(&mut LivePanel) + 'static,
) -> El {
    let mut chip = row()
        .key(key)
        .h(18.0)
        .px(6.0)
        .radius(4.0)
        .center_y()
        .role("button")
        .label(label)
        .cursor(Cursor::Pointer)
        .child(text(label).font(p.k.ty.text_xsmall).color(if selected {
            p.text()
        } else {
            p.faint()
        }))
        .on_press(on_press);
    if selected {
        chip = chip.fill(p.text().alpha(0.14));
    } else {
        chip = chip.hover(p.text().alpha(0.08));
    }
    chip
}

fn composer_row(panel: &LivePanel, p: Paint) -> El {
    let can_ask = !panel.draft.text.trim().is_empty() && !panel.snapshot.asking;
    let field = text_input(&panel.draft, p.k.ty.text_small)
        .key("live-ask-input")
        .w_full()
        .color(p.text())
        .placeholder("Ask about the call or send to Slippy…", p.faint())
        .caret(p.text(), p.k.selection())
        .label("Ask Slippy")
        .disabled(panel.snapshot.asking)
        .on_edit(|m: &mut LivePanel| &mut m.draft)
        .on_input_key(|m: &mut LivePanel, event: &KeyEvent, tx: &mut Tx| {
            if event.key == Key::Enter && event.mods == rune::Mods::default() {
                if !tx.key_repeat() {
                    m.submit_ask();
                }
                return true;
            }
            false
        });

    let ask_btn = Button::new(if panel.snapshot.asking { "…" } else { "Ask" })
        .variant(if can_ask {
            ButtonVariant::Contrast
        } else {
            ButtonVariant::Neutral
        })
        .control_size(ControlSize::Small)
        .disabled(!can_ask)
        .on_press(|m: &mut LivePanel| m.submit_ask())
        .build(p.k)
        .key("live-ask-submit");

    row()
        .key("live-composer")
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .child(col().grow(1.0).shrink().min_w(0.0).py(2.0).child(field))
        .child(ask_btn)
}

fn brief_tab(panel: &LivePanel, p: Paint) -> El {
    let mut body = col()
        .key("live-brief-body")
        .px(12.0)
        .py(10.0)
        .gap(8.0)
        .max_h(BRIEF_MAX_HEIGHT)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if panel.snapshot.prep_loading && panel.snapshot.prep.is_none() {
        body = body.child(
            text("Loading pre-call brief…")
                .font(p.k.ty.text_small)
                .color(p.faint()),
        );
    } else if let Some(prep) = &panel.snapshot.prep {
        if prep.kind == "impromptu" || prep.bullets.is_empty() {
            let msg = prep
                .empty_reason
                .as_deref()
                .unwrap_or("Impromptu call. No pre-call brief.");
            body = body.child(
                row()
                    .key("brief-impromptu-row")
                    .center_y()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        text(msg)
                            .font(p.k.ty.text_small)
                            .color(p.muted())
                            .grow(1.0)
                            .min_w(0.0)
                            .wrap(),
                    )
                    .child(
                        Button::new("Refresh")
                            .variant(ButtonVariant::GhostMuted)
                            .control_size(ControlSize::Small)
                            .on_press(|_: &mut LivePanel| live::refresh_prep())
                            .build(p.k)
                            .key("brief-refresh"),
                    ),
            );
        } else {
            body = body.child(
                row()
                    .key("brief-title-row")
                    .center_y()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        text(prep.title.clone())
                            .font(p.k.ty.ui_medium)
                            .color(p.text())
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        Button::new("Refresh")
                            .variant(ButtonVariant::GhostMuted)
                            .control_size(ControlSize::Small)
                            .on_press(|_: &mut LivePanel| live::refresh_prep())
                            .build(p.k)
                            .key("brief-refresh"),
                    ),
            );
            for (idx, bullet) in prep.bullets.iter().enumerate() {
                body = body.child(
                    col()
                        .key(format!("brief-b-{idx}"))
                        .gap(2.0)
                        .child(
                            text(bullet.section.clone())
                                .font(p.k.ty.text_xsmall)
                                .color(p.faint()),
                        )
                        .child(
                            text(bullet.text.clone())
                                .font(p.k.ty.text_small)
                                .color(p.text())
                                .wrap(),
                        ),
                );
            }
        }
    } else {
        body = body.child(
            row()
                .key("brief-missing-row")
                .center_y()
                .justify_between()
                .child(
                    text("Impromptu call. No pre-call brief.")
                        .font(p.k.ty.text_small)
                        .color(p.faint()),
                )
                .child(
                    Button::new("Load brief")
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Small)
                        .on_press(|_: &mut LivePanel| live::refresh_prep())
                        .build(p.k)
                        .key("brief-load"),
                ),
        );
    }

    body
}

fn transcript_card(panel: &LivePanel, p: Paint) -> El {
    let header = row()
        .key("live-transcript-header")
        .px(12.0)
        .py(6.0)
        .center_y()
        .justify_between()
        .child(
            text("LIVE TRANSCRIPT")
                .font(p.k.ty.text_xsmall)
                .color(p.faint()),
        )
        .child(
            IconButton::new(&CLOSE_SMALL)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label("Close transcript")
                .on_press(|m: &mut LivePanel| m.close_transcript())
                .build(p.k)
                .key("live-transcript-close"),
        );

    let mut lines = col()
        .key("live-transcript-lines")
        .px(12.0)
        .py(8.0)
        .gap(5.0)
        .max_h(TRANSCRIPT_MAX_HEIGHT)
        .scroll(ScrollSpec { stick_bottom: true });

    if panel.entries.is_empty() {
        lines = lines.child(
            text("Waiting for speech…")
                .font(p.k.ty.text_xsmall)
                .color(p.faint()),
        );
    } else {
        for (i, entry) in panel.entries.iter().enumerate() {
            let speaker = match entry.source {
                MeetingSource::Microphone => "You".to_owned(),
                MeetingSource::System => match entry.speaker {
                    Some(ref id) => format!("Speaker {id}"),
                    None => "Remote".to_owned(),
                },
            };
            let secs = entry.start_ms / 1_000;
            let ts = format!("{:02}:{:02}", secs / 60, secs % 60);
            lines = lines.child(
                text(format!("{ts} {speaker}: {}", entry.text.trim()))
                    .key(format!("live-tr-{i}"))
                    .font(p.k.ty.text_xsmall)
                    .color(p.muted())
                    .wrap(),
            );
        }
    }

    glass_card(p, "live-transcript-card")
        .child(header)
        .child(divider(p))
        .child(lines)
}
