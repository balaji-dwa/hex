use super::*;

/// Stop an offered, calendar, or by-hand call recording once its call app
/// leaves the microphone (read as each recording's start and every
/// controller pass while it runs).
pub fn stop_any_call_recording() -> bool {
    feature_on(Feature::StopAnyCallRecording)
}

/// The local API's `GET /meetings/active/levels` answers with a recording
/// meeting's per-source levels, and `/control` status adds the final
/// transcript's progress (read per request and as the final transcript
/// starts).
pub fn meeting_api_status() -> bool {
    feature_on(Feature::MeetingApiStatus)
}

/// A meeting recording can mute Hex's microphone without stopping: its
/// packets stay the same length and go silent, so the call's audio keeps
/// recording and no "You" line is produced (macOS; read as each microphone
/// packet reaches the track, so turning the lab off restores audio at once,
/// once per controller pass, which clears the switch, and where the pane and
/// menu bar offer the switch and the capsule shows its notice).
pub fn meeting_microphone_mute() -> bool {
    feature_on(Feature::MeetingMicrophoneMute)
}

/// A meeting recording can pause from its capsule without ending: both
/// tracks keep their packets' length and go silent until Resume (macOS; read
/// as each packet reaches its track, so turning the lab off resumes at once).
pub fn meeting_pause() -> bool {
    feature_on(Feature::MeetingPause)
}

/// `hex meetings import` hands an audio file to the running Hex (macOS; read
/// when the command arrives).
pub fn meeting_import_cli() -> bool {
    feature_on(Feature::MeetingImportCli)
}

/// While a meeting records, a dictation's capture leaves the microphone out
/// of the meeting's track (macOS and Windows; read as each microphone packet
/// reaches the track, so turning the lab off restores audio at once).
pub fn meeting_exclude_dictation() -> bool {
    feature_on(Feature::MeetingExcludeDictation)
}

/// Labs › Meeting shortcut: start or stop recording a meeting with
/// `meetings.hotkey` (every OS; read where the shortcut is activated and at
/// the meeting controller).
pub fn meeting_shortcut() -> bool {
    feature_on(Feature::MeetingShortcut)
}

/// Labs › Meeting events for other apps: `hex status` and `/control` name
/// the meeting being recorded or transcribed, and `GET /meetings/events?events=lifecycle`
/// also streams its start, stop, transcribing, discard, and failure (every
/// OS; read as each status answers, each subscriber connects, and each
/// recorder event passes).
pub fn meeting_lifecycle_events() -> bool {
    feature_on(Feature::MeetingLifecycleEvents)
}

/// Labs › Meeting tags: the Meetings pane edits and filters by a recording's
/// tags, and exports write them as YAML frontmatter (every OS; read as the
/// pane draws and each export is written).
pub fn meeting_tags() -> bool {
    feature_on(Feature::MeetingTags)
}

/// Labs › Transcribe meetings again: a finished meeting's saved audio runs
/// through the final pass again in a chosen language, keeping the old
/// transcript (every OS; read as each run or restore starts and where the
/// meeting's menu offers it).
pub fn meeting_retranscribe() -> bool {
    feature_on(Feature::MeetingRetranscribe)
}

/// Labs › Speaker diarization: cluster remote voices on `system.wav` into
/// ephemeral per-meeting `Speaker 1`, `Speaker 2`, … turns when no
/// higher-priority call-app adapter already named them (every OS; read at
/// meeting start, on live rolling naming passes, and at finalization).
pub fn speaker_diarization() -> bool {
    feature_on(Feature::SpeakerDiarization)
}

/// Labs › Meeting radar: mute call playback to your ears while Hex keeps
/// recording and transcribing, and show a quiet alert card on the recording
/// pill when remote speakers mention watched names or topics (macOS developer
/// builds; read at capture, the recording pill, and the watcher).
pub fn meeting_radar() -> bool {
    feature_on(Feature::MeetingRadar)
}

/// Normalized watch terms for Labs › Meeting radar.
pub fn meeting_radar_terms() -> Vec<String> {
    ensure_loaded();
    MEETING_RADAR_TERMS
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// Labs › Google Meet speaker names: while a meeting records a
/// call in a browser, read the installed Google Meet app's window for who is
/// speaking (Windows; read where the speaker reader starts and at each of
/// its looks).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn meet_app_speaker_names() -> bool {
    feature_on(Feature::MeetAppSpeakerNames)
}

/// Labs › Hide meeting timer in menu bar: while a meeting records on macOS,
/// omit the elapsed-time text beside Hex's recording icon in the menu bar
/// (read on each status-item refresh, so toggling takes effect at once).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn hide_meeting_menu_bar_timer() -> bool {
    feature_on(Feature::HideMeetingMenuBarTimer)
}

/// A finished Annotate capture copies to the clipboard as one light zip file
/// rather than its image and summary (read where a written capture is copied).
#[cfg_attr(not(hex_capture), allow(dead_code))]
pub fn copy_capture_zip() -> bool {
    feature_on(Feature::CopyCaptureZip)
}

