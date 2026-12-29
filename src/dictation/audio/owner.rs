use super::*;

impl Owner {
    pub(super) fn run(mut self) {
        loop {
            let next_command = match self.commands.try_recv() {
                Ok(command) => Some(command),
                Err(TryRecvError::Disconnected) => break,
                Err(TryRecvError::Empty) if !self.input.is_active() => {
                    let Ok(command) = self.commands.recv() else {
                        break;
                    };
                    Some(command)
                }
                Err(TryRecvError::Empty) => None,
            };
            if let Some(command) = next_command {
                if !self.handle(command) {
                    break;
                }
                self.reconcile_input();
                continue;
            }
            let capture_idle = self.input_idle();
            let event = self
                .input
                .recv_timeout(Duration::from_millis(10), capture_idle);
            self.handle_input(event);
            // The environment reports output suppression from its own
            // thread, so the head rises here, before the next chunk or the
            // finish finalizes the stream (#2338).
            self.capture.apply_suppression_report();
            self.reconcile_input();
        }
    }

    pub(super) fn handle(&mut self, command: Command) -> bool {
        match command {
            Command::SetHotkeyRemote(remote) => self.hotkey_remote = remote,
            Command::Start {
                at,
                kind,
                partials,
                reply,
            } => {
                // Labs › Stop phrase: a new capture listens for the phrase
                // from its own words.
                self.stop_phrase = crate::dictation::stop_phrase::Detector::new();
                // Draining can discover a failure belonging to the previous capture or idle
                // period. Validate and advance the new capture only after that drain.
                if self.input.is_open() && !self.input.is_recovering() {
                    self.drain_through(at);
                }
                if self.input.is_recovering() {
                    // A stalled stream waits out a growing backoff; the press
                    // asks for the microphone now, though it still cannot
                    // capture until the stream opens.
                    self.input.retry_now();
                    let _ = reply.send(false);
                    return true;
                }
                #[cfg(hex_capture)]
                if let Some(mask) = self.capture_sink.as_ref().and_then(|s| s.mask.as_ref()) {
                    mask.begin(at);
                }
                self.state.capture_generation.fetch_add(1, Ordering::AcqRel);
                // Before the capture can stream: its demand decides whether
                // the stream publishes text.
                self.client_partials = partials.map(ClientPartials::new);
                if self.input.is_open() {
                    self.start_capture_at(kind, at);
                } else {
                    self.capture.cancel();
                    self.enter(CaptureSlot::Pending(PendingCapture {
                        at,
                        kind,
                        intentional_at: None,
                        _capture: CaptureMarker::new(),
                    }));
                    self.input.request_open();
                }
                let _ = reply.send(true);
            }
            Command::BecomeIntentional { at, reply } => {
                self.drain_through(at);
                let became_intentional = match &mut self.slot {
                    CaptureSlot::Pending(pending) => {
                        pending.mark_intentional(at);
                        false
                    }
                    CaptureSlot::Recording { .. } => {
                        let became = self.capture.become_intentional(at);
                        self.first_audio.became_intentional(became)
                    }
                    CaptureSlot::Idle => false,
                };
                let _ = reply.send(became_intentional);
            }
            Command::MarkIntentional { reply } => {
                let became_intentional = match &mut self.slot {
                    CaptureSlot::Pending(pending) => {
                        pending
                            .mark_intentional(pending.at + crate::dictation::MINIMUM_HOLD_DURATION);
                        false
                    }
                    CaptureSlot::Recording { .. } => {
                        let became = self.capture.mark_intentional();
                        self.first_audio.became_intentional(became)
                    }
                    CaptureSlot::Idle => false,
                };
                let _ = reply.send(became_intentional);
            }
            Command::Finish { at, tail, reply } => {
                self.finish_capture(at, FinishTail::After(tail), reply);
            }
            Command::FinishImmediately { at, reply } => {
                self.finish_capture(at, FinishTail::Immediate, reply);
            }
            #[cfg(hex_capture)]
            Command::CancelSpoken { at, reply } => {
                let bluetooth = self.teardowns_bluetooth();
                let environment = bluetooth
                    .then(|| self.capture.take_recording_environment())
                    .flatten();
                let samples = match self.slot {
                    CaptureSlot::Pending(_) => {
                        if !self.input.is_open() && !self.capture_sink_open() {
                            self.input.cancel_open();
                        }
                        self.capture.cancel();
                        Vec::new()
                    }
                    CaptureSlot::Recording { .. } => {
                        match self.capture.finish_with_tail(at, Duration::ZERO) {
                            Finish::Transcribe(clip) => clip.into_cancel_samples(),
                            Finish::Discard => Vec::new(),
                        }
                    }
                    CaptureSlot::Idle => Vec::new(),
                };
                self.leave();
                if bluetooth {
                    self.teardown_bluetooth_environment(environment, false);
                }
                let _ = reply.send(samples);
            }
            Command::Cancel { reply } => {
                if !self.input.is_open() && !self.capture_sink_open() {
                    self.input.cancel_open();
                }
                let bluetooth = self.teardowns_bluetooth();
                let environment = bluetooth
                    .then(|| self.capture.take_recording_environment())
                    .flatten();
                self.capture.cancel();
                self.leave();
                if bluetooth {
                    self.teardown_bluetooth_environment(environment, false);
                }
                let _ = reply.send(());
            }
            Command::SelectMicrophone { revision, device } => {
                let was_bluetooth = self.is_bluetooth();
                self.input.request_selection(revision, device.as_deref());
                self.after_selecting_microphone(was_bluetooth, device.as_deref());
            }
            Command::PinMicrophone { device, reply } => {
                let cold = match device {
                    Some(_) if !self.input_idle() => None,
                    Some(device) => {
                        let elsewhere = !self.input.is_open() || self.input.device_name() != device;
                        if elsewhere && self.input.is_active() {
                            self.close_input();
                        }
                        self.input.pin_capture_device(Some(device));
                        Some(elsewhere)
                    }
                    None => {
                        self.input.pin_capture_device(None);
                        Some(false)
                    }
                };
                let _ = reply.send(cold);
            }
            Command::SetReleaseWhileIdle(release) => {
                let turning_warm = self.release_while_idle && !release;
                self.release_while_idle = release;
                // A policy-driven reopen is a plain open, not a failed
                // stream's recovery: a press during it becomes a pending
                // capture and starts when the stream does (#1953). Bluetooth
                // stays closed until a press unless Keep Bluetooth microphone
                // warm is on.
                if turning_warm
                    && !self.closes_for_bluetooth()
                    && !self.away
                    && !self.capture_sink_open()
                {
                    self.input.request_open();
                }
            }
            Command::SetAway(away) => {
                self.away = away;
                #[cfg(hex_capture)]
                if away {
                    visual::invalidate();
                }
                // The lab's window never outlives the person's absence.
                self.linger.clear();
                self.bluetooth_policy.clear();
            }
            Command::ReconcilePolicy => {}
            #[cfg(test)]
            Command::InvalidateRecognition { reply } => {
                let _ = reply.send(self.next_recognition_generation());
            }
            #[cfg(hex_capture)]
            Command::OpenCaptureSink {
                sink,
                since,
                history,
                mask,
                reply,
            } => {
                if self.capture_sink.is_some() || (mask.is_some() && self.away) {
                    let _ = reply.send(None);
                    return true;
                }
                let mut sink = CaptureSink::new(sink, since);
                if let Some(mask) = &mask
                    && !matches!(self.slot, CaptureSlot::Idle)
                {
                    mask.begin(since);
                }
                sink.mask = mask;
                if history {
                    self.copy_history(&mut sink, since);
                }
                if !self.input.is_active() {
                    self.input.request_open();
                }
                let lease = sink.lease;
                self.capture_sink = Some(sink);
                if reply.send(Some(lease)).is_err() {
                    self.capture_sink = None;
                }
            }
            #[cfg(hex_capture)]
            Command::CloseCaptureSink {
                lease,
                through,
                reply,
            } => {
                if self
                    .capture_sink
                    .as_ref()
                    .is_some_and(|sink| sink.lease == lease)
                {
                    if self.input.is_open() {
                        self.drain_through(through);
                    }
                    let _ = reply.send(self.capture_sink.take().map(CaptureSink::close));
                } else {
                    let _ = reply.send(None);
                }
            }
            Command::Shutdown => return false,
        }
        true
    }

