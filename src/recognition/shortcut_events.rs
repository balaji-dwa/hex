//! Drain shortcut edges in order before reconciling held keys and capture intent.
use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn drain(
    input_monitor: &InputMonitor,
    hotkey_capture_suspended: bool,
    sessions: &mut controls::Sessions,
    hotkeys: &mut Hotkeys,
    input: &DictationAudio,
    dictation_worker: &DictationWorker,
    context: &mut ContextWatch,
    events: &mut EventLog,
    indicator: DictationSink<'_>,
    release: &mut Release,
    #[cfg(hex_capture)] capture_host: &mut Option<crate::capture_host::CaptureHost>,
    #[cfg(hex_capture)] capture_shortcut: &mut crate::capture_host::CaptureShortcut,
    #[cfg(hex_capture)] paste_lab: &mut paste_picker::Lab,
) -> Result<()> {
    let programmatic = sessions.has_blocking_programmatic();
    // Caps Lock presses arrive from the tap, off the audio and input
    // threads, with the physical press's own timestamp. Never start one
    // while a shortcut is recorded or a programmatic dictation owns the
    // microphone.
    while let Some(at) = indicator.caps_lock.try_recv_press() {
        // An Annotate capture recording never holds a press back: the
        // capture keeps recording beside the dictation.
        if hotkey_capture_suspended || programmatic {
            continue;
        }
        let Some(action) = hotkeys.caps_lock_press() else {
            continue;
        };
        if action == HotkeyAction::Start {
            sessions.yield_skydive_for_hotkey(input)?;
        }
        let (raw, print) = if action == HotkeyAction::Start {
            (false, None)
        } else {
            hotkeys.resolve_action(Shortcut::CapsLock, action)
        };
        let accepted = handle_hotkey_action(
            action,
            raw,
            print,
            None,
            at,
            input,
            dictation_worker,
            context,
            &input.device_name(),
            events,
            indicator,
            release,
            false,
        )?;
        if !accepted {
            hotkeys.suspend(Shortcut::CapsLock);
        }
    }
    // Labs › Middle mouse dictation: the tap times the middle button, and
    // a press held half a second toggles hands-free dictation here, at
    // the moment it became long, under the same rules as Caps Lock.
    let middle_mouse_on = crate::labs::middle_mouse_dictation();
    if !middle_mouse_on {
        crate::middle_mouse_dictation::reset();
    } else if crate::middle_mouse_dictation::take_long_press(
        CaptureInstant::now(),
        crate::suppression::middle_button_down,
    ) && !hotkey_capture_suspended
        && !programmatic
        && let Some((shortcut, action)) = hotkeys.middle_mouse_press()
    {
        tracing::info!(action = ?action, "middle mouse long press");
        if action == HotkeyAction::Start {
            sessions.yield_skydive_for_hotkey(input)?;
        }
        let (raw, print) = if action == HotkeyAction::Start {
            (false, None)
        } else {
            hotkeys.resolve_action(shortcut, action)
        };
        let accepted = handle_hotkey_action(
            action,
            raw,
            print,
            None,
            CaptureInstant::now(),
            input,
            dictation_worker,
            context,
            &input.device_name(),
            events,
            indicator,
            release,
            false,
        )?;
        if !accepted {
            hotkeys.suspend(shortcut);
        }
    }
    // The capture shortcut ignores keys while shortcuts are suspended, a
    // programmatic dictation holds them, or Annotate is off, so their
    // releases go unseen. A recording-only host never handles Annotate's
    // shortcut.
    #[cfg(hex_capture)]
    if hotkey_capture_suspended || programmatic || !crate::app_settings::capture_on() {
        let action = capture_shortcut.reset();
        if action != crate::capture_host::ShortcutAction::None
            && crate::app_settings::capture_on()
            && let Some(host) = capture_host.as_mut()
        {
            host.shortcut_at(action, CaptureInstant::now(), input);
        }
    }
    while let Ok(observed) = input_monitor.events.try_recv() {
        let _acknowledge = input_monitor.acknowledge_after(observed);
        let input_event = observed.event;
        let capture_at = observed.capture_at;
        // Escape included: it belongs to the owner app (closing a
        // picker while a note records), which cancels through the API.
        if programmatic {
            hotkeys.track_key_state(input_event, capture_at);
            continue;
        }
        if hotkey_capture_suspended {
            continue;
        }
        #[cfg(hex_capture)]
        if let Err(error) = paste_lab
            .picker()
            .edge(input_event, capture_at, dictation_worker)
        {
            events.dictation(DictationPhase::Failed(error.into()), "")?;
        }
        // Escape dismisses a released Translate result; recording uses normal cancel.
        if hotkeys.escape_dismisses_translation(input_event, crate::translate::dismiss_if_active) {
            continue;
        }
        // Labs › YOLO mode: Escape after a release skips that
        // dictation's Return.
        if input_event.is_escape_down() {
            crate::dictation::yolo_mode::note_escape();
        }
        #[cfg(hex_capture)]
        if let Some(host) = capture_host.as_mut() {
            if crate::app_settings::capture_on() {
                // Escape while drawing stops drawing, never the recording.
                if input_event.is_escape_down() && crate::capture_host::exit_drawing() {
                    continue;
                }
                let activity = host.shortcut_activity(capture_at, input);
                let action = capture_shortcut.input(
                    input_event,
                    crate::app_settings::runtime_hotkeys(),
                    activity,
                );
                let swallow = matches!(
                    action,
                    crate::capture_host::ShortcutAction::Cancel
                        | crate::capture_host::ShortcutAction::ReplayCancel
                );
                host.shortcut_at(action, capture_at, input);
                if swallow {
                    // Escape before the shortcut's keys came up (or while
                    // narrating a replay): nothing else hears it.
                    continue;
                }
            } else {
                let _ = capture_shortcut.reset();
            }
        }
        // Escape closes the capsule's picker or open list (never an
        // Undo: that is a click). It never ends a dictation or a
        // recording capture: it may be meant for the app in front (#786).
        #[cfg(hex_capture)]
        if input_event.is_escape_down()
            && crate::capture_host::capsule_key(crate::capture_host::CapsuleKey::Escape)
        {
            continue;
        }
        // Drain any pending Planner/Slippy HUD cancel before processing
        // queued edges so a release in the same batch cannot finish a
        // cancelled provisional dictation.
        capture_actions::drain_planner_cancel(
            hotkeys,
            input,
            dictation_worker,
            context,
            events,
            indicator,
            release,
        )?;
        // An Annotate capture never takes the dictation shortcut: it
        // dictates as usual while the capture records, the capture's own
        // narration hearing the same microphone timeline.
        for (shortcut, action) in hotkeys.process(input_event, capture_at) {
            if action == HotkeyAction::Start {
                sessions.yield_skydive_for_hotkey(input)?;
            }
            let (raw, print) = hotkeys.resolve_action(shortcut, action);
            // Only a physical edge from the owner of a shortcut recording.
            // Control requests also use CancelShortcut, but never come here.
            #[cfg(hex_capture)]
            if action == HotkeyAction::CancelShortcut
                && shortcut != Shortcut::Translate
                && dictation_worker.started_by_shortcut()
                && let Some(writer) = paste_lab.writer()
            {
                writer.cancel(input, capture_at)?;
                context.cancel();
                feedback::retract_start();
                crate::screenshots::narration::ended();
                feedback::play(Tone::Cancel);
                report_capture_end(
                    CaptureEnd::Cancelled,
                    &input.device_name(),
                    events,
                    indicator,
                )?;
                continue;
            }
            #[cfg(hex_capture)]
            if action == HotkeyAction::PasteLast
                && let Some(binding) = crate::app_settings::runtime_hotkeys().paste_last
            {
                context.cancel();
                feedback::retract_start();
                input.cancel()?;
                if let Err(error) = paste_lab
                    .picker()
                    .press(binding, capture_at, dictation_worker)
                {
                    events.dictation(DictationPhase::Failed(error.into()), "")?;
                }
                emit_engine_state(events, false, dictation_worker, &input.device_name())?;
                continue;
            }
            let defer_start_tone =
                hotkeys.defers_start_tone(shortcut, crate::rune_ui::labs::slippy::hud::is_active());
            let accepted = handle_hotkey_action(
                action,
                raw,
                print,
                match shortcut {
                    // Labs › Each shortcut picks a mode (macOS: the extra
                    // shortcuts' own Lab).
                    #[cfg(target_os = "macos")]
                    Shortcut::Extra(index) if action == HotkeyAction::Start => {
                        crate::app_settings::extra_dictation_picked_mode(index)
                    }
                    _ => None,
                },
                capture_at,
                input,
                dictation_worker,
                context,
                &input.device_name(),
                events,
                indicator,
                release,
                defer_start_tone,
            )?;
            if !accepted {
                hotkeys.suspend(shortcut);
            }
        }
    }
    if !programmatic
        && !hotkey_capture_suspended
        && input_monitor.pending_events().oldest().is_none()
    {
        hotkeys.recover_stale_keys();
    }
    if hotkeys.any_recording()
        && input.become_intentional(capture_boundary(input, release.capture))?
    {
        // The press is a real capture now: read its page once, here
        // rather than on every provisional press. A tap this loop never
        // sees that way asks when it finishes instead. A capture pressed
        // while the microphone was released or while Slippy HUD shares
        // the shortcut's first key still owes its tone once the stream
        // delivers audio. Before that, the audio owner reports
        // `ReadyIntentional` with the first audio instead.
        context.intend();
        crate::rune_ui::planner::macos::on_dictation_intentional();
        if release.take_deferred_tone() {
            feedback::play(Tone::DictationStart);
        }
    }
    if !hotkeys.any_recording() && !programmatic {
        crate::rune_ui::planner::macos::on_dictation_capture_ended();
    }
    // Only once every queued edge is handled, so a release already seen
    // ends the press first.
    if !hotkey_capture_suspended && input_monitor.pending_events().oldest().is_none() {
        hotkeys.break_chords(CaptureInstant::now());
    }
    Ok(())
}
