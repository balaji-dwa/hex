//! Fixtures for snapshots and tests: the named starting states `--scene`
//! opens.

use super::*;
use onboarding_kit::scenes::{FirstRun, first_run, mac_first_run};

/// A named starting state for `--scene`.
pub(super) type Scene = (&'static str, fn(&mut Ui));

mod settings;
use settings::SETTINGS;

pub(super) const SCENES: &[Scene] = &{
    let mut all = [SETTINGS[0]; SETTINGS.len() + PANES.len()];
    let mut i = 0;
    while i < all.len() {
        all[i] = if i < SETTINGS.len() {
            SETTINGS[i]
        } else {
            PANES[i - SETTINGS.len()]
        };
        i += 1;
    }
    all
};

const PANES: &[Scene] = &[
    ("meetings", |ui| {
        *ui = mac_fixture();
        ui.pane = Pane::Meetings;
    }),
    ("meetings-settings", |ui| {
        *ui = mac_fixture();
        ui.meetings.view = meetings::View::Settings;
        ui.pane = Pane::Meetings;
        calls_fixture(ui, false);
    }),
    // The Calls sheet: Ask each time for every call, Slack huddles
    // recording automatically, a website not offered, and the calls Hex
    // has seen, newest first.
    ("meetings-calls", |ui| {
        *ui = mac_fixture();
        ui.meetings.view = meetings::View::Settings;
        ui.pane = Pane::Meetings;
        calls_fixture(ui, true);
    }),
    // Before Hex has seen a call or saved an answer.
    ("meetings-calls-empty", |ui| {
        *ui = mac_fixture();
        ui.meetings.view = meetings::View::Settings;
        ui.pane = Pane::Meetings;
        ui.settings.meetings.providers.clear();
        calls::fixture(ui, Vec::new(), CALLS_NOW_MS, true);
    }),
    // Summaries' picker open: Off, On this Mac, OpenCode, each saying what
    // it does; then with Apple Intelligence off, On this Mac kept, disabled,
    // with the fix.
    ("meetings-summaries", |ui| {
        *ui = mac_fixture();
        ui.meetings.view = meetings::View::Settings;
        ui.pane = Pane::Meetings;
        ui.open = Some(Menu::Pick("meeting-summaries"));
    }),
    ("meetings-summaries-unavailable", |ui| {
        *ui = mac_fixture();
        ui.platform.notes = platform::NotesAvailability::NotEnabled;
        ui.meetings.view = meetings::View::Settings;
        ui.pane = Pane::Meetings;
        ui.open = Some(Menu::Pick("meeting-summaries"));
    }),
    // Summaries set to OpenCode: its model nested under it, then with
    // OpenCode not running, the saved model kept.
    ("meetings-summary-model", |ui| {
        summary_model_scene(ui, models::Models::fixture())
    }),
    ("meetings-summary-model-not-running", |ui| {
        summary_model_scene(ui, models::Models::fixture_not_running())
    }),
    // System Audio not yet allowed: tap Allow to wait, again to grant.
    ("meetings-allow", |ui| {
        *ui = mac_fixture();
        ui.platform.system_audio = false;
        ui.meetings.view = meetings::View::Settings;
        ui.pane = Pane::Meetings;
    }),
    ("meetings-calendar", |ui| {
        *ui = mac_fixture();
        ui.settings.meetings.calendar.connected = true;
        ui.settings.meetings.calendar.excluded_calendars = vec!["birthdays".into()];
        ui.platform.calendar = platform::CalendarView::preview();
        ui.meetings.view = meetings::View::Settings;
        ui.pane = Pane::Meetings;
    }),
    ("meetings-calendar-denied", |ui| {
        *ui = mac_fixture();
        ui.platform.calendar.access = crate::calendar::CalendarAccess::Denied;
        ui.meetings.view = meetings::View::Settings;
        ui.pane = Pane::Meetings;
    }),
    // Setup before anything is chosen: System audio to allow, Ask each
    // time, and Calendar to connect.
    ("meetings-off", |ui| {
        *ui = mac_fixture();
        ui.settings.meetings.enabled = false;
        ui.platform.system_audio = false;
        ui.pane = Pane::Meetings;
    }),
    // Setup with System audio allowed and Calendar connected, its
    // reminder offered beneath.
    ("meetings-setup-ready", |ui| {
        *ui = mac_fixture();
        ui.settings.meetings.enabled = false;
        ui.settings.meetings.calendar.connected = true;
        ui.platform.calendar = platform::CalendarView::preview();
        ui.pane = Pane::Meetings;
    }),
    ("meetings-recording", |ui| {
        *ui = mac_fixture();
        ui.meetings.select("preview-live".into());
        ui.pane = Pane::Meetings;
    }),
    ("meetings-actions", |ui| {
        *ui = mac_fixture();
        ui.open = Some(Menu::MeetingActions);
        ui.pane = Pane::Meetings;
    }),
    ("meetings-delete", |ui| {
        *ui = mac_fixture();
        ui.meetings.delete_armed = Some("preview-notes".into());
        ui.pane = Pane::Meetings;
    }),
    // Delete transcript lines: two saved turns checked, the bar asking,
    // then its one confirmation.
    ("meetings-select", |ui| {
        *ui = mac_fixture();
        ui.meetings.selection.select_lines(&[
            crate::meeting::TranscriptEntryKey {
                source: crate::meeting::MeetingSource::System,
                start_ms: 1_000,
                end_ms: 2_000,
            },
            crate::meeting::TranscriptEntryKey {
                source: crate::meeting::MeetingSource::Microphone,
                start_ms: 9_000,
                end_ms: 10_000,
            },
        ]);
        ui.pane = Pane::Meetings;
    }),
    ("meetings-select-confirm", |ui| {
        *ui = mac_fixture();
        ui.meetings.selection.select_lines(&[
            crate::meeting::TranscriptEntryKey {
                source: crate::meeting::MeetingSource::System,
                start_ms: 1_000,
                end_ms: 2_000,
            },
            crate::meeting::TranscriptEntryKey {
                source: crate::meeting::MeetingSource::Microphone,
                start_ms: 9_000,
                end_ms: 10_000,
            },
        ]);
        ui.meetings.selection.delete_armed = true;
        ui.pane = Pane::Meetings;
    }),
    ("meetings-rename", |ui| {
        *ui = mac_fixture();
        ui.meetings.renaming = Some("preview-notes".into());
        ui.meetings.rename = TextEdit::new("Arcade launch plan");
        ui.pane = Pane::Meetings;
    }),
    // Labs › Meeting tags: the list filtered to one tag, and the selected
    // recording's tag editor suggesting a tag from another recording.
    ("meetings-tags", |ui| {
        *ui = mac_fixture();
        ui.settings.labs.meeting_tags = true;
        ui.meetings.tag_filter = Some("Anomaly Arcade".into());
        ui.meetings.tagging = Some("preview-notes".into());
        ui.meetings.tag_draft = TextEdit::new("De");
        ui.pane = Pane::Meetings;
    }),
    ("meetings-failed", |ui| {
        *ui = mac_fixture();
        ui.meetings.select("preview-failed".into());
        ui.pane = Pane::Meetings;
    }),
    ("meetings-chapters", |ui| {
        *ui = mac_fixture();
        ui.meetings = meetings::MeetingsPane::chapters_fixture();
        ui.pane = Pane::Meetings;
    }),
    ("meetings-audio-off", |ui| {
        *ui = mac_fixture();
        ui.platform.system_audio = false;
        ui.pane = Pane::Meetings;
    }),
    ("meetings-off-sidebar", |ui| {
        *ui = mac_fixture();
        ui.settings.meetings.enabled = false;
        ui.pane = Pane::Meetings;
    }),
    ("meetings-empty", |ui| {
        *ui = mac_fixture();
        ui.meetings = meetings::MeetingsPane::default();
        ui.pane = Pane::Meetings;
    }),
    #[cfg(hex_capture)]
    ("mac-scrawl-off", |ui| scrawl_fixture(ui, false, |_| {})),
    #[cfg(hex_capture)]
    ("mac-scrawl", |ui| scrawl_fixture(ui, true, |_| {})),
    #[cfg(hex_capture)]
    ("mac-routing-rules", |ui| {
        scrawl_fixture(ui, true, |_| {});
        scrawl::routing_rules::fixture(ui, true, false);
    }),
    #[cfg(hex_capture)]
    ("mac-routing-add", |ui| {
        scrawl_fixture(ui, true, |_| {});
        scrawl::routing_rules::fixture(ui, true, true);
    }),
    #[cfg(hex_capture)]
    ("mac-scrawl-open", |ui| {
        scrawl_fixture(ui, true, |_| {});
        ui.advanced.push(Pane::Annotate);
        ui.settings.labs.annotate_replay = true;
    }),
    #[cfg(hex_capture)]
    ("mac-scrawl-running", |ui| {
        scrawl_fixture(ui, true, |view| view.scrawl_running = true)
    }),
    #[cfg(hex_capture)]
    ("mac-scrawl-permission", |ui| {
        scrawl_fixture(ui, true, |view| view.screen_recording = false)
    }),
    #[cfg(hex_capture)]
    ("mac-scrawl-restart", |ui| {
        scrawl_fixture(ui, true, |view| {
            view.screen_recording = false;
            view.screen_needs_restart = true;
        })
    }),
    // Labs › Install agent skill from Annotate: every agent state, the
    // copyable skills command, and the Command-line tool.
    #[cfg(hex_capture)]
    ("mac-scrawl-agents", |ui| {
        scrawl_fixture(ui, true, |_| {});
        ui.settings.labs.annotate_agent_install = true;
        ui.agents = scrawl::Agents::fixture();
    }),
    ("mac-voice-filter", |ui| {
        *ui = mac_fixture();
        ui.pane = Pane::VoiceFilter;
    }),
    ("mac-voice-filter-muted", |ui| {
        *ui = mac_fixture();
        ui.platform.tuning.mode = crate::audio::voice_filter::VoiceFilterMode::Muted;
        ui.platform.demo = Some(fun::preview_demo(
            false,
            Some(crate::audio::hex_microphone::DemoPlaybackTrack::Effect(
                crate::audio::voice_filter::VoiceFilterMode::Robot,
            )),
        ));
        ui.pane = Pane::VoiceFilter;
    }),
    ("mac-voice-filter-driver-missing", |ui| {
        *ui = mac_fixture();
        if let Some(driver) = &mut ui.platform.hex_microphone {
            driver.driver_bundle_installed = false;
            driver.driver_loaded = false;
            driver.mic_in_use = false;
            driver.sink_streaming = false;
            driver.installed_version = None;
            driver.active_apps.clear();
        }
        if let Some(demo) = &mut ui.platform.demo {
            demo.has_recording = false;
        }
        ui.pane = Pane::VoiceFilter;
    }),
    ("voice-filter", |ui| {
        *ui = fixture(DesktopShortcuts::Commands);
        ui.platform = platform::PlatformState::preview(platform::Capabilities::LINUX);
        ui.host = platform::PlatformHost::Fixture(Vec::new());
        ui.settings.experimental.hex_microphone = true;
        ui.pane = Pane::VoiceFilter;
    }),
    ("voice-filter-unavailable", |ui| {
        *ui = fixture(DesktopShortcuts::Commands);
        ui.platform = platform::PlatformState::preview(platform::Capabilities::LINUX);
        ui.host = platform::PlatformHost::Fixture(Vec::new());
        if let Some(source) = &mut ui.platform.hex_microphone {
            source.driver_loaded = false;
            source.action_state = crate::audio::hex_microphone::DriverActionState::Failed(
                "pw-cat was not found; Hex Microphone needs PipeWire".into(),
            );
        }
        ui.settings.experimental.hex_microphone = true;
        ui.pane = Pane::VoiceFilter;
    }),
    ("mac-hud-lab", |ui| {
        *ui = mac_fixture();
        ui.platform.developer = true;
        ui.pane = Pane::HudLab;
    }),
    ("mac-labs", labs_with_some_on),
    #[cfg(target_os = "macos")]
    ("slippy-hud", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::fixture(false));
    }),
    #[cfg(target_os = "macos")]
    ("slippy-hud-peek", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::fixture(true));
    }),
    #[cfg(target_os = "macos")]
    ("mac-slippy-hold", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::capture_fixture("mac-slippy-hold"));
    }),
    #[cfg(target_os = "macos")]
    ("mac-slippy-ribbon", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::capture_fixture("mac-slippy-ribbon"));
    }),
    #[cfg(target_os = "macos")]
    ("mac-slippy-inking", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::capture_fixture("mac-slippy-inking"));
    }),
    #[cfg(target_os = "macos")]
    ("mac-slippy-undo", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::capture_fixture("mac-slippy-undo"));
    }),
    #[cfg(target_os = "macos")]
    ("mac-slippy-chat-show", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::capture_fixture("mac-slippy-chat-show"));
    }),
    // Where hex://labs/live-text lands: its group's chip.
    ("mac-labs-link", |ui| {
        *ui = mac_fixture();
        ui.labs_open = true;
        ui.lab_store.group = Some(crate::labs::Feature::LiveText.group());
    }),
    ("mac-labs-on", |ui| {
        labs_with_some_on(ui);
        ui.lab_store.tab = labs::Tab::On;
    }),
    ("mac-labs-category", |ui| {
        labs_with_some_on(ui);
        ui.lab_store.group = Some(crate::labs::Group::Shortcuts);
    }),
    ("mac-labs-search", |ui| {
        labs_with_some_on(ui);
        ui.lab_store.search = rune::TextEdit::new("paste".to_string());
    }),
    // A lab's own settings on its card while it's on.
    ("mac-labs-settings", |ui| {
        labs_with_some_on(ui);
        ui.settings.labs.unload_idle = true;
        ui.lab_store.group = Some(crate::labs::Feature::UnloadIdle.group());
    }),
    // Labs › Screenshots' card while on (macOS only: elsewhere the lab has
    // no row).
    ("mac-labs-screenshots", |ui| {
        labs_with_some_on(ui);
        ui.settings.labs.screenshots = true;
        ui.lab_store.group = Some(crate::labs::Feature::Screenshots.group());
    }),
    // Labs › YOLO mode's card while on, limited to two apps.
    ("mac-labs-yolo-mode", |ui| {
        labs_with_some_on(ui);
        ui.settings.labs.yolo_mode = true;
        ui.settings.labs.yolo_mode_apps = vec!["Messages".into(), "Slack".into()];
        crate::labs::apply(&ui.settings.labs);
        ui.lab_store.search = rune::TextEdit::new("YOLO".to_owned());
    }),
    // Labs › Backup microphone's card while on, with a backup chosen, and
    // again with its menu open.
    ("mac-labs-backup-microphone", backup_microphone_lab),
    ("mac-labs-backup-microphone-picker", |ui| {
        backup_microphone_lab(ui);
        ui.open = Some(Menu::Pick("backup-microphone"));
    }),
    // The same card with its Only in picker open over the cards below.
    ("mac-labs-yolo-mode-picker", |ui| {
        labs_with_some_on(ui);
        ui.settings.labs.yolo_mode = true;
        ui.settings.labs.yolo_mode_apps = vec!["Slack".into()];
        crate::labs::apply(&ui.settings.labs);
        ui.lab_store.group = Some(crate::labs::Feature::YoloMode.group());
        modes::fixture_catalog(ui);
        ui.modes.picker_target = modes::PickerTarget::YoloMode;
        ui.modes.application_picker_open = true;
    }),
    // Labs › Transcribe dropped audio: a file Hex reads held over the window,
    // and one file at 42% with two behind it.
    ("drop-hover", |ui| {
        *ui = portal_fixture();
        ui.settings.labs.drop_transcribe = true;
        crate::labs::apply(&ui.settings.labs);
        ui.drop =
            drop_transcribe::DropTranscribe::fixture_dragging(drop_transcribe::Drag::Accepted);
    }),
    ("drop-running", |ui| {
        *ui = portal_fixture();
        ui.settings.labs.drop_transcribe = true;
        crate::labs::apply(&ui.settings.labs);
        ui.drop = drop_transcribe::DropTranscribe::fixture_running();
    }),
    // Its own card while on: the button that opens the file dialog, for the
    // desktops that report no file drags.
    ("mac-labs-drop-transcribe", |ui| {
        labs_with_some_on(ui);
        ui.settings.labs.drop_transcribe = true;
        ui.lab_store.group = Some(crate::labs::Feature::DropTranscribe.group());
    }),
    // Labs on Windows and Linux: only their OS's labs, groups holding a
    // lab that's on open.
    ("windows-labs", |ui| {
        *ui = fixture(DesktopShortcuts::Registered);
        ui.platform = platform::PlatformState::preview(platform::Capabilities::WINDOWS);
        ui.host = platform::PlatformHost::Fixture(Vec::new());
        ui.settings.paste_with_shift = true;
        ui.labs_open = true;
    }),
    ("linux-labs", |ui| {
        *ui = portal_fixture();
        ui.platform.caps = platform::Capabilities::LINUX;
        ui.settings.labs.skip_pauses = true;
        ui.settings.labs.typed_text = true;
        ui.labs_open = true;
    }),
    ("mac-production", |ui| {
        *ui = mac_fixture();
        ui.settings.meetings.enabled = false;
    }),
    ("mac-activity", |ui| {
        *ui = mac_fixture();
        ui.platform.developer = true;
        ui.activity = activity::ActivityPane::fixture();
        ui.pane = Pane::Activity;
    }),
    // Toggle's cancel shortcut under the shortcut mode, on its default
    // (Escape), and on Wayland, where the desktop binds it.
    ("toggle-cancel", |ui| {
        *ui = mac_fixture();
        ui.settings.shortcut_mode = crate::dictation::ShortcutMode::Toggle;
    }),
    ("portal-toggle-cancel", |ui| {
        *ui = portal_fixture();
        ui.settings.shortcut_mode = crate::dictation::ShortcutMode::Toggle;
    }),
    // Labs › Cancel in any mode: Hold shows the cancel row too, on the key
    // the person saved (issue 3399).
    ("hold-cancel", |ui| {
        *ui = mac_fixture();
        ui.settings.cancel_hotkey = HotkeyBinding {
            modifiers: HotkeyModifiers::default(),
            key: Some(HotkeyKey {
                code: 105,
                label: "F13".into(),
            }),
        };
        ui.settings.labs.cancel_any_mode = true;
    }),
    ("mac-settings-sides", |ui| {
        *ui = mac_fixture();
        ui.advanced = vec![Pane::General];
        ui.settings.dictation_hotkey = HotkeyBinding {
            modifiers: HotkeyModifiers {
                option: Some(crate::app_settings::ModifierSide::Left),
                ..HotkeyModifiers::default()
            },
            key: None,
        };
    }),
    // The first run on macOS: setting up Hex, each permission state, the
    // practice game, and Hex is ready.
    ("mac-onboarding", |ui| {
        mac_first_run(ui, onboarding::MacStep::Setup, Page::Download)
    }),
    ("mac-onboarding-permissions", |ui| {
        mac_first_run(ui, onboarding::MacStep::Setup, Page::Permissions)
    }),
    ("mac-onboarding-denied", |ui| {
        mac_first_run(ui, onboarding::MacStep::SetupDenied, Page::Permissions)
    }),
    ("mac-onboarding-stale", |ui| {
        mac_first_run(ui, onboarding::MacStep::SetupStale, Page::Permissions)
    }),
    ("mac-onboarding-restart", |ui| {
        mac_first_run(ui, onboarding::MacStep::SetupRestart, Page::Permissions)
    }),
    ("mac-onboarding-waiting", |ui| {
        mac_first_run(ui, onboarding::MacStep::SetupWaiting, Page::Waiting)
    }),
    ("mac-onboarding-sketch", |ui| {
        mac_first_run(ui, onboarding::MacStep::SetupWaiting, Page::Waiting);
        onboarding_kit::sketch_fixture(ui, 11.0);
    }),
    ("mac-onboarding-try", |ui| {
        mac_first_run(ui, onboarding::MacStep::TryIt, Page::Try)
    }),
    ("mac-onboarding-reopen", |ui| {
        mac_first_run(ui, onboarding::MacStep::TryItReopen, Page::Try)
    }),
    ("mac-onboarding-ready", |ui| {
        mac_first_run(ui, onboarding::MacStep::Done, Page::Ready)
    }),
    // After the practice's "Use tap to start".
    ("mac-onboarding-ready-tap", |ui| {
        *ui = mac_fixture();
        ui.settings.shortcut_mode = crate::dictation::ShortcutMode::Toggle;
        onboarding::mac_fixture(ui, onboarding::MacStep::Done);
        onboarding_kit::live::fixture(ui, Page::Ready);
    }),
];

