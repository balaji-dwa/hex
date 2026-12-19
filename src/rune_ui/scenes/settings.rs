use super::*;

pub(super) const SETTINGS: &[Scene] = &[
    // The running service's real state, for headless snapshots and scripts
    // (`--snap`): waits for its first snapshot instead of drawing
    // "Connecting…" at virtual time zero.
    ("live", |ui| {
        // Reads the saved settings and the running Hex; writes neither.
        let settings = AppSettings::read().unwrap_or_default();
        crate::desktop::i18n::apply(settings.ui_language.as_deref());
        *ui = Ui::with(settings, Service::Fixture(Vec::new()));
        let mut backend = Backend::connect(Default::default(), Arc::new(|| {}));
        let deadline = Instant::now() + Duration::from_secs(5);
        while backend.state().is_none() && backend.error().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
            backend.refresh();
        }
        ui.service = Service::Live(Box::new(backend));
        poll(ui, 0.0, &mut Tx::default());
    }),
    ("portal", |ui| *ui = portal_fixture()),
    ("mac-planner", |ui| {
        *ui = mac_fixture();
        ui.settings.labs.planner = true;
        ui.pane = Pane::Planner;
    }),
    ("portal-mouse", |ui| {
        *ui = portal_fixture();
        ui.settings.dictation_hotkey = HotkeyBinding {
            modifiers: Default::default(),
            key: crate::app_settings::HotkeyKey::mouse(3),
        };
        if let Some(view) = &mut ui.view {
            view.listener.shortcuts =
                DesktopShortcuts::Portal(vec![crate::desktop::host::DesktopGrantedShortcut {
                    name: "Dictation".into(),
                    trigger: None,
                    unconfirmed: false,
                }]);
        }
    }),
    ("commands", |ui| *ui = fixture(DesktopShortcuts::Commands)),
    ("disabled", |ui| {
        *ui = portal_fixture();
        if let Some(view) = &mut ui.view {
            view.listener.running = false;
            view.listener.status = crate::desktop::host::ListenerStatus::Disabled;
        }
    }),
    ("capturing", |ui| {
        *ui = portal_fixture();
        ui.capture = Capture::Listening {
            target: ShortcutTarget::Dictation,
            message: None,
            held: Default::default(),
        };
    }),
    ("chinese", |ui| {
        *ui = portal_fixture();
        ui.settings.ui_language = Some("zh".into());
        crate::desktop::i18n::apply(Some("zh"));
    }),
    ("chinese-dictation", |ui| {
        *ui = portal_fixture();
        ui.settings.transcription = crate::transcription::models::TranscriptionSelection {
            model: TranscriptionModelId::Qwen3Asr06B,
            language: "zh".into(),
        };
        ui.picker.installed = Some(vec![TranscriptionModelId::Qwen3Asr06B]);
    }),
    // Labs › Only my languages: Whisper on Auto picks between English and
    // Spanish; the menu offers the rest of its languages.
    ("auto-languages", |ui| {
        auto_languages(ui, TranscriptionModelId::WhisperLargeV3Turbo)
    }),
    ("auto-languages-menu", |ui| {
        auto_languages(ui, TranscriptionModelId::WhisperLargeV3Turbo);
        ui.open = Some(Menu::Pick("auto-languages"));
    }),
    // Parakeet v3 takes no language, so the row says it blocks other alphabets.
    ("auto-languages-script", |ui| {
        auto_languages(ui, TranscriptionModelId::ParakeetV3)
    }),
    ("menus", |ui| {
        *ui = portal_fixture();
        ui.open = Some(Menu::Microphone);
        ui.microphones = Ok(crate::audio::InputDevices {
            names: vec!["Built-in Audio Analog Stereo".into(), "Shure MV7".into()],
            system_default: Some("Shure MV7".into()),
            default_is_hex_microphone: false,
            ..Default::default()
        });
    }),
    ("history", |ui| {
        *ui = portal_fixture();
        ui.history = history::HistoryPane::fixture();
        ui.pane = Pane::History;
    }),
    // Labs › Dictation stats: the Stats button with its dialog open, the
    // year heatmap, and the hourly strip.
    ("history-stats", |ui| {
        *ui = portal_fixture();
        ui.history = history::HistoryPane::fixture();
        ui.history.stats = Some(history::HistoryPane::fixture_stats());
        ui.history.usage = Some(history::HistoryPane::fixture_usage());
        ui.open_modal(Modal::HistoryStats);
        ui.settings.labs.history_stats = true;
        crate::labs::apply(&ui.settings.labs);
        ui.pane = Pane::History;
    }),
    // Labs › Stats on History: the dialog's six headline numbers as one
    // compact strip above History's list.
    ("history-stats-strip", |ui| {
        *ui = portal_fixture();
        ui.history = history::HistoryPane::fixture();
        ui.history.stats = Some(history::HistoryPane::fixture_stats());
        ui.history.usage = Some(history::HistoryPane::fixture_usage());
        ui.settings.labs.history_stats = true;
        ui.settings.labs.history_stats_strip = true;
        crate::labs::apply(&ui.settings.labs);
        ui.pane = Pane::History;
    }),
    // Two entries selected, with the card
    // that copies or deletes them.
    ("history-selection", |ui| {
        *ui = portal_fixture();
        ui.history = history::HistoryPane::fixture_selection();
        ui.pane = Pane::History;
    }),
    // Annotate's Captures tab with Labs › Screenshots on: a shot, a recording
    // with its words, and an older shot; and before any.
    #[cfg(hex_capture)]
    ("captures", |ui| {
        *ui = portal_fixture();
        ui.settings.capture.enabled = true;
        ui.settings.labs.screenshots = true;
        ui.platform.scrawl = Some(platform::ScrawlView::preview());
        ui.captures = captures::CapturesPane::fixture();
        ui.pane = Pane::Annotate;
    }),
    #[cfg(hex_capture)]
    ("captures-empty", |ui| {
        *ui = portal_fixture();
        ui.settings.capture.enabled = true;
        ui.settings.labs.screenshots = true;
        ui.platform.scrawl = Some(platform::ScrawlView::preview());
        ui.captures = captures::CapturesPane::fixture_empty();
        ui.pane = Pane::Annotate;
    }),
    // Annotate's default Annotations tab (without Labs › Screenshots).
    #[cfg(hex_capture)]
    ("mac-annotate", |ui| {
        *ui = mac_fixture();
        ui.settings.capture.enabled = true;
        ui.platform.scrawl = Some(platform::ScrawlView::preview());
        ui.captures = captures::CapturesPane::fixture();
        ui.pane = Pane::Annotate;
    }),
    ("history-empty", |ui| {
        *ui = portal_fixture();
        ui.history = history::HistoryPane::fixture_empty();
        ui.pane = Pane::History;
    }),
    // The Paste Last picker's History (macOS): dictations, annotations, screenshots
    // and recordings in one History, with its type filter, its search, and
    // its empty states. The unified pane has no golden: it exists only in
    // macOS builds, and goldens render on Linux.
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-history", |ui| {
        unified_history(ui);
        // The words a deliberate cancel kept: History-only, never pasted.
        ui.history.entries[2].cancelled = true;
    }),
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-history-filtered", |ui| {
        unified_history(ui);
        ui.history
            .unified
            .set_filter(history::unified::Filter::Annotations);
    }),
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-history-types", |ui| {
        unified_history(ui);
        ui.open = Some(Menu::Pick("history-type"));
    }),
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-history-capture", |ui| {
        unified_history(ui);
        ui.history.selected = None;
        ui.history.selection.clear();
        ui.history.unified.picked = ui.captures.entries.iter().find_map(|entry| match entry {
            captures::Listed::Annotated(annotation) => Some(annotation.bundle.clone()),
            captures::Listed::Saved(_) => None,
        });
    }),
    // The Paste Last picker a held Paste Last opens, centred over the
    // window as it is over the display: the newest row, a capture, selected
    // with its picture in the preview.
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-paste-picker", |ui| {
        *ui = mac_fixture();
        ui.paste_preview = paste_picker::Preview::capture();
    }),
    // A cleaned-up dictation selected: its whole text in the inspector,
    // with what it took and its Cleaned and Raw versions.
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-paste-picker-dictation", |ui| {
        *ui = mac_fixture();
        ui.paste_preview = paste_picker::Preview::dictation();
    }),
    // The same dictation on Raw: its transcript before processing.
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-paste-picker-raw", |ui| {
        *ui = mac_fixture();
        ui.paste_preview = paste_picker::Preview::raw();
    }),
    // Words typed over the list: only the rows that hold them, counted.
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-paste-picker-search", |ui| {
        *ui = mac_fixture();
        ui.paste_preview = paste_picker::Preview::search();
    }),
    // The Cancelled scope: words a cancel kept, and why they never pasted.
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-paste-picker-cancelled", |ui| {
        *ui = mac_fixture();
        ui.paste_preview = paste_picker::Preview::cancelled();
    }),
    // Words typed that no row holds: the empty state, and Escape clears.
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-paste-picker-empty", |ui| {
        *ui = mac_fixture();
        ui.paste_preview = paste_picker::Preview::empty();
    }),
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-history-empty", |ui| {
        unified_history(ui);
        ui.history.entries.clear();
        ui.captures.entries.clear();
    }),
    // A search with matches, as the store and the captures' own words
    // answer it.
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-history-search", |ui| {
        unified_history(ui);
        ui.history.search = rune::TextEdit::new("deploy".to_string());
        ui.history.entries.retain(|e| {
            e.final_text.to_lowercase().contains("deploy")
                || e.application.as_deref() == Some("Slack")
        });
        ui.captures.entries.clear();
    }),
    // A search with nothing to show: the list keeps its field and says so,
    // and no card stays open.
    #[cfg(all(target_os = "macos", hex_capture))]
    ("mac-history-search-empty", |ui| {
        unified_history(ui);
        ui.history.search = rune::TextEdit::new("quarterly budget".to_string());
        ui.history.selected = None;
        ui.history.selection.clear();
        ui.history.entries.clear();
        ui.captures.entries.clear();
    }),
    ("output", |ui| {
        *ui = portal_fixture();
        output::fixture(ui);
        ui.pane = Pane::Output;
    }),
    ("output-open", |ui| {
        *ui = portal_fixture();
        output::fixture(ui);
        ui.output.expanded = Some(0);
        ui.output.prompt_copied = true;
        ui.pane = Pane::Output;
    }),
    ("output-trust", |ui| {
        *ui = portal_fixture();
        output::trust_fixture(ui);
    }),
    ("output-empty", |ui| {
        *ui = portal_fixture();
        ui.pane = Pane::Output;
    }),
    // Labs › Dictation style on: its row sits above Every dictation.
    ("output-style", |ui| {
        *ui = portal_fixture();
        output::fixture(ui);
        ui.settings.labs.dictation_style = true;
        ui.settings.labs.dictation_style_choice = crate::app_settings::DictationStyle::Notes;
        ui.pane = Pane::Output;
    }),
    // Parakeet v3 on Auto doesn't say which language it heard:
    // Clean up what I say's switch shows off and disabled, and a note under
    // its card says why.
    ("output-cleanup-blocked", |ui| {
        *ui = portal_fixture();
        output::fixture(ui);
        ui.settings.transcription.model =
            crate::transcription::models::TranscriptionModelId::ParakeetV3;
        ui.settings.transcription.language = crate::transcription::models::AUTO_LANGUAGE.into();
        ui.pane = Pane::Output;
    }),
    ("modes", |ui| {
        *ui = portal_fixture();
        modes::fixture(ui);
        ui.pane = Pane::Modes;
    }),
    ("modes-opencode-not-running", |ui| {
        *ui = portal_fixture();
        modes::fixture(ui);
        ui.models = models::Models::fixture_not_running();
        ui.settings.dictation_processing.modes[0]
            .post_processing
            .enabled = false;
        ui.pane = Pane::Modes;
    }),
    ("modes-global", |ui| {
        *ui = portal_fixture();
        modes::fixture(ui);
        ui.modes.select(modes::Selection::Default);
        ui.pane = Pane::Modes;
    }),
    ("modes-picker", |ui| {
        *ui = portal_fixture();
        modes::fixture(ui);
        ui.modes.application_picker_open = true;
        ui.pane = Pane::Modes;
    }),
    ("modes-transformation-menu", |ui| {
        *ui = portal_fixture();
        modes::fixture(ui);
        ui.open = Some(Menu::Transformations);
        ui.pane = Pane::Modes;
    }),
    ("picker", |ui| {
        *ui = portal_fixture();
        picker::fixture(ui, None);
    }),
    ("picker-downloading", |ui| {
        *ui = portal_fixture();
        picker::fixture(ui, Some(TranscriptionModelId::CohereTranscribe));
    }),
    // Labs › Parakeet Ultra: its card's details, credit, and published
    // benchmarks (lists Ultra only where the saved settings turn it on).
    ("picker-parakeet-ultra", |ui| {
        *ui = portal_fixture();
        picker::parakeet_ultra_fixture(ui);
    }),
    // Every model, with the full list's Add model file….
    ("picker-custom-models", |ui| {
        *ui = portal_fixture();
        picker::all_fixture(ui);
    }),
    // Found on this computer: Parakeet v3's exact file and an untested Whisper.
    ("picker-found", |ui| {
        *ui = portal_fixture();
        ui.found.models = found::fixture();
        picker::all_fixture(ui);
    }),
    // Japanese saved: Japanese models compared, Granite Speech downloading.
    ("picker-japanese", |ui| {
        *ui = portal_fixture();
        picker::japanese_fixture(ui, Some(TranscriptionModelId::GraniteSpeech5));
    }),
    // Every model: the English-only ones fold away and switch the language.
    ("picker-japanese-all", |ui| {
        *ui = portal_fixture();
        picker::japanese_fixture(ui, None);
        (ui.picker.view, ui.picker.others_open) = (picker::View::All, true);
    }),
    // Parakeet chosen over Japanese: Settings names the language change.
    ("language-fallback", |ui| {
        *ui = portal_fixture();
        ui.picker.fallback = Some(picker::LanguageFallback {
            model: TranscriptionModelId::ParakeetUnifiedEnglish,
            from: "ja".into(),
        });
    }),
    // Whisper's languages open below the model.
    ("language-menu", |ui| {
        *ui = portal_fixture();
        ui.settings.transcription.model = TranscriptionModelId::WhisperLargeV3Turbo;
        ui.picker.installed = Some(vec![TranscriptionModelId::WhisperLargeV3Turbo]);
        ui.open = Some(Menu::Pick("transcription-language"));
    }),
    ("shortcut-mode", shortcut_mode::scene_modifier),
    ("shortcut-mode-key", shortcut_mode::scene_key),
    ("shortcut-mode-chord", shortcut_mode::scene_chord),
    ("shortcut-mode-motion", shortcut_mode::scene_motion),
    // The Shortcut row with a modifier-only shortcut, Left Option, beside
    // its side picker (macOS), in each face of the recorder.
    ("shortcut-row", |ui| shortcut_row(ui, Capture::Idle)),
    ("shortcut-row-right", |ui| {
        shortcut_row(ui, Capture::Idle);
        ui.settings.dictation_hotkey.modifiers.option = Some(ModifierSide::Right);
    }),
    // Two sided modifiers have no side picker, so their keycaps name the side.
    ("shortcut-row-sided-chord", |ui| {
        shortcut_row(ui, Capture::Idle);
        ui.settings.dictation_hotkey.modifiers.command = Some(ModifierSide::Right);
    }),
    ("shortcut-row-recording", |ui| {
        shortcut_row(ui, listening(None, HotkeyModifiers::default()));
    }),
    ("shortcut-row-held", |ui| {
        shortcut_row(ui, listening(None, HotkeyModifiers::option_command()));
    }),
    ("shortcut-row-rejected", |ui| {
        let message = crate::desktop::i18n::tr("Add a modifier");
        shortcut_row(ui, listening(Some(message), HotkeyModifiers::default()));
    }),
    ("shortcut-row-saved", |ui| {
        shortcut_row(
            ui,
            Capture::Saved {
                target: ShortcutTarget::Dictation,
                until: None,
            },
        );
    }),
    // The first run on Linux (Windows is the same window): setting up Hex
    // with nothing found, the model step with models found here, the demo,
    // waiting for the model, the practice game, and Hex is ready.
    ("onboarding", |ui| {
        first_run(ui, FirstRun::Fresh, Page::Download)
    }),
    ("onboarding-download-failed", |ui| {
        first_run(ui, FirstRun::Failed, Page::Download)
    }),
    // Continue without a model after it, then Settings with no model.
    ("onboarding-no-model", |ui| {
        first_run(ui, FirstRun::Failed, Page::Download);
        onboarding_kit::live::continue_without_model(ui);
    }),
    ("onboarding-model-found", found::listed),
    ("onboarding-model-found-downloading", found::loading),
    ("onboarding-model-found-recommended", found::present),
    ("onboarding-model-found-back", found::chosen),
    ("onboarding-demo", |ui| {
        first_run(ui, FirstRun::Downloading, Page::Demo)
    }),
    ("onboarding-waiting", |ui| {
        first_run(ui, FirstRun::Downloading, Page::Waiting)
    }),
    // "Watch another one": the first sketch, after its second reply.
    ("onboarding-sketch", |ui| {
        first_run(ui, FirstRun::Downloading, Page::Waiting);
        onboarding_kit::sketch_fixture(ui, 11.0);
    }),
    // GNOME and KDE on Wayland: why the desktop asks before the first paste.
    ("onboarding-paste", |ui| {
        first_run(ui, FirstRun::PasteAccess, Page::Permissions)
    }),
    ("onboarding-try", |ui| {
        first_run(ui, FirstRun::Ready, Page::Try)
    }),
    ("onboarding-ready", |ui| {
        first_run(ui, FirstRun::Ready, Page::Ready)
    }),
    // Windows with its microphone privacy switch off.
    ("windows-onboarding-microphone", |ui| {
        *ui = fixture(DesktopShortcuts::Registered);
        ui.platform = platform::PlatformState::preview(platform::Capabilities::WINDOWS);
        ui.host = platform::PlatformHost::Fixture(Vec::new());
        ui.platform.permissions.microphone =
            crate::desktop::onboarding::PermissionState::NeedsSettings;
        onboarding::fixture(ui, crate::desktop::onboarding::Step::Setup, true);
        onboarding_kit::live::fixture(ui, Page::Permissions);
    }),
    // macOS and Windows surfaces, from preview data (see `platform`).
    ("mac-settings", |ui| *ui = mac_fixture()),
    ("mac-settings-search", |ui| {
        *ui = mac_fixture();
        find_popover::fixture(ui, "microphone");
    }),
    // Labs › New settings window's sidebar search (`find_popover::sidebar::scene`).
    ("mac-sidebar-search-idle", |ui| sidebar_search(ui, "idle")),
    ("mac-sidebar-search", |ui| sidebar_search(ui, "results")),
    ("mac-sidebar-search-letter", |ui| {
        sidebar_search(ui, "letter")
    }),
    ("mac-sidebar-search-empty", |ui| sidebar_search(ui, "empty")),
    ("mac-sidebar-search-picked", |ui| {
        sidebar_search(ui, "picked")
    }),
    ("mac-sidebar-search-meetings-off", |ui| {
        sidebar_search(ui, "meetings-off")
    }),
    ("mac-sidebar-search-german", |ui| {
        sidebar_search(ui, "german")
    }),
    ("mac-whats-new", |ui| {
        *ui = mac_fixture();
        ui.pane = Pane::WhatsNew;
    }),
    // Labs › New settings window: the same settings grouped by job.
    ("mac-settings-rows", settings_window),
    ("mac-shortcuts", |ui| lab_fixtures::shortcuts(ui, "")),
    ("mac-shortcuts-filtered", |ui| {
        lab_fixtures::shortcuts(ui, "Esc")
    }),
    ("mac-settings-rows-reset", |ui| {
        settings_window(ui);
        ui.settings.shortcut_mode = crate::dictation::ShortcutMode::Toggle;
        ui.settings.cancel_hotkey = HotkeyBinding::paste_last_default();
        ui.settings.paste_last_hotkey = None;
    }),
    // Local Knobs preview: `mac-settings-rows` with fixture Capture
    // (Screenshots and Annotate) available in the sidebar.
    #[cfg(hex_live_knobs)]
    ("mac-settings-rows-knobs", knobs_preview::scene),
    ("mac-settings-rows-no-icons", |ui| {
        *ui = mac_fixture();
        ui.settings.labs.new_settings_window = true;
        ui.settings.labs.new_settings_window_icons = crate::app_settings::SettingsRowsIcons::None;
        crate::labs::apply(&ui.settings.labs);
    }),
    // Labs › New settings window's agent setup, installed and then finished.
    ("mac-settings-rows-agents-installed", |ui| {
        *ui = mac_fixture();
        ui.settings.labs.new_settings_window = true;
        ui.agent_card = agent_card::AgentCard::fixture(agent_card::Fixture::Ready);
    }),
    ("mac-settings-rows-agents-done", |ui| {
        *ui = mac_fixture();
        ui.settings.labs.new_settings_window = true;
        ui.settings.labs.new_settings_window_agents_done = true;
        ui.agent_card = agent_card::AgentCard::fixture(agent_card::Fixture::Ready);
    }),
    ("mac-settings-rows-limited-icons", |ui| {
        *ui = mac_fixture();
        ui.settings.labs.new_settings_window = true;
        ui.settings.labs.new_settings_window_icons =
            crate::app_settings::SettingsRowsIcons::Limited;
        crate::labs::apply(&ui.settings.labs);
    }),
    // Paste last dictation changed from its default, then off: Reset brings
    // the default back.
    ("mac-settings-reset", |ui| {
        *ui = mac_fixture();
        let mut changed = HotkeyBinding::paste_last_default();
        changed.modifiers.shift = None;
        changed.modifiers.command = Some(ModifierSide::Either);
        ui.settings.paste_last_hotkey = Some(changed);
        ui.advanced.push(Pane::General);
    }),
    ("mac-settings-reset-off", |ui| {
        *ui = mac_fixture();
        ui.settings.paste_last_hotkey = None;
        ui.advanced.push(Pane::General);
    }),
    // Recording Paste last dictation, which ⌫ turns off.
    ("mac-settings-recording-optional", |ui| {
        *ui = mac_fixture();
        ui.advanced.push(Pane::General);
        ui.capture = Capture::Listening {
            target: ShortcutTarget::PasteLast,
            message: None,
            held: HotkeyModifiers::default(),
        };
    }),
    // The microphone row following a recorded voice (`--video`), and with
    // the microphone released while idle, when no audio arrives.
    ("mac-settings-mic-level", |ui| {
        *ui = mac_fixture();
        ui.mic_level = general::MicLevel::playing(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/vocabulary/audio/term-opencode-2.wav"
        )));
    }),
    ("mac-settings-mic-released", |ui| {
        *ui = mac_fixture();
        ui.settings.release_microphone_while_idle = true;
        ui.mic_level = general::MicLevel::closed();
    }),
    ("mac-settings-ducking", |ui| {
        *ui = mac_fixture();
        ui.settings.recording_audio_behavior = crate::app_settings::RecordingAudioBehavior::Duck;
    }),
    ("mac-input-source-models", |ui| {
        use crate::app_settings::KeyboardModelChoice;
        *ui = mac_fixture();
        ui.advanced = vec![Pane::General];
        ui.settings.keyboard_model_switching.enabled = true;
        ui.settings.keyboard_model_switching.mappings = [
            (
                "com.apple.keylayout.ABC",
                TranscriptionModelId::ParakeetUnifiedEnglish,
                "en",
            ),
            (
                "com.apple.keylayout.RussianWin",
                TranscriptionModelId::ParakeetV3,
                "ru",
            ),
        ]
        .into_iter()
        .map(|(id, model, language)| {
            (
                id.into(),
                KeyboardModelChoice {
                    model,
                    language: language.into(),
                },
            )
        })
        .collect();
        ui.platform.input_sources = [
            ("com.apple.keylayout.ABC", "ABC", "en"),
            ("com.apple.keylayout.RussianWin", "Russian - PC", "ru"),
            ("com.apple.keylayout.Spanish", "Spanish", "es"),
        ]
        .into_iter()
        .map(
            |(id, name, language)| crate::transcription::keyboard_model_switching::InputSource {
                id: id.into(),
                name: name.into(),
                languages: vec![language.into()],
            },
        )
        .collect();
        ui.picker.installed = Some(vec![
            TranscriptionModelId::ParakeetUnifiedEnglish,
            TranscriptionModelId::ParakeetV3,
        ]);
    }),
    // The sound sets sheet at rest, then Wood's dictation playing with the
    // sounds off.
    ("sound-sets", |ui| {
        *ui = mac_fixture();
        sound_sets::fixture(ui, None);
    }),
    ("sound-sets-playing", |ui| {
        *ui = mac_fixture();
        ui.settings.sound_effects = false;
        sound_sets::fixture(ui, Some(crate::feedback::SoundSet::Wood));
    }),
    ("mac-microphone-missing", |ui| {
        *ui = mac_fixture();
        ui.settings.microphone = Some("Shure MV7".into());
        ui.open = Some(Menu::Microphone);
    }),
    ("mac-microphone-lid-closed", |ui| {
        *ui = mac_fixture();
        if let Ok(devices) = &mut ui.microphones {
            devices.system_default = Some("Studio Display Microphone".into());
            devices.off_with_lid_closed = Some("MacBook Pro Microphone".into());
            devices.default_is_off_with_lid_closed = true;
        }
        ui.open = Some(Menu::Microphone);
    }),
    // System default passes over the Bluetooth default for the built-in mic.
    ("mac-microphone-bluetooth", |ui| {
        *ui = mac_fixture();
        if let Ok(devices) = &mut ui.microphones {
            devices.system_default = Some("MacBook Pro Microphone".into());
            devices.bluetooth_default_passed_over = Some("Alex Pods".into());
        }
        ui.advanced = vec![Pane::General];
    }),
    ("mac-settings-vocabulary", |ui| {
        *ui = mac_fixture();
        vocabulary::fixture(ui, true);
    }),
    ("mac-settings-vocabulary-empty", |ui| {
        *ui = mac_fixture();
        vocabulary::fixture(ui, false);
    }),
    // General's Control with an agent card once hex is linked and every
    // agent found has the skill: the label line shows the status.
    ("mac-settings-agents-ready", |ui| {
        *ui = mac_fixture();
        ui.agent_card = agent_card::AgentCard::fixture(agent_card::Fixture::Ready);
    }),
    // The lead prompt just copied.
    ("mac-settings-agents-copied", |ui| {
        *ui = mac_fixture();
        ui.agent_card = agent_card::AgentCard::fixture_copied(
            agent_card::Fixture::Ready,
            agent_card::Copied::Prompt(agent_card::Prompt::Teach),
        );
    }),
    // The Agent setup sheet with an agent in each state.
    ("mac-settings-agent-setup", |ui| {
        *ui = mac_fixture();
        ui.agent_card = agent_card::AgentCard::fixture(agent_card::Fixture::Mixed);
        agent_card::open(ui);
    }),
    // The sheet before anything is installed.
    ("mac-settings-agent-setup-new", |ui| {
        *ui = mac_fixture();
        agent_card::open(ui);
    }),
    // The sheet with nothing left to do: the header says so.
    ("mac-settings-agent-setup-ready", |ui| {
        *ui = mac_fixture();
        ui.agent_card = agent_card::AgentCard::fixture(agent_card::Fixture::Ready);
        agent_card::open(ui);
    }),
    // Another program's hex in ~/.local/bin, which PATH doesn't name: the
    // Command-line tool row says whose and where on its one line.
    ("mac-settings-agent-setup-foreign", |ui| {
        *ui = mac_fixture();
        ui.agent_card = agent_card::AgentCard::fixture(agent_card::Fixture::Foreign);
        agent_card::open(ui);
    }),
    // The sheet's MCP command just copied.
    ("mac-settings-agent-setup-copied", |ui| {
        *ui = mac_fixture();
        ui.agent_card = agent_card::AgentCard::fixture_copied(
            agent_card::Fixture::Ready,
            agent_card::Copied::Mcp,
        );
        agent_card::open(ui);
    }),
    // Cohere ignores the list: the row and the sheet say so.
    ("vocabulary-unused", |ui| {
        *ui = portal_fixture();
        ui.settings.transcription.model = TranscriptionModelId::CohereTranscribe;
        ui.picker.installed = Some(vec![TranscriptionModelId::CohereTranscribe]);
        vocabulary::fixture(ui, true);
    }),
    // Whisper reads only the terms that fit its prompt: the sheet says how many.
    ("vocabulary-budget", |ui| {
        *ui = portal_fixture();
        ui.settings.transcription.model = TranscriptionModelId::WhisperLargeV3Turbo;
        ui.picker.installed = Some(vec![TranscriptionModelId::WhisperLargeV3Turbo]);
        vocabulary::fixture(ui, true);
        let entries: Vec<_> = (1..=52)
            .map(|n| crate::dictation::vocabulary::VocabularyEntry {
                term: format!("Project codename {n}"),
                sounds_like: Vec::new(),
            })
            .collect();
        ui.settings.vocabulary = entries;
        ui.vocabulary.reload(&ui.settings.vocabulary);
    }),
    ("mac-settings-recording", |ui| {
        *ui = mac_fixture();
        let held = crate::app_settings::HotkeyModifiers {
            option: Some(crate::app_settings::ModifierSide::Either),
            command: Some(crate::app_settings::ModifierSide::Either),
            ..Default::default()
        };
        ui.capture = Capture::Listening {
            target: ShortcutTarget::Dictation,
            message: None,
            held,
        };
    }),
    ("mac-settings-permissions", |ui| {
        platform_settings::mac_permissions_fixture(ui, false)
    }),
    ("mac-settings-permissions-stale", |ui| {
        platform_settings::mac_permissions_fixture(ui, true)
    }),
    ("mac-settings-pause-browser", |ui| {
        *ui = mac_fixture();
        ui.settings.recording_audio_behavior =
            crate::app_settings::RecordingAudioBehavior::PauseMedia;
        ui.settings.pause_browser_media = true;
        ui.platform.system_audio = false;
    }),
    ("mac-settings-advanced", |ui| {
        *ui = mac_fixture();
        ui.advanced = vec![Pane::General];
    }),
    ("mac-settings-dev-channel", |ui| {
        *ui = mac_fixture();
        ui.settings.updates.channel = Some(crate::app_settings::UpdateChannel::Dev);
    }),
    // Pin both parts of an actual local build, independent of the render host.
    ("mac-local-build", |ui| {
        *ui = mac_fixture();
        ui.build_preview = Some(BuildKind::Local {
            version: "3.4.0",
            commit: Some("fc837db2a56858eeef61411c97737d2435e60a88"),
        });
        if let Some(view) = &mut ui.view {
            view.update_status = DesktopUpdateStatus::SourceBuild;
        }
    }),
    ("mac-test-build", |ui| {
        *ui = mac_fixture();
        ui.build_preview = Some(BuildKind::Test);
    }),
    ("mac-update-ready", |ui| {
        *ui = staged_update(None);
    }),
    ("mac-update-recording", |ui| {
        *ui = staged_update(Some(sidebar_update::MeetingHold::Recording));
    }),
    ("mac-update-finishing", |ui| {
        *ui = staged_update(Some(sidebar_update::MeetingHold::Finishing));
        ui.settings.labs.new_settings_window = true;
    }),
    ("mac-update-checking", |ui| {
        *ui = mac_fixture();
        if let Some(view) = &mut ui.view {
            view.update_status = DesktopUpdateStatus::Checking;
        }
    }),
    // A check the person asked for, while it runs and once it answers.
    ("mac-update-asked", |ui| {
        *ui = mac_fixture();
        ui.update_asked = true;
        if let Some(view) = &mut ui.view {
            view.update_status = DesktopUpdateStatus::Checking;
        }
    }),
    ("mac-update-current", |ui| {
        *ui = mac_fixture();
        ui.update_asked = true;
    }),
    // Labs › New settings window's sidebar footer: idle, after a check the
    // person asked for, and with an update staged.
    ("mac-settings-rows-update-idle", settings_window),
    ("mac-settings-rows-update-current", settings_current),
    ("mac-settings-rows-update-ready", settings_ready),
    ("mac-update-downloading", |ui| {
        *ui = mac_fixture();
        if let Some(view) = &mut ui.view {
            view.update_status = DesktopUpdateStatus::Downloading;
        }
    }),
    ("windows-settings", |ui| {
        *ui = fixture(DesktopShortcuts::Registered);
        ui.platform = platform::PlatformState::preview(platform::Capabilities::WINDOWS);
        ui.host = platform::PlatformHost::Fixture(Vec::new());
        ui.settings.paste_with_shift = false;
    }),
];
