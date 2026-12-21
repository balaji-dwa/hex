use super::*;

impl CaptureHost {
    /// Ends a capture whose engine failed to start, or whose screen source
    /// gave up while it recorded: its collector exited on its own and
    /// settled the failure. Finishes an iPhone capture whose
    /// mirror ended on its own (unplugged, never found, or no camera
    /// access): what it recorded is written, or why it recorded nothing
    /// fails it.
    pub(super) fn reap(&mut self, now: CaptureInstant, audio: &impl AudioTimeline) {
        self.hud_tick(now, audio);
        if std::mem::take(&mut lock(&self.outcomes).phone_ended)
            && self
                .active
                .as_ref()
                .is_some_and(|active| active.target == TargetKind::Phone)
        {
            tracing::info!("the iPhone mirror ended; finishing its capture");
            let _ = self.end(now, audio, End::Finish);
            return;
        }
        if self.active.as_ref().is_some_and(|active| {
            active.collector.is_finished() || lock(&self.outcomes).is_settled(&active.bundle)
        }) && let Some(active) = self.active.take()
        {
            self.input.recording(None);
            microphone::hide_level();
            let _ = active.microphone.close(audio, now);
            self.hud_after_reaped(&active.bundle, now, audio);
            self.ended.push(active.collector);
        }
    }

    /// Discards the recording capture and starts `target` in one published
    /// step. Refused before the discard when no capture could start, so the
    /// recording goes on; a start that fails after it settles `Failed`.
    pub(super) fn switch(
        &mut self,
        now: CaptureInstant,
        audio: &impl AudioTimeline,
        target: CaptureTarget,
    ) -> Result<ControlReply> {
        if let Some(refused) = self.refuse_start() {
            return Ok(refused);
        }
        lock(&self.outcomes).held = true;
        let discarded = self.active.as_ref().map(|active| active.bundle.clone());
        // Output stays muted or media paused from one capture to the next.
        let quiet = self.active.as_mut().and_then(|active| active.quiet.take());
        let clip = self.active.as_ref().is_some_and(|active| active.clip);
        let switched = self
            .end(now, audio, End::Discard)
            .and_then(|_| self.begin(now, audio, target, quiet, clip, false));
        let mut outcomes = lock(&self.outcomes);
        if let (Some(bundle), true) = (discarded, self.active.is_none()) {
            let error = match &switched {
                Err(error) => format!("{error:#}"),
                Ok(ControlReply::Error { message, .. }) => message.clone(),
                Ok(_) => "the capture could not start".into(),
            };
            outcomes.fail_switch(bundle, error);
        }
        outcomes.release();
        switched
    }

    /// The session that applies "While dictating" to a capture starting
    /// now. Sending it never blocks: the environment's own thread mutes or
    /// pauses.
    pub(super) fn quiet(&self) -> Option<Quiet> {
        let environment = self.environment.as_ref()?;
        #[cfg(test)]
        if let Some(behavior) = self.audio_behavior {
            return Some(environment.begin_capture(behavior));
        }
        let behavior = crate::app_settings::recording_audio_behavior();
        Some(environment.begin_capture(behavior))
    }

    /// Why no capture can start now, besides one already recording.
    pub(super) fn refuse_start(&self) -> Option<ControlReply> {
        if self.finisher.is_none() {
            return Some(ControlReply::error("busy", "Hex is stopping"));
        }
        let writing = lock(&self.outcomes).finishing_count();
        (writing >= MAX_FINISHING).then(|| {
            ControlReply::error(
                "busy",
                format!("{writing} captures are still being written; try again shortly"),
            )
        })
    }