    /// Called on the sole input owner before installing the live sink.
    /// No chunk can be ingested between reading the ring and subscribing.
    #[cfg(hex_capture)]
    pub(super) fn copy_history(&self, sink: &mut CaptureSink, since: CaptureInstant) {
        if !self.input.is_open() || self.input.is_recovering() {
            return;
        }
        let Some(through) = self.capture.ring_captured_through.filter(|&at| at > since) else {
            return;
        };
        let rate = self.capture.sample_rate;
        let ring = &self.capture.ring;
        let frames =
            (through.duration_since(since).as_nanos() * u128::from(rate) / 1_000_000_000) as usize;
        let history: Vec<_> = ring
            .range(ring.len().saturating_sub(frames)..)
            .copied()
            .collect();
        sink.offer_history(&history, rate, through);
    }

    pub(super) fn drain_through(&mut self, boundary: CaptureInstant) {
        let deadline = Instant::now() + Duration::from_millis(100);
        while self.state.captured_through.load(Ordering::Acquire) < boundary.as_nanos() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let capture_idle = self.input_idle();
            if !self.input.is_open() {
                break;
            }
            let event = self
                .input
                .recv_timeout(remaining.min(Duration::from_millis(10)), capture_idle);
            self.handle_input(event);
        }
    }

    pub(super) fn chunk_gap(
        &self,
        frames: usize,
        captured_through: CaptureInstant,
    ) -> Option<Duration> {
        let captured_from = captured_through.sub_frames(frames, self.sample_rate());
        self.last_captured_through
            .map(|previous| captured_from.duration_since(previous))
            .filter(|gap| *gap > CHUNK_GAP_TOLERANCE)
    }

    pub(super) fn capture_idle(&self) -> bool {
        matches!(self.slot, CaptureSlot::Idle) && self.pending_input.oldest().is_none()
    }

    /// Moves the capture slot into an active phase (`Pending` or `Recording`)
    /// and publishes `State::recording = true`.
    pub(super) fn enter(&mut self, slot: CaptureSlot) {
        debug_assert!(!matches!(slot, CaptureSlot::Idle));
        debug_assert_eq!(
            self.capture.is_recording(),
            matches!(slot, CaptureSlot::Recording { .. })
        );
        self.slot = slot;
        self.state.recording.store(true, Ordering::Release);
    }

    /// Leaves any active capture, returning the slot to `Idle` and publishing
    /// `State::recording = false`.
    pub(super) fn leave(&mut self) {
        debug_assert!(!self.capture.is_recording());
        self.input.pin_capture_device(None);
        crate::audio::airpods_stereo::note_dictation_finished();
        self.first_audio = FirstAudio::default();
        // Ends the client's text: its capture is over.
        self.client_partials = None;
        self.slot = CaptureSlot::Idle;
        #[cfg(hex_capture)]
        if let Some(mask) = self.capture_sink.as_ref().and_then(|s| s.mask.as_ref()) {
            mask.end(CaptureInstant::now());
        }
        self.state.recording.store(false, Ordering::Release);
    }

    /// Leaves only a `Pending` capture (when its on-demand open fails). An
    /// `Idle` or live `Recording` slot stays untouched so an unrelated open
    /// failure never clears `State::recording` behind an active capture.
    pub(super) fn leave_pending(&mut self) -> bool {
        if matches!(self.slot, CaptureSlot::Pending(_)) {
            self.leave();
            true
        } else {
            false
        }
    }

    /// Promotes a `Pending` capture to `Recording` on the newly opened stream
    /// without momentarily clearing `State::recording`.
    pub(super) fn promote_pending(&mut self) -> Option<PendingCapture> {
        if !matches!(self.slot, CaptureSlot::Pending(_)) {
            return None;
        }
        let CaptureSlot::Pending(pending) = std::mem::replace(&mut self.slot, CaptureSlot::Idle)
        else {
            unreachable!()
        };
        self.start_capture_at(pending.kind, pending.at);
        Some(pending)
    }

    /// Whether the microphone may switch or close: no dictation capture and
    /// no capture sink depends on it.
    pub(super) fn input_idle(&self) -> bool {
        self.capture_idle() && !self.capture_sink_open()
    }

    pub(super) fn is_bluetooth(&self) -> bool {
        self.input.is_bluetooth()
    }

    pub(super) fn releases_while_idle(&self) -> bool {
        self.release_while_idle || self.away || self.closes_for_bluetooth()
    }

    pub(super) fn reconcile_input(&mut self) {
        self.reconcile_input_at(Instant::now());
    }

    /// Mirrors whether the stream is open for the listener, which decides
    /// press boundaries on its own thread.
    pub(super) fn note_open(&mut self) {
        self.state
            .open
            .store(self.input.is_open(), Ordering::Release);
        self.state
            .bluetooth
            .store(self.is_bluetooth(), Ordering::Release);
    }

    pub(super) fn capture_sink_open(&self) -> bool {
        #[cfg(hex_capture)]
        return self.capture_sink.is_some();
        #[cfg(not(hex_capture))]
        false
    }

    /// Whether the capture recording now opens a live stream. A hotkey
    /// capture does, unless it waits on the screen's words or is pinned to a
    /// remote backend. A programmatic capture does only for a client that
    /// asked for its text so far (never set for a remote-pinned one).
    pub(super) fn streams(&self) -> bool {
        match self.slot {
            CaptureSlot::Recording {
                kind: CaptureKind::Hotkey,
            } => !crate::dictation::screen_vocabulary::awaiting_read() && !self.hotkey_remote,
            CaptureSlot::Recording {
                kind: CaptureKind::Programmatic,
            } => self.client_partials.is_some(),
            _ => false,
        }
    }

    pub(super) fn recording_hotkey(&self) -> bool {
        matches!(
            self.slot,
            CaptureSlot::Recording {
                kind: CaptureKind::Hotkey
            }
        )
    }

    pub(super) fn sample_rate(&self) -> u32 {
        if self.input.is_open() {
            self.input.sample_rate()
        } else {
            CLOSED_INPUT_SAMPLE_RATE
        }
    }

    pub(super) fn start_capture_at(&mut self, kind: CaptureKind, at: CaptureInstant) {
        crate::audio::airpods_stereo::note_dictation_started();
        crate::audio::airpods_stereo::note_dictation_activity();
        let while_dictating = crate::app_settings::recording_audio_behavior();
        match kind {
            CaptureKind::Hotkey => self
                .capture
                .start_hotkey_at(at, crate::dictation::hotkey_pre_roll(while_dictating)),
            CaptureKind::Programmatic => self.capture.start_programmatic_at(at),
        }
        self.enter(CaptureSlot::Recording { kind });
    }

    /// Finishes a capture the microphone cut short at the last audio delivered
    /// before the loss, as a release-tail finish keeps the audio already
    /// delivered. A programmatic capture always keeps its audio for its
    /// owner's `/finish`; `keep_hotkey` keeps a recording shortcut's instead of
    /// dropping it. Other captures are dropped by the caller. Pre-roll alone is
    /// not a usable clip: it needs audio from after the start.
    pub(super) fn keep_lost_capture(
        &mut self,
        through: Option<CaptureInstant>,
        keep_hotkey: bool,
    ) -> Option<DictationClip> {
        let keep_on_loss = matches!(
            self.slot,
            CaptureSlot::Recording {
                kind: CaptureKind::Programmatic
            }
        );
        let started_at = self
            .capture
            .started_at()
            .filter(|_| keep_on_loss || (keep_hotkey && self.capture.is_intentional()))?;
        let through = through.filter(|through| *through > started_at)?;
        match self.capture.finish_with_tail(through, Duration::ZERO) {
            Finish::Transcribe(mut clip) => {
                clip.set_source(self.clip_source());
                Some(clip)
            }
            _ => None,
        }
    }

    pub(super) fn clip_source(&self) -> ClipSource {
        ClipSource {
            device: self
                .state
                .device_name
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone(),
            stream_age: self.stream_opened_at.map(|at| at.elapsed()),
            since_discontinuity: self.discontinuity_at.map(|at| at.elapsed()),
            since_glitch: crate::audio::since_last_stream_glitch(),
        }
    }

    /// A finished dictation's audio was exactly zero: the stream runs but
    /// delivers digital silence, as after some call apps release the device
    /// (#1122), and stays that way until reopened. Reopen it now, as after a
    /// stream failure, and renegotiate the device's sample rate as it opens:
    /// the device can stay on a stale clock that delivers only zeros (#1575).
    /// A cold microphone closes once idle and opens fresh for the next press
    /// anyway; a lingering one (Labs › Keep mic open after dictating) closes
    /// now for the same reason, since it would otherwise stay open on the
    /// dead stream.
    pub(super) fn reopen_silent_stream(&mut self) {
        if !self.input.is_open() || self.input.is_recovering() {
            return;
        }
        if self.releases_while_idle() {
            // A capture sink is copying this microphone, so closing it would
            // leave a gap in the capture: leave the stream as always-open
            // mode does.
            if self.capture_sink_open()
                || (!self.closes_for_bluetooth() && crate::audio::linger::window().is_none())
            {
                return;
            }
            tracing::warn!(
                device = %self.input.device_name(),
                "dictation audio was digital silence; closing the lingering microphone"
            );
            self.linger.clear();
            self.bluetooth_policy.clear();
            self.close_input();
            return;
        }
        tracing::warn!(
            device = %self.input.device_name(),
            "dictation audio was digital silence; reopening the microphone"
        );
        self.discontinuity_at = Some(Instant::now());
        self.input.request_silence_recovery();
        self.state.recovering.store(true, Ordering::Release);
    }

    pub(super) fn close_input(&mut self) {
        self.input.close();
        self.stream_opened_at = None;
        self.last_captured_through = None;
        self.next_recognition_generation();
        self.state.captured_through.store(0, Ordering::Release);
        self.state.recovering.store(false, Ordering::Release);
        self.note_open();
    }
}
