use super::*;

impl Owner {
    pub(super) fn handle_input(&mut self, event: RecoveringAudioInputEvent) {
        match event {
            RecoveringAudioInputEvent::Chunk {
                samples,
                captured_through,
            } => {
                let mut padding = 0;
                let gap = self.chunk_gap(samples.len(), captured_through);
                if let Some(gap) = gap
                    && gap <= MAX_PADDED_GAP
                {
                    // A short hiccup (often a Bluetooth stream starting) is
                    // filled with silence on the timeline instead of failing
                    // the capture.
                    self.discontinuity_at = Some(Instant::now());
                    padding = (gap.as_secs_f64() * f64::from(self.sample_rate())).round() as usize;
                    tracing::warn!(
                        gap_ms = gap.as_millis() as u64,
                        recording = self.capture.is_recording(),
                        "microphone audio skipped briefly; filled the gap with silence"
                    );
                } else if let Some(gap) = gap {
                    self.discontinuity_at = Some(Instant::now());
                    let was_recording = matches!(self.slot, CaptureSlot::Recording { .. });
                    let capture_generation = self.state.capture_generation.load(Ordering::Acquire);
                    // A recording shortcut keeps the audio heard before the
                    // gap, as it does when the stream fails outright.
                    let kept = self.keep_lost_capture(self.last_captured_through, true);
                    let keep_hotkey = kept.is_some() && self.recording_hotkey();
                    self.capture = new_capture(self.sample_rate(), &self.recording_environment);
                    self.leave();
                    self.next_recognition_generation();
                    let _ = self.events.send(DictationAudioEvent::CaptureDiscontinuity {
                        was_recording,
                        capture_generation,
                        gap_ms: gap.as_millis() as u64,
                        kept,
                        keep_hotkey,
                    });
                }
                self.last_captured_through = Some(captured_through);
                self.state
                    .captured_through
                    .store(captured_through.as_nanos(), Ordering::Release);
                crate::audio::input_level::record(&samples);
                if padding > 0 {
                    if let Some(recording) = &mut self.capture.recording {
                        recording.max_chunk_gap =
                            recording.max_chunk_gap.max(gap.unwrap_or_default());
                    }
                    let mut padded = vec![0.0; padding];
                    padded.extend_from_slice(&samples);
                    self.capture.ingest_with_pending(
                        &padded,
                        captured_through,
                        self.pending_input.oldest(),
                    );
                } else {
                    self.capture.ingest_with_pending(
                        &samples,
                        captured_through,
                        self.pending_input.oldest(),
                    );
                }
                // Short taps and shortcut chords never reach the model; the
                // stream starts with the backlog once the hold counts.
                if self.streams()
                    && self.capture.is_intentional()
                    && let Some(engine) = &self.engine
                {
                    self.capture.begin_stream(engine);
                }
                if self.first_audio.arrived(&samples, Instant::now())
                    && matches!(self.slot, CaptureSlot::Recording { .. })
                {
                    let _ = self.events.send(DictationAudioEvent::ReadyIntentional {
                        capture_generation: self.state.capture_generation.load(Ordering::Acquire),
                    });
                }
                let partial = self.capture.report_live_text();
                if let Some(partial) = &partial
                    && let Some(client) = &self.client_partials
                    && !client.offer(partial)
                {
                    self.client_partials = None;
                }
                if let Some(partial) = partial
                    && crate::labs::stop_phrase()
                {
                    // Labs › Stop phrase: a capture whose committed words, or
                    // words read twice in a row, end with the phrase asks its
                    // listener to finish it; the listener decides whether it is
                    // still hands-free. The words ride along, read once here.
                    let phrase = crate::labs::stop_phrase_text();
                    if self
                        .stop_phrase
                        .observe(&partial.stable, &partial.tentative, &phrase)
                    {
                        let _ = self.events.send(DictationAudioEvent::StopPhrase {
                            capture_generation: self
                                .state
                                .capture_generation
                                .load(Ordering::Acquire),
                            phrase,
                        });
                    }
                }
                if matches!(
                    self.slot,
                    CaptureSlot::Recording {
                        kind: CaptureKind::Hotkey
                    }
                ) && self.capture.take_limit_reached()
                {
                    let _ = self.events.send(DictationAudioEvent::MaxDuration {
                        capture_generation: self.state.capture_generation.load(Ordering::Acquire),
                    });
                }
                #[cfg(hex_capture)]
                {
                    let sample_rate = self.sample_rate();
                    if let Some(sink) = &mut self.capture_sink
                        && !sink.offer(&samples, sample_rate, captured_through)
                    {
                        tracing::info!("capture sink disconnected; closing it");
                        self.capture_sink = None;
                    }
                }
                self.forward_recognition(samples);
            }
            RecoveringAudioInputEvent::Timeout => {}
            RecoveringAudioInputEvent::Interrupted => {
                self.discontinuity_at = Some(Instant::now());
                let lost_through = self.last_captured_through.take();
                self.next_recognition_generation();
                // A cold stream that fails before the hold threshold has lost
                // at most the press's first moments. Reopen for the same press,
                // like any other pending cold capture, instead of failing it.
                if self.releases_while_idle()
                    && let Some(at) = self.capture.tentative_start()
                {
                    tracing::warn!(
                        "microphone stream failed before the hold threshold; reopening for the same press"
                    );
                    let capture = CaptureMarker::new();
                    self.capture.cancel();
                    self.close_input();
                    self.enter(CaptureSlot::Pending(PendingCapture {
                        at,
                        kind: CaptureKind::Hotkey,
                        intentional_at: None,
                        _capture: capture,
                    }));
                    self.input.request_open();
                    return;
                }
                let was_recording = matches!(self.slot, CaptureSlot::Recording { .. });
                let capture_generation = self.state.capture_generation.load(Ordering::Acquire);
                let kept = self.keep_lost_capture(lost_through, true);
                let keep_hotkey = kept.is_some() && self.recording_hotkey();
                self.capture.cancel();
                self.leave();
                self.state.recovering.store(true, Ordering::Release);
                let _ = self.events.send(DictationAudioEvent::Interrupted {
                    was_recording,
                    capture_generation,
                    kept,
                    keep_hotkey,
                });
                if self.releases_while_idle() && !self.capture_sink_open() {
                    self.close_input();
                }
            }
            RecoveringAudioInputEvent::Reopened => {
                self.stream_opened_at = Some(Instant::now());
                self.last_captured_through = None;
                self.next_recognition_generation();
                let sample_rate = self.input.sample_rate();
                self.capture = new_capture(sample_rate, &self.recording_environment);
                self.state
                    .sample_rate
                    .store(u64::from(sample_rate), Ordering::Release);
                self.state.captured_through.store(0, Ordering::Release);
                *self
                    .state
                    .device_name
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) =
                    self.input.device_name().to_owned();
                self.state.recovering.store(false, Ordering::Release);
                if let Some(pending) = self.promote_pending() {
                    // Its start tone waits for the stream's first audio
                    // (for Bluetooth, its first audio above silence).
                    let bluetooth = self.is_bluetooth();
                    self.first_audio.await_audio(bluetooth, Instant::now());
                    if let Some(at) = pending.intentional_at {
                        let became = self.capture.become_intentional(at);
                        self.first_audio.became_intentional(became);
                    }
                } else {
                    self.leave();
                    if self.releases_while_idle() && !self.capture_sink_open() {
                        self.close_input();
                    }
                }
                let _ = self.events.send(DictationAudioEvent::Reopened);
            }
            RecoveringAudioInputEvent::OpenFailed(error) => {
                let was_pending = self.leave_pending();
                self.on_open_failed(&error);
                if was_pending {
                    let _ = self.events.send(DictationAudioEvent::OpenFailed {
                        capture_generation: self.state.capture_generation.load(Ordering::Acquire),
                        error,
                    });
                }
            }
        }
        self.note_open();
    }
}