    /// Starts a capture, holding "While dictating" with `quiet` when a
    /// switch carries the previous capture's session over; `clip` makes it
    /// a Screenshots recording.
    pub(super) fn begin(
        &mut self,
        now: CaptureInstant,
        audio: &impl AudioTimeline,
        target: CaptureTarget,
        quiet: Option<Quiet>,
        clip: bool,
        shift_start: bool,
    ) -> Result<ControlReply> {
        if self.is_recording() {
            return Ok(self.report(false, None));
        }
        if let Some(refused) = self.refuse_start() {
            if clip && !cfg!(test) {
                tracing::warn!(?refused, "clip start refused");
                crate::feedback::play(crate::feedback::Tone::Error);
            }
            return Ok(refused);
        }
        // A Screenshots recording keeps the microphone it asks for; every
        // other capture copies the dictation timeline.
        let screenshots = clip.then(crate::app_settings::screenshot_settings);
        let choice = match &screenshots {
            Some(settings) => {
                microphone::Choice::of(&settings.record_microphone, audio.device_name().as_deref())
            }
            None => microphone::Choice::Timeline,
        };
        let silent = choice == microphone::Choice::Silent;
        // Never in tests: their engine records no screen.
        if !cfg!(test)
            && let Some((need, _)) =
                permissions::missing_for(target != CaptureTarget::Phone, !silent, !clip)
        {
            // A Screenshots recording (`clip`) goes back to its picker once
            // the grant is made; any other capture records the screen.
            permissions::report_capture(need, clip);
            return Ok(ControlReply::error(
                "permission",
                format!("{} is off for Hex", need.name()),
            ));
        }
        let Some((jobs, _)) = &self.finisher else {
            if clip && !cfg!(test) {
                crate::feedback::play(crate::feedback::Tone::Error);
            }
            return Ok(ControlReply::error("busy", "Hex is stopping"));
        };
        self.ended.retain(|collector| !collector.is_finished());
        // Recordings stage independently of Annotate's capture folder; only
        // Annotate captures write into the annotations root.
        let bundle_parent = if clip {
            self.clip_staging_dir()?
        } else {
            self.captures_dir
                .clone()
                .unwrap_or_else(|| crate::app_settings::capture_settings().captures_dir())
        };
        let bundle = new_bundle_dir(&bundle_parent)?;
        let (sink, chunks) = mpsc::sync_channel(SINK_CAPACITY);
        // "While dictating" quiets the computer for a voice over it; a
        // recording of the computer's own sound, or with no voice, keeps it.
        let quiet = if screenshots
            .as_ref()
            .is_some_and(|settings| !wants_quiet(settings.record_system_audio, &choice))
        {
            drop(quiet);
            None
        } else {
            quiet.or_else(|| self.quiet())
        };
        let microphone = match microphone::Microphone::open(choice, audio, sink, now) {
            Ok(microphone) => microphone,
            Err(error) => {
                remove_bundle(&bundle);
                return Err(error);
            }
        };
        // Unfinished from here until its collector or the finisher settles
        // it, whatever stop or cancel does meanwhile.
        lock(&self.outcomes).start(bundle.clone(), now, target.kind(), clip);
        if !clip {
            self.input.recording(Some(&bundle));
        }
        let (seal, sealed) = mpsc::sync_channel(1);
        let words_cancel = transcribe_cpp::CancelToken::new();
        let collector = {
            let words_cancel = words_cancel.clone();
            let engine = self.engine.clone();
            let recording = bundle.clone();
            let jobs = jobs.clone();
            let outcomes = self.outcomes.clone();
            let input = self.input.clone();
            thread::Builder::new()
                .name("capture-audio".into())
                .spawn(move || {
                    let movie = movie_for(clip, &crate::app_settings::screenshot_settings());
                    let start = engine
                        .target(target)
                        .map(|target| start_request(now, recording.clone(), target, movie, clip));
                    collect(
                        &*engine,
                        start,
                        &recording,
                        chunks,
                        sealed,
                        &jobs,
                        &outcomes,
                        &input,
                        silent,
                        clip,
                        shift_start,
                        words_cancel,
                        None,
                    );
                })
        };
        let collector = match collector {
            Ok(handle) => handle,
            Err(error) => {
                let _ = microphone.close(audio, now);
                remove_bundle(&bundle);
                lock(&self.outcomes)
                    .settle(bundle.clone(), CaptureEnd::Failed(format!("{error:#}")));
                return Err(error.into());
            }
        };
        tracing::info!(bundle = %bundle.display(), ?target, "capture started");
        microphone.show_level(clip);
        self.active = Some(Active {
            bundle,
            t0: now,
            target: target.kind(),
            seal,
            collector,
            words_cancel,
            quiet,
            clip,
            microphone,
        });
        if !clip && self.features.annotate {
            self.find_phone();
        }
        Ok(self.report(true, None))
    }

    pub(super) fn end(
        &mut self,
        now: CaptureInstant,
        audio: &impl AudioTimeline,
        end: End,
    ) -> Result<ControlReply> {
        self.end_with_hud_reply(now, audio, end, None)
    }

