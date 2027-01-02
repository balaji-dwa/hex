//! Fixtures for snapshots and tests: the named starting states `--scene`
//! opens.

use super::*;

mod base_fixtures;
#[cfg(hex_live_knobs)]
mod knobs_preview;
mod lab_fixtures;
mod refined_nav;
pub(super) use self::base_fixtures::{fixture, mac_fixture, portal_fixture};
use find_popover::sidebar::scene as sidebar_search;
use lab_fixtures::{auto_languages, backup_microphone_lab, labs_with_some_on};
use lab_fixtures::{settings_current, settings_ready, settings_window};
use onboarding_kit::scenes::{FirstRun, first_run, mac_first_run};

mod calls_scene;
use calls_scene::{CALLS_NOW_MS, calls_fixture};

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
        ui.capture_folds.how_it_works = true;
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
    ("slippy-hud-rail", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::rail_fixture("slippy-hud-rail"));
    }),
    #[cfg(target_os = "macos")]
    ("slippy-hud-rail-flipped", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::rail_fixture("slippy-hud-rail-flipped"));
    }),
    #[cfg(target_os = "macos")]
    ("slippy-hud-new", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::rail_fixture("slippy-hud-new"));
    }),
    #[cfg(target_os = "macos")]
    ("mac-slippy-hold-thread", |ui| {
        *ui = mac_fixture();
        ui.slippy_hud_preview = Some(labs::slippy::hud::capture_fixture("mac-slippy-hold-thread"));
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
    #[cfg(target_os = "macos")]
    ("mac-slippy-reauth", |ui| {
        *ui = mac_fixture();
        ui.settings.labs.team_auth = true;
        ui.lab_store.team_auth.state = crate::team_auth::AuthState::NeedsReauth {
            last_email: Some("alex@dwa1.com".into()),
            reason: crate::team_auth::AuthError::Refresh.message().into(),
        };
        ui.pane = Pane::Slippy;
    }),
    ("mac-labs-refined", refined_nav::labs),
    ("mac-labs-refined-enabled", refined_nav::labs_enabled),
    ("meetings-refined", refined_nav::meetings),
    ("meetings-settings-refined", refined_nav::meetings_settings),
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
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-screenshots", labs::screenshots::scene),
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-capture-annotate", labs::screenshots::annotate_scene),
    // Unified Capture settings with every fold resting closed, then open.
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-capture", |ui| capture_fixture(ui, false)),
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-capture-expanded", |ui| capture_fixture(ui, true)),
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-capture-intro", |ui| capture::intro::scene(ui, false)),
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-capture-intro-v2", |ui| capture::intro::scene(ui, true)),
    #[cfg(hex_capture)]
    ("linux-capture-intro", |ui| {
        capture::intro::scene_portable(ui, platform::Os::Linux)
    }),
    ("mac-picker-console", |ui| {
        *ui = mac_fixture();
        picker::remote::fixture(ui);
        ui.open_modal(Modal::RemoteDictation);
    }),
    ("mac-picker-console-device", |ui| {
        *ui = mac_fixture();
        picker::remote::fixture_device(ui);
        ui.open_modal(Modal::RemoteDictation);
    }),
    ("mac-general-console", |ui| {
        *ui = mac_fixture();
        picker::remote::fixture(ui);
    }),
    ("linux-picker-console", |ui| {
        *ui = portal_fixture();
        picker::remote::fixture(ui);
        ui.open_modal(Modal::RemoteDictation);
    }),
    ("mac-picker-remote-custom", |ui| {
        *ui = mac_fixture();
        picker::remote::fixture_custom(ui);
        ui.open_modal(Modal::RemoteDictation);
    }),
    (
        "mac-picker-remote-opencode-remote",
        picker::remote::fixture_opencode_remote_scene,
    ),
    // Labs › Screenshots' card while on (macOS only: elsewhere the lab has
    // no row).
    ("mac-labs-screenshots", |ui| {
        labs_with_some_on(ui);
        ui.settings.labs.capture = true;
        ui.lab_store.group = Some(crate::labs::Group::Annotate);
    }),
    ("mac-translate-missing", |ui| {
        *ui = mac_fixture();
        ui.translation_preview = Some(crate::translate::ResultView {
            source: "English".into(),
            target: "Japanese".into(),
            original: "Where is the train station?".into(),
            message: "Download both languages in System Settings → General → Language & Region → Translation Languages.".into(),
            ..Default::default()
        });
    }),
    ("mac-translate-result", |ui| {
        *ui = mac_fixture();
        ui.translation_preview = Some(crate::translate::ResultView {
            source: "English".into(),
            target: "Spanish".into(),
            original: "Where is the train station?".into(),
            translation: "¿Dónde está la estación de tren?".into(),
            ..Default::default()
        });
    }),
    // Labs › Translate's card while on: its shortcut, target language, and
    // spoken translation.
    ("mac-labs-translate", |ui| {
        labs_with_some_on(ui);
        ui.settings.labs.translate = true;
        ui.lab_store.search = rune::TextEdit::new("Translate".to_owned());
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
    #[cfg(hex_capture)]
    ("windows-labs-recording", |ui| {
        recording_fixture(ui, platform::Capabilities::WINDOWS)
    }),
    #[cfg(hex_capture)]
    ("linux-labs-recording", |ui| {
        recording_fixture(ui, platform::Capabilities::LINUX)
    }),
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

/// Unified Capture settings with every fold resting closed, or all open.
#[cfg(all(target_os = "macos", hex_capture))]
fn capture_fixture(ui: &mut Ui, expanded: bool) {
    *ui = mac_fixture();
    ui.platform.scrawl = Some(platform::ScrawlView::preview());
    ui.settings.labs.capture = true;
    ui.settings.screenshots.intro_seen = true;
    ui.settings.capture.enabled = true;
    ui.pane = Pane::Capture;
    if expanded {
        ui.capture_folds.direct_shortcuts = true;
        ui.capture_folds.picker_window = true;
        ui.capture_folds.how_it_works = true;
    }
}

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
    ui.pane = Pane::Annotate;
}

/// The mixed History over fixture dictations and captures, as the pane draws it.
#[cfg(hex_capture)]
fn unified_history(ui: &mut Ui) {
    *ui = mac_fixture();
    ui.settings.labs.capture = true;
    ui.settings.capture.enabled = true;
    ui.history = history::HistoryPane::fixture();
    ui.history.unified.enabled = true;
    ui.history.reload(ui.settings.labs.history_stats);
    ui.captures = captures::CapturesPane::fixture();
    ui.pane = Pane::History;
}

pub(super) fn staged_update(hold: Option<sidebar_update::MeetingHold>) -> Ui {
    let mut ui = mac_fixture();
    ui.restart_hold = hold;
    if hold.is_some() {
        ui.settings.labs.modes_editor = true;
        #[cfg(hex_capture)]
        {
            ui.platform.scrawl = Some(platform::ScrawlView::preview());
        }
    }
    if let Some(view) = &mut ui.view {
        view.update_status = DesktopUpdateStatus::ReadyToRestart;
        view.update_notes = hold.map(|_| crate::desktop::host::UpdateNotes {
            items: vec![
                "Improve keyboard navigation".into(),
                "Fix shortcut labels".into(),
                "Update translations".into(),
            ],
            url: "https://anoma.ly/hex/dev".into(),
        });
    }
    ui
}

/// Meetings › Settings with Summaries set to OpenCode, a model saved, and the catalog.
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

/// Filter to one independent Lab; a replay can press Start and Stop without
/// touching the real listener, microphone, display, or output folder.
#[cfg(hex_capture)]
fn recording_fixture(ui: &mut Ui, caps: platform::Capabilities) {
    *ui = fixture(DesktopShortcuts::Registered);
    ui.platform = platform::PlatformState::preview(caps);
    ui.host = platform::PlatformHost::Fixture(Vec::new());
    ui.settings.labs.capture = true;
    ui.settings.capture.enabled = false;
    ui.settings.screenshots.record_hotkey = None;
    ui.settings.screenshots.folder = Some(
        if caps.os == platform::Os::Windows {
            r"C:\Videos\Hex"
        } else {
            "/home/demo/Videos/Hex"
        }
        .into(),
    );
    ui.labs_open = true;
    ui.lab_store.search = rune::TextEdit::new("screen recording".to_owned());
}