/// The Annotate pane with captures `enabled`, a 3-day video retention, and
/// `adjust` applied to what the host shows.
#[cfg(hex_capture)]
fn scrawl_fixture(ui: &mut Ui, enabled: bool, adjust: fn(&mut platform::ScrawlView)) {
    *ui = mac_fixture();
    ui.settings.capture.enabled = enabled;
    ui.settings.capture.media_days = Some(3);
    let mut view = platform::ScrawlView::preview();
    adjust(&mut view);
    ui.platform.scrawl = Some(view);
    ui.captures.view = scrawl::View::Settings;
    ui.pane = Pane::Annotate;
}

/// The Paste Last picker's History (macOS): the mixed History over fixture
/// dictations and captures, as the pane draws it.
#[cfg(all(target_os = "macos", hex_capture))]
fn unified_history(ui: &mut Ui) {
    *ui = mac_fixture();
    ui.settings.capture.enabled = true;
    ui.settings.labs.screenshots = true;
    ui.history = history::HistoryPane::fixture();
    ui.history.unified.enabled = true;
    ui.history.reload(ui.settings.labs.history_stats);
    ui.captures = captures::CapturesPane::fixture();
    ui.pane = Pane::History;
}

/// Saturday, 21 November 2026, 12:00 UTC: the Calls fixtures' now.
const CALLS_NOW_MS: i64 = 1_795_262_400_000;

