//! Listener control requests and the lifetime of programmatic dictations.
use super::*;

pub(super) struct Sessions {
    next_id: u64,
    pub(super) active: Option<ProgrammaticDictation>,
    pub(super) lost: Option<LostProgrammaticDictation>,
    pub(super) results: BTreeMap<crate::parakeet::DictationJobId, FinishingProgrammaticDictation>,
    pub(super) completions: VecDeque<Completion>,
}

impl Sessions {
    pub(super) fn new() -> Self {
        Self {
            next_id: 1,
            active: None,
            lost: None,
            results: BTreeMap::new(),
            completions: VecDeque::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn drain(
        &mut self,
        controls: Option<&Receiver<RecognitionControl>>,
        hotkeys: &mut Hotkeys,
        input: &DictationAudio,
        dictation_worker: &DictationWorker,
        context: &mut ContextWatch,
        events: &mut EventLog,
        indicator: DictationSink<'_>,
        release: &mut Release,
        #[cfg(hex_capture)] capture_host: &mut Option<crate::capture_host::CaptureHost>,
        #[cfg(hex_capture)] paste_lab: &paste_picker::Lab,
    ) -> Result<()> {
        if let Some(controls) = controls {
            while let Ok(control) = controls.try_recv() {
                match control {
                    RecognitionControl::PasteLast { reply } => {
                        let capture_active = self.active.is_some()
                            || hotkeys.suppresses_recognition()
                            || input.is_recording();
                        #[cfg(hex_capture)]
                        let capture_active = capture_active || paste_lab.busy();
                        let answer = match paste_last_refusal(capture_active) {
                            Some(refusal) => refusal,
                            None => paste_last(dictation_worker, &input.device_name(), events)?,
                        };
                        if let Some(reply) = reply {
                            let _ = reply.send(answer);
                        }
                    }
                    #[cfg(hex_capture)]
                    RecognitionControl::ScrawlCapture { action, reply } => {
                        let answer = match capture_host.as_mut() {
                            Some(host) => host.control(action, input),
                            None => ControlReply::error(
                                "feature-off",
                                "Annotate is off; turn it on in Settings › Annotate or \
                                 run `hex settings set capture.enabled true`",
                            ),
                        };
                        let _ = reply.send(answer);
                    }
                    #[cfg(hex_capture)]
                    RecognitionControl::CaptureCommand { command, reply } => {
                        let answer = match capture_host.as_mut() {
                            Some(host) => host.command(command, input),
                            None => ControlReply::error("feature-off", "captures are off"),
                        };
                        let _ = reply.send(answer);
                    }
                    RecognitionControl::CaptureStatus { reply } => {
                        let recording = if self.active.is_some() {
                            Some(CaptureKind::Service)
                        } else if hotkeys.any_recording() {
                            Some(CaptureKind::Dictation)
                        } else {
                            None
                        };
                        let _ = reply.send(CaptureSnapshot {
                            recording,
                            pending_jobs: dictation_worker.pending_count(),
                            microphone_unavailable: input.is_recovering(),
                        });
                    }
                    RecognitionControl::LockActive => {
                        if crate::labs::liquid_glass_hud() && hotkeys.lock_active() {
                            context.intend();
                            capture_actions::make_control_capture_intentional(
                                input,
                                release.capture,
                            )?;
                            tracing::info!("locked active hold-to-talk dictation from HUD");
                        }
                    }
                    RecognitionControl::Capture {
                        action,
                        print,
                        raw,
                        microphone,
                        reply,
                    } => {
                        let other_recording = self.active.is_some();
                        let suspended =
                            crate::app_settings::hotkey_capture_active() || input.is_recovering();
                        let outcome = control_dictation(
                            action,
                            print,
                            raw,
                            microphone,
                            other_recording,
                            suspended,
                            hotkeys,
                            input,
                            dictation_worker,
                            context,
                            events,
                            indicator,
                            release,
                        )?;
                        let _ = reply.send(outcome);
                    }
                    RecognitionControl::Dictation(DictationControl::Start {
                        source,
                        owner_token,
                        levels,
                        partials,
                        reply,
                    }) => {
                        // A programmatic capture doesn't stream here, so it
                        // has no live text: a client's partials end at once.
                        drop(partials);
                        if self.active.is_some() || input.is_recording() || hotkeys.any_recording()
                        {
                            let _ = reply.send(Err("dictation-busy".into()));
                            continue;
                        }
                        let id = self.next_id;
                        self.next_id = self.next_id.wrapping_add(1).max(1);
                        let boundary = capture_boundary(input, release.press);
                        match input.start_programmatic(boundary) {
                            Ok(()) => {
                                hotkeys.disarm_pending_gestures();
                                crate::rune_ui::planner::macos::on_dictation_intentional();
                                tracing::info!(
                                    dictation_id = id,
                                    source,
                                    "programmatic dictation started"
                                );
                                self.active = Some(ProgrammaticDictation {
                                    id,
                                    owner_token,
                                    source,
                                    levels,
                                    audio: None,
                                    pressed_cold: release.press,
                                    last_level: Instant::now() - Duration::from_millis(30),
                                    lease_deadline: Instant::now() + LEASE,
                                });
                                let _ = reply.send(Ok(ProgrammaticDictationStart {
                                    id,
                                    sample_rate: input.sample_rate(),
                                }));
                            }
                            Err(error) => {
                                let _ = reply.send(Err(error.to_string()));
                            }
                        }
                    }
                    RecognitionControl::Dictation(DictationControl::AttachAudio {
                        id,
                        owner_token,
                        audio,
                        reply,
                    }) => {
                        let Some(active) = self
                            .active
                            .as_mut()
                            .filter(|active| active.matches_owner(id, &owner_token))
                        else {
                            let _ = reply.send(Err("dictation-not-active".into()));
                            continue;
                        };
                        if active.audio.is_some() {
                            let _ = reply.send(Err("audio-already-subscribed".into()));
                            continue;
                        }
                        active.audio = Some(audio);
                        let _ = reply.send(Ok(()));
                    }
                    RecognitionControl::Dictation(DictationControl::Finish {
                        id,
                        owner_token,
                        reply,
                    }) => {
                        if let Some(finishing) = self
                            .results
                            .values_mut()
                            .find(|finishing| finishing.matches_owner(id, &owner_token))
                        {
                            finishing.replies.push(reply);
                            continue;
                        }
                        if let Some(completion) = self
                            .completions
                            .iter()
                            .rev()
                            .find(|completion| completion.matches_owner(id, &owner_token))
                        {
                            let result = match &completion.outcome {
                                TerminalOutcome::Finished(result) => result.clone(),
                                TerminalOutcome::Cancelled => Err("cancelled".into()),
                            };
                            let _ = reply.send(result);
                            continue;
                        }
                        let (source, finish) = if let Some(lost) = self
                            .lost
                            .take_if(|lost| lost.matches_owner(id, &owner_token))
                        {
                            (lost.source, Finish::Transcribe(lost.clip))
                        } else if self
                            .active
                            .as_ref()
                            .is_some_and(|active| active.matches_owner(id, &owner_token))
                        {
                            let active = self.active.take().expect("active dictation was checked");
                            let boundary = capture_boundary(input, active.pressed_cold);
                            // The microphone may have failed before this
                            // finish reached the audio owner, with its loss
                            // still queued.
                            let finish = match input.finish(boundary)? {
                                Finish::Discard => match input.take_loss() {
                                    Some(LostCapture::Kept(clip)) => Finish::Transcribe(clip),
                                    Some(LostCapture::Empty) => {
                                        log_programmatic_ended(Some(active), "mic-lost");
                                        finish_with_result(
                                            id,
                                            owner_token,
                                            vec![reply],
                                            Err(MICROPHONE_LOST.into()),
                                            &mut self.completions,
                                        );
                                        continue;
                                    }
                                    None => Finish::Discard,
                                },
                                finish => finish,
                            };
                            (active.source, finish)
                        } else {
                            let _ = reply.send(Err("dictation-not-active".into()));
                            continue;
                        };
                        match finish {
                            Finish::Transcribe(clip) => {
                                let duration_ms = clip.duration_ms();
                                match dictation_worker.transcribe(
                                    clip,
                                    TranscriptionTarget::Service,
                                    ContextSnapshot::default(),
                                    None,
                                ) {
                                    Ok(job_id) => {
                                        self.results.insert(
                                            job_id,
                                            FinishingProgrammaticDictation {
                                                id,
                                                source: source.clone(),
                                                owner_token,
                                                duration_ms,
                                                replies: vec![reply],
                                            },
                                        );
                                        tracing::info!(
                                            dictation_id = id,
                                            source,
                                            "programmatic dictation submitted"
                                        );
                                    }
                                    Err(error) => {
                                        tracing::warn!(
                                            dictation_id = id,
                                            source,
                                            outcome = "worker-error",
                                            error = %error,
                                            "programmatic dictation ended"
                                        );
                                        finish_with_result(
                                            id,
                                            owner_token,
                                            vec![reply],
                                            Err(error.into()),
                                            &mut self.completions,
                                        );
                                    }
                                }
                            }
                            Finish::Discard => {
                                tracing::warn!(
                                    dictation_id = id,
                                    source,
                                    outcome = "discarded",
                                    "programmatic dictation ended"
                                );
                                finish_with_result(
                                    id,
                                    owner_token,
                                    vec![reply],
                                    Err("capture-discarded".into()),
                                    &mut self.completions,
                                );
                            }
                        }
                    }
                    RecognitionControl::Dictation(DictationControl::Cancel {
                        id,
                        owner_token,
                        reply,
                    }) => {
                        if let Some(completion) = self
                            .completions
                            .iter()
                            .rev()
                            .find(|completion| completion.matches_owner(id, &owner_token))
                            && matches!(completion.outcome, TerminalOutcome::Cancelled)
                        {
                            let _ = reply.send(Ok(()));
                            continue;
                        }
                        if self
                            .results
                            .values()
                            .any(|finishing| finishing.matches_owner(id, &owner_token))
                        {
                            let _ = reply.send(Err("dictation-finishing".into()));
                            continue;
                        }
                        if let Some(lost) = self
                            .lost
                            .take_if(|lost| lost.matches_owner(id, &owner_token))
                        {
                            tracing::info!(
                                dictation_id = id,
                                source = lost.source,
                                "programmatic dictation cancelled"
                            );
                            remember_completion(
                                &mut self.completions,
                                Completion {
                                    id,
                                    owner_token,
                                    outcome: TerminalOutcome::Cancelled,
                                },
                            );
                            let _ = reply.send(Ok(()));
                            continue;
                        }
                        if self
                            .active
                            .as_ref()
                            .is_none_or(|active| !active.matches_owner(id, &owner_token))
                        {
                            let _ = reply.send(Err("dictation-not-active".into()));
                            continue;
                        }
                        let active = self.active.take().expect("active dictation was checked");
                        tracing::info!(
                            dictation_id = id,
                            source = active.source,
                            "programmatic dictation cancelled"
                        );
                        cancel_programmatic_capture(active, input, &mut self.completions)?;
                        let _ = reply.send(Ok(()));
                    }
                    RecognitionControl::Dictation(DictationControl::Heartbeat {
                        id,
                        owner_token,
                        reply,
                    }) => {
                        let lease_deadline = if let Some(active) = self
                            .active
                            .as_mut()
                            .filter(|active| active.matches_owner(id, &owner_token))
                        {
                            &mut active.lease_deadline
                        } else if let Some(lost) = self
                            .lost
                            .as_mut()
                            .filter(|lost| lost.matches_owner(id, &owner_token))
                        {
                            &mut lost.lease_deadline
                        } else {
                            let _ = reply.send(Err("dictation-not-active".into()));
                            continue;
                        };
                        *lease_deadline = Instant::now() + LEASE;
                        let _ = reply.send(Ok(()));
                    }
                }
            }
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| lease_expired(active.lease_deadline, Instant::now()))
        {
            let expired = self.active.take().expect("expired dictation was checked");
            tracing::warn!(
                dictation_id = expired.id,
                source = expired.source,
                "programmatic dictation lease expired"
            );
            cancel_programmatic_capture(expired, input, &mut self.completions)?;
        }
        if let Some(expired) = self
            .lost
            .take_if(|lost| lease_expired(lost.lease_deadline, Instant::now()))
        {
            tracing::warn!(
                dictation_id = expired.id,
                source = expired.source,
                "programmatic dictation lease expired"
            );
            remember_completion(
                &mut self.completions,
                Completion {
                    id: expired.id,
                    owner_token: expired.owner_token,
                    outcome: TerminalOutcome::Cancelled,
                },
            );
        }
        Ok(())
    }
}

fn log_programmatic_ended(active: Option<ProgrammaticDictation>, outcome: &str) {
    if let Some(active) = active {
        tracing::warn!(
            dictation_id = active.id,
            source = active.source,
            outcome,
            "programmatic dictation ended"
        );
    }
}

/// Ends a programmatic capture the microphone cut short. The audio delivered
/// before the loss waits for the owner's `/finish`; without any, `/finish`
/// answers `microphone-lost`.
pub(super) fn programmatic_microphone_lost(
    active: Option<ProgrammaticDictation>,
    kept: Option<DictationClip>,
    outcome: &str,
    lost: &mut Option<LostProgrammaticDictation>,
    completions: &mut VecDeque<Completion>,
) {
    let Some(active) = active else {
        return;
    };
    let Some(mut clip) = kept else {
        remember_completion(
            completions,
            Completion {
                id: active.id,
                owner_token: active.owner_token.clone(),
                outcome: TerminalOutcome::Finished(Err(MICROPHONE_LOST.into())),
            },
        );
        log_programmatic_ended(Some(active), outcome);
        return;
    };
    // A held clip must not defer background work until the owner finishes.
    drop(clip.take_capture_marker());
    tracing::warn!(
        dictation_id = active.id,
        source = active.source,
        outcome,
        duration_ms = clip.duration_ms(),
        "programmatic dictation kept its audio after a microphone loss"
    );
    let previous = lost.replace(LostProgrammaticDictation {
        id: active.id,
        owner_token: active.owner_token,
        source: active.source,
        lease_deadline: active.lease_deadline,
        clip,
    });
    if let Some(previous) = previous {
        tracing::warn!(
            dictation_id = previous.id,
            source = previous.source,
            outcome = "superseded",
            "programmatic dictation ended"
        );
        remember_completion(
            completions,
            Completion {
                id: previous.id,
                owner_token: previous.owner_token,
                outcome: TerminalOutcome::Finished(Err(MICROPHONE_LOST.into())),
            },
        );
    }
}

fn cancel_programmatic_capture(
    active: ProgrammaticDictation,
    input: &DictationAudio,
    completions: &mut VecDeque<Completion>,
) -> Result<()> {
    input.cancel()?;
    remember_completion(
        completions,
        Completion {
            id: active.id,
            owner_token: active.owner_token,
            outcome: TerminalOutcome::Cancelled,
        },
    );
    Ok(())
}
