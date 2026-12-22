use super::*;

impl CaptureHost {
    /// The host when either Annotate (`capture.enabled`) or screen
    /// recording (`screen_recording_on`) is on; otherwise `None`, and no
    /// engine, thread, sink, or folder is created.
    pub fn start(
        engine: Option<Arc<TranscriptionEngine>>,
        environment: &Environment,
    ) -> Option<Self> {
        #[cfg(not(target_os = "macos"))]
        staging::startup();
        let features = Features::current();
        if !features.any() {
            // Slippy leases the listener independently of standalone Annotate.
            #[cfg(target_os = "macos")]
            if let Some(engine) = engine.as_ref() {
                use_engine(engine);
            }
            return None;
        }
        #[cfg(target_os = "macos")]
        let _ = screen_access();
        if features.annotate {
            tracing::info!("Annotate is on: `hex annotate` is available");
        }
        if features.recording {
            tracing::info!("screen recording is on");
        }
        let host = shared_engine(engine.as_ref()).and_then(|engine| {
            let outcomes = Arc::new(Mutex::new(Outcomes::owned_by_host(&outcomes::FEED)));
            let mut host = Self::with_outcomes(engine, None, outcomes, features)?;
            host.environment = Some(environment.clone());
            host.sync_annotate_services()?;
            Ok(host)
        });
        host.inspect_err(|error| tracing::warn!(%error, "could not start the capture host"))
            .ok()
    }

    /// Starts or stops the host as Annotate and screen recording are turned
    /// on and off, and updates which feature may steer an active capture.
    /// Turning both off cancels the active capture and stops every thread.
    pub fn reconcile(
        host: &mut Option<Self>,
        engine: Option<&Arc<TranscriptionEngine>>,
        environment: &Environment,
        audio: &impl AudioTimeline,
    ) {
        static RETRY_AT: Mutex<Option<Instant>> = Mutex::new(None);
        watch_scrawl();
        let features = Features::current();
        // A v15 HUD recording keeps its host and clip alive until the person
        // finishes or discards it, even when settings or labs turn off.
        let wanted = features.any() || host.as_ref().is_some_and(CaptureHost::hud_recording_active);
        match (host.is_some(), wanted) {
            (false, true) => {
                let mut retry_at = RETRY_AT.lock().unwrap_or_else(|error| error.into_inner());
                if retry_at.is_some_and(|at| Instant::now() < at) {
                    return;
                }
                *host = Self::start(engine.cloned(), environment);
                if let Some(started) = host {
                    started.replay.reconcile(audio, &started.outcomes);
                }
                *retry_at = host.is_none().then(|| Instant::now() + START_RETRY);
            }
            (false, false) => {
                *RETRY_AT.lock().unwrap_or_else(|error| error.into_inner()) = None;
            }
            (true, false) => {
                if let Some(stopped) = host.take() {
                    tracing::info!("captures turned off");
                    stopped.retire_async(audio);
                }
            }
            (true, true) => {
                if let Some(host) = host {
                    if host.features != features {
                        host.set_features(features, audio);
                        if let Err(error) = host.sync_annotate_services() {
                            tracing::warn!(%error, "could not update capture services");
                        }
                    }
                    host.reap(CaptureInstant::now(), audio);
                    host.replay.reconcile(audio, &host.outcomes);
                }
            }
        }
    }