/// Calls Hex saw: Slack and Zoom with their catalog icons, Google Meet's
/// website, and one other website.
fn calls_fixture(ui: &mut Ui, open: bool) {
    use crate::meeting::seen_calls::SeenCall;
    let hour = 60 * 60 * 1000;
    let seen = |key: &str, label: &str, application: Option<&str>, ago: i64| SeenCall {
        key: key.into(),
        label: label.into(),
        application: application.map(Into::into),
        last_seen_ms: CALLS_NOW_MS - ago * hour,
    };
    modes::fixture_call_catalog(ui);
    calls::fixture(
        ui,
        vec![
            seen(
                "com.tinyspeck.slackmacgap",
                "Slack huddles",
                Some("com.tinyspeck.slackmacgap"),
                2,
            ),
            seen("us.zoom.xos", "Zoom", Some("us.zoom.xos"), 26),
            seen("meet.google.com", "Google Meet", None, 50),
            seen("calls.example.org", "calls.example.org", None, 24 * 9),
        ],
        CALLS_NOW_MS,
        open,
    );
}

pub(super) fn mac_fixture() -> Ui {
    let mut ui = fixture(DesktopShortcuts::Registered);
    ui.platform = platform::PlatformState::preview(platform::Capabilities::MACOS);
    ui.host = platform::PlatformHost::Fixture(Vec::new());
    ui.settings.dictation_hotkey = AppSettings::default().dictation_hotkey;
    ui.settings.paste_with_shift = false;
    ui.settings.meetings.enabled = true;
    ui.settings.meetings.summaries = crate::app_settings::MeetingSummaries::Mac;
    ui.settings.meetings.providers = vec![
        crate::app_settings::MeetingProviderChoice {
            key: "com.tinyspeck.slackmacgap".into(),
            label: "Slack huddles".into(),
            policy: crate::app_settings::MeetingPolicy::AlwaysRecord,
        },
        crate::app_settings::MeetingProviderChoice {
            key: "example.com".into(),
            label: "example.com".into(),
            policy: crate::app_settings::MeetingPolicy::NeverOffer,
        },
    ];
    ui.settings.experimental.hex_microphone = true;
    ui.microphones = Ok(crate::audio::InputDevices {
        names: vec![
            "Alex Pods".into(),
            "MacBook Pro Microphone".into(),
            "Studio Display Microphone".into(),
        ],
        system_default: Some("Alex Pods".into()),
        default_is_hex_microphone: false,
        ..Default::default()
    });
    ui.meetings = meetings::MeetingsPane::fixture();
    ui.agent_card = agent_card::AgentCard::fixture(agent_card::Fixture::New);
    ui
}