    pub(super) fn end_with_hud_reply(
        &mut self,
        now: CaptureInstant,
        audio: &impl AudioTimeline,
        end: End,
        reply: Option<hud::HudReply>,
    ) -> Result<ControlReply> {
        let Some(mut active) = self.active.take() else {
            #[cfg(target_os = "macos")]
            if self.replay.is_narrating() {
                let ended = self.replay.narrating_bundle();
                match end {
                    End::Finish => {
                        let finisher = self.finisher.as_ref().map(|(jobs, _)| jobs);
                        self.replay
                            .finish_shortcut(now, audio, finisher, &self.outcomes);
                        return Ok(self.report(true, ended));
                    }
                    End::Cancel | End::Discard => {
                        self.replay
                            .cancel_narration_with(now, end, audio, &self.outcomes);
                        return Ok(
                            self.report(true, (end != End::Discard).then_some(ended).flatten())
                        );
                    }
                }
            }
            return Ok(self.report(false, None));
        };
        if end != End::Finish {
            active.words_cancel.cancel();
        }
        // Input after the stop belongs to no capture.
        self.input.recording(None);
        microphone::hide_level();
        drop(active.quiet.take());
        let closed = active.microphone.close(audio, now).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not close the capture sink");
            None
        });
        let hud = self.hud_prepare_end(&active.bundle, end, now, audio, reply);
        let seal = match end {
            End::Finish => Seal::Finish {
                through: now,
                closed,
                hud,
            },
            End::Cancel | End::Discard => Seal::Cancel { hud },
        };
        lock(&self.outcomes).stopped(&active.bundle, end);
        if let Err(error) = active.seal.send(seal)
            && let Some(pending) = error.0.into_hud()
        {
            tracing::warn!("the capture collector exited before its stop seal");
            hud::spawn_abandon(pending);
        }
        self.ended.push(active.collector);
        tracing::info!(bundle = %active.bundle.display(), ?end, "capture ended");
        let ended = (end != End::Discard).then_some(active.bundle);
        Ok(self.report(true, ended))
    }

    /// Pastes or opens the newest written capture on a thread of its own,
    /// one at a time: pasting waits on the pasteboard and the app in front.
    pub(super) fn hand_off(&self, how: HandOff, shown: Option<PathBuf>) -> Result<ControlReply> {
        let bundle = shown
            .or_else(|| {
                lock(&self.outcomes)
                    .last
                    .as_ref()
                    .filter(|last| last.stage == Stage::Done)
                    .map(|last| last.bundle.clone())
            })
            .ok_or_else(|| eyre!("no written capture"))?;
        let started = spawn_hand_off(how, bundle, self.outcomes.clone())?;
        Ok(self.report(started, None))
    }

    /// Hands the capsule's route command to the `capture-route` thread,
    /// which acts on the newest capture.
    pub(super) fn route(&self, job: routing::Job) -> ControlReply {
        if !self.routes.as_ref().is_some_and(|routes| routes.send(job)) {
            return ControlReply::error("busy", "the capture router is not taking requests");
        }
        self.report(true, None)
    }

    pub(super) fn report(&self, changed: bool, ended: Option<PathBuf>) -> ControlReply {
        let outcomes = lock(&self.outcomes);
        let live_bundle = self.live_recording();
        let (state, bundle, elapsed_ms) = match &live_bundle {
            Some((bundle, t0)) => (
                ScrawlCaptureState::Recording,
                Some(bundle.clone()),
                Some(CaptureInstant::now().duration_since(*t0).as_millis() as u64),
            ),
            None => (ScrawlCaptureState::Idle, ended, None),
        };
        ControlReply::ScrawlCapture(Box::new(ScrawlCaptureReport {
            changed,
            state,
            bundle,
            elapsed_ms,
            finishing: outcomes
                .finishing_bundles(live_bundle.as_ref().map(|(bundle, _)| bundle.as_path())),
            last: outcomes.last.as_ref().map(SettledCapture::outcome),
        }))
    }
}

/// While captures are on, notes every couple of seconds whether Scrawl's own
/// app runs: it then owns the capture shortcut, and Hex doesn't match it.
pub(super) fn watch_scrawl() {
    const EVERY: Duration = Duration::from_secs(2);
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if !crate::app_settings::capture_on() {
        crate::app_settings::set_scrawl_app_running(false);
        return;
    }
    let mut last = LAST.lock().unwrap_or_else(|error| error.into_inner());
    if last.is_some_and(|at| at.elapsed() < EVERY) {
        return;
    }
    *last = Some(Instant::now());
    let running = scrawl_running();
    if running != crate::app_settings::scrawl_app_running() {
        tracing::info!(
            running,
            "Scrawl's app owns the capture shortcut while it runs"
        );
    }
    crate::app_settings::set_scrawl_app_running(running);
}

/// Whether Scrawl's own app (`dev.kitlangton.scrawl`) runs. Safe off the
/// main thread.
pub fn scrawl_running() -> bool {
    #[cfg(target_os = "macos")]
    return objc2::rc::autoreleasepool(|_| scrawl_capture::capture::is_scrawl_app_running());
    // Scrawl's app is macOS's.
    #[cfg(not(target_os = "macos"))]
    false
}

/// Asks Scrawl's own app to quit, as "Use Hex for annotations" does.
#[cfg(target_os = "macos")]
pub fn quit_scrawl() {
    use objc2_app_kit::NSRunningApplication;
    use objc2_foundation::NSString;
    objc2::rc::autoreleasepool(|_| {
        for app in NSRunningApplication::runningApplicationsWithBundleIdentifier(
            &NSString::from_str(scrawl_capture::capture::SCRAWL_BUNDLE_ID),
        ) {
            if !app.terminate() {
                tracing::warn!("Scrawl did not agree to quit");
            }
        }
    });
}