/// Labs › Shortcut pastes a capture: pressing the Annotate shortcut while a
/// finished capsule shows Paste (and no list is open) pastes, as clicking
/// Paste does (macOS; read on every poll of the capsule).
#[cfg_attr(not(hex_capture), allow(dead_code))]
pub fn annotate_shortcut_pastes() -> bool {
    feature_on(Feature::AnnotateShortcutPastes)
}

/// Labs › Suggest the last session: a hand pick is remembered per site,
/// terminal folder or app and leads the next capture's suggestions (read
/// where a capture's route is judged and where a pick is sent).
#[cfg_attr(not(hex_capture), allow(dead_code))]
pub fn annotate_last_session() -> bool {
    feature_on(Feature::AnnotateLastSession)
}

/// Labs › Repeat the last send: a capture made minutes after a
/// hand pick for the same site, terminal folder or app is sent there after
/// the Undo countdown (read where a capture's route is judged and answered).
#[cfg_attr(not(hex_capture), allow(dead_code))]
pub fn annotate_repeat_send() -> bool {
    feature_on(Feature::AnnotateRepeatSend)
}

/// Labs › Arrow keys pick a session: a finished capture opens its top
/// sessions and takes the arrow keys, Return and Escape for them (macOS;
/// read on every poll of the capsule).
#[cfg_attr(not(hex_capture), allow(dead_code))]
pub fn annotate_arrow_suggestions() -> bool {
    feature_on(Feature::AnnotateArrowSuggestions)
}

/// On a Wayland desktop without layer-shell (GNOME), the meeting capsules
/// float on an already running XWayland (Linux; read as each capsule shows).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn gnome_meeting_capsules() -> bool {
    feature_on(Feature::GnomeMeetingCapsules)
}

/// On a Wayland desktop without layer-shell (GNOME), Annotate's capsule and
/// ink float on an already running XWayland (Linux; read as each overlay
/// shows).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn gnome_annotate() -> bool {
    feature_on(Feature::GnomeAnnotate)
}

/// On Wayland, a screen capture asks the desktop for the monitor under the
/// pointer, and each monitor keeps its own ScreenCast choice (Linux; read as
/// each screen capture starts).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn annotate_pointer_screen() -> bool {
    feature_on(Feature::AnnotatePointerScreen)
}

/// The capture toolbar shortcut opens capture, and the direct area/window
/// shortcuts capture at once (macOS; read by the session tap on each key
/// press, so nothing runs while it is off).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn screenshots() -> bool {
    feature_on(Feature::Screenshots)
}

/// Labs › Screen recording: independent screen recording, needing neither
/// Annotate nor Labs › Screenshots (macOS, Windows and Linux capture builds;
/// read where recording starts and stops, in the toolbar, and by settings
/// pages and shortcuts).
#[cfg_attr(not(hex_capture), allow(dead_code))]
pub fn screen_recording() -> bool {
    feature_on(Feature::ScreenRecording)
}

/// Whether a screenshot card left alone closes by itself (macOS; read on
/// every poll of the cards, so turning it off keeps every card from then
/// on). Dev builds fold it into Labs › Screenshots as
/// `screenshots.auto_close`, on by default; stable keeps Labs › Auto-close
/// screenshot cards, off by default like every lab.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn screenshot_auto_close() -> bool {
    if Feature::ScreenshotAutoClose.card_owner() == Feature::Screenshots {
        crate::app_settings::screenshot_settings().auto_close
    } else {
        feature_on(Feature::ScreenshotAutoClose)
    }
}

/// Labs › Unified capture: one capture bar for screenshots and recordings,
/// a finer crosshair, and Shift to annotate (macOS).
/// Needs Labs › Screenshots, which owns the picker, shortcuts, and cards; a
/// dev build carries it with Screenshots alone, while a stable build keeps its
/// saved switch independent.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn unified_capture() -> bool {
    screenshots() && unified_picker(feature_on(Feature::UnifiedCapture))
}

/// The picker and its shortcut must agree without changing the stable preference.
pub(crate) fn unified_picker(saved: bool) -> bool {
    saved || crate::dev_build::is_dev_build()
}

/// Annotate's rolling 15 s display replay buffer (`SCClipBufferingOutput`,
/// macOS 27+; read where the replay worker starts and on each `hex capture
/// replay`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn annotate_replay() -> bool {
    feature_on(Feature::AnnotateReplay)
}

/// Labs › Agent tools for captures: `hex annotate inspect`, `zoom`, `frames`,
/// and `skill` read a capture bundle in the CLI process (read by each of those
/// commands, in a process that never applied settings). An Annotate lock holds
/// it off even with its saved switch on.
pub fn annotate_agent_tools() -> bool {
    annotate_agent_tools_under(crate::policy::Policy::current())
}

/// [`annotate_agent_tools`] under an explicit policy, so its managed lock is
/// read where the gate is tested.
pub(crate) fn annotate_agent_tools_under(policy: crate::policy::Policy) -> bool {
    feature_on(Feature::AnnotateAgentTools)
        && policy.labs_lock(Feature::AnnotateAgentTools).is_none()
}