/// Meetings › Settings with Summaries set to OpenCode, a model saved, and
/// `models` as the OpenCode catalog.
fn summary_model_scene(ui: &mut Ui, models: models::Models) {
    *ui = mac_fixture();
    ui.settings.meetings.summaries = crate::app_settings::MeetingSummaries::OpenCode;
    ui.settings.meetings.opencode_model = Some("anthropic/claude-sonnet-4-5".into());
    ui.models = models;
    ui.meetings.view = meetings::View::Settings;
    ui.pane = Pane::Meetings;
}

fn shortcut_row(ui: &mut Ui, capture: Capture) {
    *ui = mac_fixture();
    ui.settings.dictation_hotkey = HotkeyBinding {
        modifiers: HotkeyModifiers {
            option: Some(ModifierSide::Left),
            ..HotkeyModifiers::default()
        },
        key: None,
    };
    ui.capture = capture;
}

fn listening(message: Option<&'static str>, held: HotkeyModifiers) -> Capture {
    Capture::Listening {
        target: ShortcutTarget::Dictation,
        message,
        held,
    }
}

pub(super) fn portal_fixture() -> Ui {
    fixture(DesktopShortcuts::Portal(vec![
        DesktopGrantedShortcut {
            name: "Dictation".into(),
            trigger: Some("F12".into()),
            unconfirmed: false,
        },
        DesktopGrantedShortcut {
            name: "Paste last dictation".into(),
            trigger: Some("Ctrl+Alt+V".into()),
            unconfirmed: false,
        },
    ]))
}