    #[cfg_attr(
        not(any(test, all(debug_assertions, target_os = "macos"))),
        allow(dead_code)
    )]
    pub(super) fn with(
        engine: Arc<dyn CaptureEngine>,
        captures_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let mut host = Self::with_outcomes(
            engine,
            captures_dir,
            SharedOutcomes::default(),
            Features {
                annotate: true,
                recording: true,
            },
        )?;
        host.start_routes()?;
        Ok(host)
    }

    pub(super) fn with_outcomes(
        engine: Arc<dyn CaptureEngine>,
        captures_dir: Option<PathBuf>,
        outcomes: SharedOutcomes,
        features: Features,
    ) -> Result<Self> {
        scrawl_capture::capture::set_clock(|| CaptureInstant::now().as_nanos());
        *LIVE_OUTCOMES
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Arc::downgrade(&outcomes);
        let route_jobs = Arc::new(Mutex::new(None));
        let (jobs, queued) = mpsc::sync_channel(MAX_FINISHING);
        let finisher = {
            let outcomes = outcomes.clone();
            let route_jobs = route_jobs.clone();
            thread::Builder::new()
                .name("capture-finish".into())
                .spawn(move || delivery::finish_captures(queued, outcomes, &route_jobs))?
        };
        Ok(Self {
            engine,
            captures_dir,
            active: None,
            input: LiveInput::shared()?,
            retention: None,
            outcomes,
            finisher: Some((jobs, finisher)),
            features,
            routes: None,
            route_jobs,
            ended: Vec::new(),
            looking: Arc::default(),
            environment: None,
            replay: replay::Controller::default(),
            #[cfg(all(target_os = "macos", hex_capture))]
            hud: hud::Engine::default(),
            #[cfg(test)]
            audio_behavior: None,
        })
    }

    /// The one active recording (a normal capture or a macOS replay
    /// narration), as a single authority for start/stop/status checks.
    pub(super) fn live_recording(&self) -> Option<(PathBuf, CaptureInstant)> {
        self.active
            .as_ref()
            .map(|active| (active.bundle.clone(), active.t0))
            .or_else(|| {
                self.replay
                    .narrating_bundle()
                    .zip(self.replay.narrating_since())
            })
    }

    pub(super) fn is_recording(&self) -> bool {
        self.active.is_some() || self.replay.is_narrating()
    }

    /// Whether a capture is recording, and since when. A capture whose
    /// engine failed to start is ended first, so it never turns the next
    /// shortcut press into a stop.
    pub fn recording_since(&mut self, audio: &impl AudioTimeline) -> Option<CaptureInstant> {
        self.reap(CaptureInstant::now(), audio);
        self.live_recording().map(|(_, since)| since)
    }

    /// What the host is doing for the capture shortcut pressed at `at`.
    pub fn shortcut_activity(
        &mut self,
        at: CaptureInstant,
        audio: &impl AudioTimeline,
    ) -> ShortcutActivity {
        if picking() || suggesting() {
            return ShortcutActivity::Capsule;
        }
        match self.recording_since(audio) {
            Some(t0) => ShortcutActivity::Recording {
                elapsed: at.checked_duration_since(t0).unwrap_or_default(),
            },
            None => ShortcutActivity::Free,
        }
    }

    /// Carries out a capture shortcut action ([`CaptureShortcut`]), with the
    /// error tone when it does nothing.
    #[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
    pub fn shortcut(&mut self, action: ShortcutAction, audio: &impl AudioTimeline) -> ControlReply {
        self.shortcut_at(action, CaptureInstant::now(), audio)
    }

    pub fn shortcut_at(
        &mut self,
        action: ShortcutAction,
        at: CaptureInstant,
        audio: &impl AudioTimeline,
    ) -> ControlReply {
        #[cfg(not(target_os = "macos"))]
        let _ = at;
        // Every capture-shortcut action is Annotate's (record, finish, pick,
        // replay). Recording uses Stop/Cancel or its own shortcut; when only
        // recording is on, an Annotate chord starts or stops nothing.
        if !self.features.annotate
            && !matches!(action, ShortcutAction::None | ShortcutAction::Cancel)
        {
            return Self::feature_off("Annotate");
        }
        let action = match action {
            ShortcutAction::Record => ScrawlCaptureAction::Start,
            ShortcutAction::Finish => ScrawlCaptureAction::Stop,
            ShortcutAction::Pick => {
                capsule_key(CapsuleKey::Shortcut);
                return self.report(false, None);
            }
            #[cfg(target_os = "macos")]
            ShortcutAction::ReplayBegin => {
                let busy = self.active.is_some();
                let refusal = self.refuse_start();
                let environment = self.environment.clone();
                #[cfg(test)]
                let audio_behavior = self.audio_behavior;
                let captures_dir = self.captures_dir.clone();
                let outcomes = self.outcomes.clone();
                self.replay.begin_shortcut(
                    at,
                    busy,
                    refusal,
                    captures_dir.as_deref(),
                    audio,
                    || {
                        let env = environment.as_ref()?;
                        #[cfg(test)]
                        if let Some(behavior) = audio_behavior {
                            return Some(env.begin_capture(behavior));
                        }
                        Some(env.begin_capture(crate::app_settings::recording_audio_behavior()))
                    },
                    &outcomes,
                );
                return self.report(self.replay.is_narrating(), None);
            }
            #[cfg(target_os = "macos")]
            ShortcutAction::ReplayFinish => {
                let ended = self.replay.narrating_bundle();
                let finisher = self.finisher.as_ref().map(|(jobs, _)| jobs);
                self.replay
                    .finish_shortcut(at, audio, finisher, &self.outcomes);
                return self.report(ended.is_some(), ended);
            }
            #[cfg(target_os = "macos")]
            ShortcutAction::ReplayCancel => {
                self.replay.cancel_narration(at, audio, &self.outcomes);
                return self.report(false, None);
            }
            ShortcutAction::None | ShortcutAction::Cancel => return self.report(false, None),
        };
        let reply = self.control(action, audio);
        if let ControlReply::Error { code, message, .. } = &reply {
            tracing::warn!(code, message, "the capture shortcut did nothing");
            // The capsule's permission helper says what's missing.
            if code == "permission" {
                return reply;
            }
            crate::feedback::play(crate::feedback::Tone::Error);
        }
        reply
    }

    /// `hex annotate draw` (Linux, for desktops without the shortcuts
    /// portal): while a capture records it turns the pen on or off;
    /// otherwise it starts one and arms the pen to turn on once its engine
    /// attaches.
    #[cfg(target_os = "linux")]
    pub fn draw_shortcut(&mut self, audio: &impl AudioTimeline) {
        if !self.features.annotate {
            return;
        }
        if self.recording_since(audio).is_some() {
            toggle_pen();
            return;
        }
        if !matches!(
            self.shortcut(ShortcutAction::Record, audio),
            ControlReply::Error { .. }
        ) {
            drawing::arm_pen_on_attach();
        }
    }

    /// The Annotate key went down (Linux: the portal's Activated, or the
    /// X11 grab's press; Windows: the keyboard hook). Nothing recording, it
    /// starts one; recording, it waits to see whether this is a tap or a
    /// hold ([`Self::annotate_up`]).
    #[cfg(not(target_os = "macos"))]
    pub fn annotate_down(&mut self, audio: &impl AudioTimeline) {
        if !self.features.annotate {
            return;
        }
        match self.shortcut_activity(CaptureInstant::now(), audio) {
            ShortcutActivity::Recording { elapsed } if elapsed < SHORTCUT_DEBOUNCE => {}
            ShortcutActivity::Recording { .. } => annotate_key_down(),
            activity => {
                self.shortcut(activity.on_press(), audio);
            }
        }
    }

    /// The Annotate key came up: a tap stops the recording, a hold only
    /// stops drawing.
    #[cfg(not(target_os = "macos"))]
    pub fn annotate_up(&mut self, audio: &impl AudioTimeline) {
        let tap = annotate_key_up() == KeyUp::Tap;
        if tap && self.features.annotate {
            self.shortcut(ShortcutAction::Finish, audio);
        }
    }

    /// The Trash retention uses: Linux has no `trash` command, so it moves
    /// media to the freedesktop.org Trash itself; elsewhere Scrawl's own
    /// trasher does (the Recycle Bin on Windows, `/usr/bin/trash` on macOS).
    pub(super) fn retention_trasher(path: &Path) -> anyhow::Result<()> {
        #[cfg(target_os = "linux")]
        {
            crate::meeting::move_to_trash(path).map_err(|error| anyhow::anyhow!("{error:#}"))
        }
        #[cfg(not(target_os = "linux"))]
        {
            scrawl_capture::retention::trash(path)
        }
    }

    /// The `capture-retention` thread: Scrawl's cleanup of the captures
    /// folder with `capture.*`'s policy, a while after the host starts and
    /// hourly, never while a capture records or is written, and never while
    /// Scrawl's own app runs (it cleans the folder itself).
    pub(super) fn start_retention(&mut self) -> Result<()> {
        let (nudge, nudged) = mpsc::sync_channel(1);
        let outcomes = self.outcomes.clone();
        let thread = thread::Builder::new()
            .name("capture-retention".into())
            .spawn(move || {
                let mut wait = RETENTION_FIRST;
                loop {
                    match nudged.recv_timeout(wait) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                    if !lock(&outcomes).idle() || crate::app_settings::scrawl_app_running() {
                        wait = Duration::from_secs(60);
                        continue;
                    }
                    let settings = crate::app_settings::capture_settings();
                    let captures = settings.captures_dir();
                    if captures.is_dir() {
                        scrawl_capture::retention::clean_annotations(
                            &captures,
                            &settings.retention(),
                            &Self::retention_trasher,
                        );
                    }
                    wait = RETENTION_EVERY;
                }
            })?;
        self.retention = Some((nudge, thread));
        Ok(())
    }

    pub fn control(
        &mut self,
        action: ScrawlCaptureAction,
        audio: &impl AudioTimeline,
    ) -> ControlReply {
        let now = CaptureInstant::now();
        self.reap(now, audio);
        let result = match action {
            ScrawlCaptureAction::Start => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                self.begin(now, audio, CaptureTarget::Pointer, None, false, false)
            }
            ScrawlCaptureAction::Stop => self.end(now, audio, End::Finish),
            ScrawlCaptureAction::Cancel => self.end(now, audio, End::Cancel),
            ScrawlCaptureAction::Toggle if self.recording_since(audio).is_some() => {
                self.end(now, audio, End::Finish)
            }
            ScrawlCaptureAction::Toggle => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                self.begin(now, audio, CaptureTarget::Pointer, None, false, false)
            }
            ScrawlCaptureAction::Status => Ok(self.report(false, None)),
            ScrawlCaptureAction::Replay => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                let busy = self.active.is_some();
                let refusal = self.refuse_start();
                let finisher = self.finisher.as_ref().map(|(jobs, _)| jobs);
                return match self.replay.export_cli(
                    now,
                    busy,
                    refusal,
                    self.captures_dir.as_deref(),
                    finisher,
                    &self.outcomes,
                ) {
                    Ok(bundle) => self.report(true, Some(bundle)),
                    Err(reply) => reply,
                };
            }
        };
        result.unwrap_or_else(|error| ControlReply::error("failed", format!("{error:#}")))
    }

    /// Carries out the capture capsule's [`CaptureCommand`]. Annotate and
    /// recording commands are authorized separately; Stop, Cancel and
    /// Discard remain available so an active recording can always end.
    pub fn command(&mut self, command: CaptureCommand, audio: &impl AudioTimeline) -> ControlReply {
        let now = CaptureInstant::now();
        self.reap(now, audio);
        let result = match command {
            CaptureCommand::Start(target) => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                self.begin(now, audio, target, None, false, false)
            }
            CaptureCommand::StartShift(target) => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                self.begin(now, audio, target, None, false, true)
            }
            CaptureCommand::Clip(target) => {
                if let Err(reply) = self.require_recording() {
                    return reply;
                }
                #[cfg(not(target_os = "macos"))]
                if !crate::app_settings::screenshot_settings().record_save_file {
                    return ControlReply::error(
                        "disabled",
                        "Enable Save file to record the screen",
                    );
                }
                self.begin(now, audio, target, None, true, false)
            }
            CaptureCommand::FindPhone => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                self.find_phone();
                Ok(self.report(false, None))
            }
            CaptureCommand::Discard => self.end(now, audio, End::Discard),
            CaptureCommand::Switch(target) => {
                let switching_clip = self.active.as_ref().is_some_and(|active| active.clip);
                let allowed = if switching_clip {
                    self.require_recording()
                } else {
                    self.require_annotate()
                };
                if let Err(reply) = allowed {
                    return reply;
                }
                self.switch(now, audio, target)
            }
            CaptureCommand::Send { to, always } => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                Ok(self.route(routing::Job::Send { to, always }))
            }
            CaptureCommand::SaveRule(kind, key, target) => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                Ok(self.route(routing::Job::SaveRule { kind, key, target }))
            }
            CaptureCommand::Undo => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                Ok(self.route(routing::Job::Undo))
            }
            CaptureCommand::Hold(on) => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                Ok(self.route(routing::Job::Hold(on)))
            }
            CaptureCommand::Copy(bundle) => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                self.hand_off(HandOff::Copy, Some(bundle))
            }
            CaptureCommand::Paste(bundle) => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                self.hand_off(HandOff::Paste, Some(bundle))
            }
            CaptureCommand::Inspect => {
                if let Err(reply) = self.require_annotate() {
                    return reply;
                }
                self.hand_off(HandOff::Inspect, None)
            }
            #[cfg(all(target_os = "macos", hex_capture))]
            CaptureCommand::Hud(command) => self.hud_command(command, now, audio),
        };
        result.unwrap_or_else(|error| ControlReply::error("failed", format!("{error:#}")))
    }

    /// Cancels a recording capture, as when Hex quits, and waits a bounded
    /// time for its cleanup and for captures still writing. Quitting stops
    /// their transcription, so they keep their audio without words.
    pub fn shutdown(&mut self, audio: &impl AudioTimeline) {
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        self.stop_active(audio);
        self.join_workers(deadline);
    }

    pub(super) fn retire_async(mut self, audio: &impl AudioTimeline) {
        self.stop_active(audio);
        lock(&self.outcomes).retire();
        if cfg!(test) || crate::desktop::process_exit::quitting() {
            self.join_workers(Instant::now() + SHUTDOWN_WAIT);
            return;
        }
        let spawned = thread::Builder::new()
            .name("capture-shutdown".into())
            .spawn(move || {
                self.join_workers(Instant::now() + SHUTDOWN_WAIT);
            });
        if spawned.is_err() {
            // Fall back cleanly on thread exhaustion.
            let _ = spawned;
        }
    }

    pub(super) fn stop_active(&mut self, audio: &impl AudioTimeline) {
        let now = CaptureInstant::now();
        if self.active.is_some() {
            let _ = self.end(now, audio, End::Cancel);
        }
        #[cfg(target_os = "macos")]
        self.replay.cancel_narration(now, audio, &self.outcomes);
    }

    pub(super) fn join_workers(&mut self, deadline: Instant) {
        struct DummyAudio;
        impl AudioTimeline for DummyAudio {
            fn open_sink(
                &self,
                _: SyncSender<CaptureAudio>,
                _: CaptureInstant,
            ) -> Result<CaptureLease> {
                Ok(CaptureLease::fresh())
            }
            fn close_sink(
                &self,
                _: CaptureLease,
                _: CaptureInstant,
            ) -> Result<Option<CaptureSinkClosed>> {
                Ok(None)
            }
        }
        self.replay
            .shutdown(CaptureInstant::now(), deadline, &DummyAudio, &self.outcomes);
        for collector in std::mem::take(&mut self.ended) {
            join_by(collector, deadline, "capture-audio");
        }
        if let Some((jobs, finisher)) = self.finisher.take() {
            drop(jobs);
            join_by(finisher, deadline, "capture-finish");
        }
        if self.routes.is_some() {
            self.stop_routes(deadline);
        }
        if let Some((nudge, retention)) = self.retention.take() {
            // Dropping the nudge disconnects the thread at once. Give it a
            // floor of grace: an earlier join that ran out the deadline must
            // not turn its clean exit into a false "did not stop in time".
            drop(nudge);
            let grace = deadline.max(Instant::now() + RETENTION_GRACE);
            join_by(retention, grace, "capture-retention");
        }
        self.hud_shutdown();
        lock(&self.outcomes).retire();
    }

    /// Looks for a cabled iPhone on a `capture-phone` thread, one look at a
    /// time, and publishes what it finds as [`CaptureSnapshot::phone`].
    pub(super) fn find_phone(&self) {
        if self.looking.swap(true, Ordering::AcqRel) {
            return;
        }
        let looking = self.looking.clone();
        let engine = self.engine.clone();
        let outcomes = self.outcomes.clone();
        let spawned = thread::Builder::new()
            .name("capture-phone".into())
            .spawn(move || {
                let phone = engine
                    .phones()
                    .inspect_err(|error| tracing::debug!(%error, "could not look for an iPhone"))
                    .ok()
                    .and_then(|phones| phones.into_iter().next());
                lock(&outcomes).phone(phone);
                looking.store(false, Ordering::Release);
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "could not look for an iPhone");
            self.looking.store(false, Ordering::Release);
        }
    }
}