/// Deterministic settings and service state matching a typical Wayland
/// desktop with the shortcuts portal.
pub(super) fn fixture(shortcuts: DesktopShortcuts) -> Ui {
    // English, unless a render names another language to check its copy in.
    let language = std::env::var("HEX_RENDER_LANGUAGE").unwrap_or_else(|_| "en".into());
    crate::desktop::i18n::apply(Some(&language));
    let settings = AppSettings {
        dictation_hotkey: HotkeyBinding {
            modifiers: HotkeyModifiers::default(),
            key: Some(HotkeyKey::named("f12")),
        },
        transcription: crate::transcription::models::TranscriptionSelection {
            model: TranscriptionModelId::ParakeetUnifiedEnglish,
            language: "en".into(),
        },
        paste_with_shift: true,
        ..AppSettings::default()
    };
    let mut ui = Ui::with(settings, Service::Fixture(Vec::new()));
    ui.platform.wayland = true;
    ui.models = models::Models::fixture();
    ui.picker.installed = Some(vec![TranscriptionModelId::ParakeetUnifiedEnglish]);
    ui.view = Some(ServiceView {
        listener: DesktopListenerSnapshot {
            running: true,
            warming: false,
            status: crate::desktop::host::ListenerStatus::Enabled,
            warning: None,
            notice: None,
            last_failure: None,
            shortcuts,
            shortcuts_configurable: false,
        },
        operation_error: None,
        transcription: DesktopTranscriptionSnapshot {
            downloaded_bytes: 0,
            error: None,
            preparation_stage: None,
            selection: ui.settings.transcription.clone(),
            preparing: None,
            backend: None,
        },
        update_status: DesktopUpdateStatus::Current,
        update_notes: None,
        update_blocked: None,
        editing: false,
    });
    ui
}

/// Labs with a few labs on: every store scene's fixture, so a lab reads
/// the same in each.
fn backup_microphone_lab(ui: &mut Ui) {
    labs_with_some_on(ui);
    ui.settings.labs.backup_microphone = true;
    ui.settings.labs.backup_microphone_device = Some("RODE NT-USB".into());
    ui.settings.microphone = Some("Wireless Mic Rx".into());
    ui.microphones = Ok(crate::audio::InputDevices {
        names: vec![
            "MacBook Pro Microphone".into(),
            "RODE NT-USB".into(),
            "Wireless Mic Rx".into(),
        ],
        system_default: Some("MacBook Pro Microphone".into()),
        ..Default::default()
    });
    ui.lab_store.search = rune::TextEdit::new("Backup".to_owned());
}

fn labs_with_some_on(ui: &mut Ui) {
    *ui = mac_fixture();
    for feature in [
        crate::labs::Feature::LiveText,
        crate::labs::Feature::SmartSpacing,
        crate::labs::Feature::TapOrHold,
    ] {
        feature.set(&mut ui.settings, true);
    }
    #[cfg(hex_capture)]
    {
        ui.platform.scrawl = Some(platform::ScrawlView::preview());
    }
    ui.labs_open = true;
}

/// General with Labs › Only my languages on, `model` on Auto, and English
/// and Spanish chosen.
fn auto_languages(ui: &mut Ui, model: TranscriptionModelId) {
    *ui = portal_fixture();
    ui.settings.labs.only_my_languages = true;
    ui.settings.labs.auto_languages = vec!["en".into(), "es".into()];
    ui.settings.transcription = crate::transcription::models::TranscriptionSelection {
        model,
        language: crate::transcription::models::AUTO_LANGUAGE.into(),
    };
    ui.picker.installed = Some(vec![model]);
}
