use super::*;

/// Waits for an in-flight `SCClipBufferingOutput` export to settle on a
/// background thread before removing `bundle`, preventing `remove_dir_all`
/// from racing `replayd` writing `recording.mp4` and keeping `recognition`
/// non-blocking.
#[cfg(target_os = "macos")]
pub(super) fn cleanup_export_ticket(
    bundle: PathBuf,
    ticket: Receiver<Result<ExportTicket, String>>,
) {
    let slot = Arc::new(Mutex::new(Some((bundle, ticket))));
    let worker_slot = Arc::clone(&slot);
    let spawned = thread::Builder::new()
        .name("capture-replay-clean".into())
        .spawn(move || {
            if let Some((bundle, ticket)) =
                worker_slot.lock().unwrap_or_else(|e| e.into_inner()).take()
            {
                if let Ok(Ok(export)) = ticket.recv_timeout(EXPORT_WAIT) {
                    let _ = export.done.recv_timeout(EXPORT_WAIT);
                }
                remove_bundle(&bundle);
            }
        });
    if spawned.is_err()
        && let Some((bundle, ticket)) = slot.lock().unwrap_or_else(|e| e.into_inner()).take()
    {
        if let Ok(Ok(export)) = ticket.recv_timeout(Duration::from_secs(2)) {
            let _ = export.done.recv_timeout(Duration::from_secs(2));
        }
        remove_bundle(&bundle);
    }
}

#[cfg(target_os = "macos")]
fn cleanup_export_done(bundle: PathBuf, done: Receiver<Result<(), String>>) {
    let slot = Arc::new(Mutex::new(Some((bundle, done))));
    let worker_slot = Arc::clone(&slot);
    let spawned = thread::Builder::new()
        .name("capture-replay-clean".into())
        .spawn(move || {
            if let Some((bundle, done)) =
                worker_slot.lock().unwrap_or_else(|e| e.into_inner()).take()
            {
                let _ = done.recv_timeout(EXPORT_WAIT);
                remove_bundle(&bundle);
            }
        });
    if spawned.is_err()
        && let Some((bundle, done)) = slot.lock().unwrap_or_else(|e| e.into_inner()).take()
    {
        let _ = done.recv_timeout(Duration::from_secs(2));
        remove_bundle(&bundle);
    }
}

#[cfg(target_os = "macos")]
pub(super) fn requested_replay_duration_secs() -> Result<f64, String> {
    if crate::dev_build::is_dev_build()
        && let Ok(raw) = std::env::var("HEX_REPLAY_DURATION_SECS")
        && let Ok(parsed) = raw.parse::<f64>()
    {
        if !parsed.is_finite() || parsed <= 0.0 || parsed > DEFAULT_REPLAY_SECS {
            return Err(format!(
                "HEX_REPLAY_DURATION_SECS ({parsed}) must be in (0, {DEFAULT_REPLAY_SECS}]"
            ));
        }
        return Ok(parsed);
    }
    Ok(DEFAULT_REPLAY_SECS)
}

#[cfg(target_os = "macos")]
pub(super) fn check_screen_permission() -> Option<ControlReply> {
    if cfg!(test) || scrawl_capture::capture::screen_capture_usable(false) {
        return None;
    }
    // Non-blocking watched cache: never spawn a 5 s helper on `recognition`.
    match crate::capture_host::screen_access::screen_access_watched() {
        crate::capture_host::screen_access::ScreenAccess::Allowed => None,
        crate::capture_host::screen_access::ScreenAccess::NeedsRestart => Some(
            ControlReply::error("permission", "Screen Recording turns on after Hex restarts"),
        ),
        crate::capture_host::screen_access::ScreenAccess::Off => {
            crate::capture_host::permissions::report_capture(
                crate::capture_host::permissions::CaptureNeed::ScreenRecording,
                false,
            );
            Some(ControlReply::error(
                "permission",
                "Screen Recording is off for Hex",
            ))
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) fn current_exclusions() -> Exclusions {
    let windows = *crate::capture_host::OWN_WINDOWS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let joined = crate::capture_host::own_windows_of(&windows);
    let private = joined
        .always_excluded
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    snapshot_exclusions(
        joined.excluded,
        &private,
        crate::capture_host::own_windows_recorded(),
    )
}

#[cfg(target_os = "macos")]
pub(super) fn snapshot_exclusions(
    mut window_ids: Vec<u32>,
    always_excluded: &[u32],
    recorded: bool,
) -> Exclusions {
    for &id in always_excluded {
        if id != 0 && !window_ids.contains(&id) {
            window_ids.push(id);
        }
    }
    window_ids.sort_unstable();
    window_ids.dedup();
    Exclusions {
        window_ids,
        exclude_own_chrome: !recorded,
    }
}

#[cfg(target_os = "macos")]
pub(super) fn send_exclusions_update(
    commands: &SyncSender<WorkerCmd>,
    last: &mut Option<Exclusions>,
    snap: Exclusions,
) -> bool {
    if last.as_ref() == Some(&snap) {
        return false;
    }
    if commands
        .try_send(WorkerCmd::UpdateExclusions {
            window_ids: snap.window_ids.clone(),
            exclude_own_chrome: snap.exclude_own_chrome,
        })
        .is_err()
    {
        return false;
    }
    *last = Some(snap);
    true
}

#[cfg(target_os = "macos")]
pub(super) fn capture_frontmost_context() -> (Option<(i32, String, Option<String>)>, RouteContext) {
    let front = scrawl_capture::capture::frontmost_app_info();
    let route = RouteContext {
        front_bundle_id: front.as_ref().and_then(|(_, _, b)| b.clone()),
        captured_bundle_id: front.as_ref().and_then(|(_, _, b)| b.clone()),
        app_pid: front.as_ref().map(|(pid, _, _)| *pid),
    };
    (front, route)
}

#[cfg(target_os = "macos")]
pub(super) fn start_worker(initial: Exclusions) -> Result<WorkerHandle, String> {
    let (commands_tx, commands_rx) = mpsc::sync_channel(WORKER_QUEUE_CAP);
    let thread = thread::Builder::new()
        .name("capture-replay".into())
        .spawn(move || run_worker(commands_rx, initial))
        .map_err(|err| format!("could not spawn capture-replay thread: {err}"))?;
    Ok(WorkerHandle {
        commands: commands_tx,
        thread,
    })
}

#[cfg(target_os = "macos")]
fn run_worker(commands: Receiver<WorkerCmd>, initial: Exclusions) {
    let (sig_tx, sig_rx) = mpsc::sync_channel::<sck::StreamSignal>(16);
    let (reconfig_tx, reconfig_rx) = mpsc::sync_channel::<()>(2);
    let _display_watch = sck::DisplayReconfigWatch::register(reconfig_tx);

    let mut window_ids = initial.window_ids;
    let mut exclude_own_chrome = initial.exclude_own_chrome;

    let mut session: Option<sck::ClipBufferSession> = None;
    let mut retry_delay = Duration::from_millis(500);
    let mut next_open_attempt = Instant::now();

    loop {
        if session.is_none() && Instant::now() >= next_open_attempt {
            if crate::capture_host::screen_access::screen_access_now()
                == crate::capture_host::screen_access::ScreenAccess::Allowed
            {
                match sck::ClipBufferSession::open(&window_ids, exclude_own_chrome, sig_tx.clone())
                {
                    Ok(opened) => {
                        tracing::info!(
                            display_id = opened.display.display_id,
                            width = opened.display.width,
                            height = opened.display.height,
                            fps = sck::BUFFER_FPS,
                            "SCClipBufferingOutput rolling 15 s buffer active"
                        );
                        session = Some(opened);
                        retry_delay = Duration::from_millis(500);
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            retry_ms = retry_delay.as_millis() as u64,
                            "could not open SCClipBufferingOutput stream; will retry"
                        );
                        next_open_attempt = Instant::now() + retry_delay;
                        retry_delay = (retry_delay * 2).min(Duration::from_secs(5));
                    }
                }
            } else {
                next_open_attempt = Instant::now() + Duration::from_secs(5);
            }
        }

        let mut reopen = false;
        while let Ok(signal) = sig_rx.try_recv() {
            match signal {
                sck::StreamSignal::BufferingStarted => {
                    tracing::info!("SCClipBufferingOutput delegate confirmed buffering started");
                }
                sck::StreamSignal::BufferingFailed(err) => {
                    tracing::warn!(error = %err, "SCClipBufferingOutput failed; reopening");
                    reopen = true;
                }
                sck::StreamSignal::BufferingStopped => {
                    tracing::debug!("SCClipBufferingOutput stopped");
                }
                sck::StreamSignal::StreamStopped(err) => {
                    tracing::warn!(error = %err, "replay SCStream stopped; reopening");
                    reopen = true;
                }
            }
        }
        while reconfig_rx.try_recv().is_ok() {
            tracing::info!("display configuration changed; refreshing replay SCStream");
            reopen = true;
        }
        if reopen {
            session = None;
            next_open_attempt = Instant::now() + Duration::from_millis(300);
            continue;
        }

        let wait = if session.is_some() {
            Duration::from_secs(2)
        } else {
            next_open_attempt.saturating_duration_since(Instant::now())
        };

        match commands.recv_timeout(wait) {
            Ok(WorkerCmd::Stop) | Err(RecvTimeoutError::Disconnected) => {
                drop(session);
                return;
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Ok(WorkerCmd::UpdateExclusions {
                window_ids: next_ids,
                exclude_own_chrome: next_own,
            }) => {
                window_ids = next_ids;
                exclude_own_chrome = next_own;
                if let Some(active) = &session
                    && let Err(err) = active.update_exclusions(&window_ids, exclude_own_chrome)
                {
                    tracing::debug!(error = %err, "could not update replay exclusions in place; reopening");
                    session = None;
                    next_open_attempt = Instant::now();
                }
            }
            Ok(WorkerCmd::Export {
                output_mp4,
                duration_secs,
                reply,
            }) => {
                if session.is_none() {
                    match sck::ClipBufferSession::open(
                        &window_ids,
                        exclude_own_chrome,
                        sig_tx.clone(),
                    ) {
                        Ok(opened) => session = Some(opened),
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            continue;
                        }
                    }
                }
                if let Some(active) = &session {
                    let done = active.export(&output_mp4, duration_secs);
                    let _ = reply.send(Ok(ExportTicket {
                        done,
                        display: active.display,
                        buffered_for: active.started_at.elapsed(),
                    }));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Bundle finalization (`Sealed` implementation for `capture-finish`).

#[cfg(target_os = "macos")]
pub(super) struct SealedReplay {
    pub(super) bundle: PathBuf,
    pub(super) export_at: CaptureInstant,
    pub(super) export_wall: SystemTime,
    pub(super) duration_secs: f64,
    pub(super) ticket: Option<Receiver<Result<ExportTicket, String>>>,
    pub(super) route_context: RouteContext,
    pub(super) frontmost: Option<(i32, String, Option<String>)>,
}

#[cfg(target_os = "macos")]
impl Sealed for SealedReplay {
    fn cancel(mut self: Box<Self>) {
        if let Some(ticket) = self.ticket.take() {
            cleanup_export_ticket(self.bundle, ticket);
        } else {
            remove_bundle(&self.bundle);
        }
    }

    fn finish(mut self: Box<Self>, audio: Option<RecordedAudio>) -> anyhow::Result<Written> {
        let audio = audio.unwrap_or_else(|| {
            RecordedAudio::new(Vec::new(), crate::capture_host::SAMPLE_RATE, 0, Vec::new())
        });
        let mut pending_done: Option<Receiver<Result<(), String>>> = None;
        let result = self.finish_inner(audio, &mut pending_done);
        if result.is_err() {
            if let Some(done) = pending_done {
                cleanup_export_done(self.bundle, done);
            } else if let Some(ticket) = self.ticket.take() {
                cleanup_export_ticket(self.bundle, ticket);
            } else {
                remove_bundle(&self.bundle);
            }
        }
        result
    }

    fn route_context(&self) -> Option<RouteContext> {
        Some(self.route_context.clone())
    }
}

#[cfg(target_os = "macos")]
impl SealedReplay {
    fn finish_inner(
        &mut self,
        audio: RecordedAudio,
        pending_done: &mut Option<Receiver<Result<(), String>>>,
    ) -> anyhow::Result<Written> {
        let ticket_rx = self
            .ticket
            .take()
            .ok_or_else(|| anyhow::anyhow!("missing replay export ticket"))?;
        let ExportTicket {
            done,
            display,
            buffered_for,
        } = match ticket_rx.recv_timeout(EXPORT_WAIT) {
            Ok(Ok(ticket)) => ticket,
            Ok(Err(err)) => bail!("replay export could not start: {err}"),
            Err(_) => {
                // Keep `ticket_rx` for async cleanup so `remove_bundle` waits.
                self.ticket = Some(ticket_rx);
                bail!("timed out waiting for Annotate replay buffer");
            }
        };
        match done.recv_timeout(EXPORT_WAIT) {
            Ok(Ok(())) => {}
            Ok(Err(err)) => bail!("SCClipBufferingOutput export failed: {err}"),
            Err(_) => {
                *pending_done = Some(done);
                bail!("timed out waiting for SCClipBufferingOutput clip export");
            }
        }

        let clip_ms = (self.duration_secs.clamp(0.1, DEFAULT_REPLAY_SECS) * 1_000.0) as u64;
        let actual_clip_ms = clip_ms.min(buffered_for.as_millis() as u64).max(100);
        let anchor_ns = self
            .export_at
            .as_nanos()
            .saturating_sub(actual_clip_ms.saturating_mul(1_000_000));
        let started_at_iso =
            iso8601_utc_at(self.export_wall, Duration::from_millis(actual_clip_ms));

        let video_path = self.bundle.join("recording.mp4");
        let probed = helper::probe(&video_path)
            .with_context(|| format!("could not probe exported replay {}", video_path.display()))?;
        let video_duration_ms = probed.duration_ms.max(1);
        let width = if probed.width > 0 {
            probed.width
        } else {
            display.width
        };
        let height = if probed.height > 0 {
            probed.height
        } else {
            display.height
        };

        let candidates = helper::frames(
            &video_path,
            FrameTimes::Every(CANDIDATE_SAMPLE_MS),
            CANDIDATE_MAX_EDGE,
        )
        .with_context(|| {
            format!(
                "could not decode candidate frames from {}",
                video_path.display()
            )
        })?;
        if candidates.is_empty() {
            bail!("exported replay movie contained no decodable video frames");
        }

        let (recorded_audio, total_duration_ms) = shift_audio_after_video(audio, video_duration_ms);
        let gaps = recorded_audio.as_ref().map_or(0, |a| a.gaps.len());
        let had_audio_samples = recorded_audio.is_some();

        write_capture_manifest(
            &self.bundle,
            &ManifestParams {
                anchor_ns,
                started_at: Some(started_at_iso),
                display_id: display.display_id,
                frame: display.frame,
                scale: display.scale,
                width,
                height,
                video_duration_ms,
                audio: recorded_audio.as_ref(),
            },
        )?;

        let recording = ScreenRecording {
            frames: candidates,
            video: Some(Movie::written(video_path, 0)),
            duration_ms: total_duration_ms,
            no_screen: None,
        };
        let target = TargetInfo {
            mode: CaptureMode::Display,
            app: self.frontmost.as_ref().map(|(_, name, _)| name.clone()),
            bundle_id: self.frontmost.as_ref().and_then(|(_, _, bid)| bid.clone()),
            window_title: None,
            window_id: None,
            display_id: display.display_id,
            frame: TargetFrame {
                x: display.frame[0],
                y: display.frame[1],
                width: display.frame[2],
                height: display.frame[3],
                scale: display.scale,
            },
        };

        let engine_cfg = hex_engine_config();
        let transcriber = ChosenTranscriber::for_annotate();
        let (dir, bundle, summary) = scrawl_capture::pipeline::finalize_capture_bundle_for_config(
            &self.bundle,
            target,
            recording,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            recorded_audio,
            None,
            Default::default(),
            Some(&transcriber),
            Some(&engine_cfg),
        )?;

        let words = scrawl_capture::transcribe::word_count(&bundle.transcript);
        let missing_transcript = bundle
            .transcript
            .missing
            .as_ref()
            .map(|m| m.reason.clone())
            .or_else(|| {
                (bundle.transcript.text.trim().is_empty()
                    && bundle.audio.is_none()
                    && !had_audio_samples)
                    .then(|| "no_audio".to_owned())
            });

        tracing::info!(
            bundle = %dir.display(),
            video_duration_ms,
            total_duration_ms,
            words,
            summary_chars = summary.chars().count(),
            "15 s replay capture written"
        );
        Ok(Written {
            words,
            gaps,
            audio_stopped_at_ms: bundle.audio_stopped_at_ms,
            missing_transcript,
            transcript_pending: false,
            deferred_transcript: None,
        })
    }
}

#[cfg(target_os = "macos")]
pub(super) fn narration_on_clock(path: &Path, audio: RecordedAudio) -> RecordedAudio {
    match audio.into_memory() {
        Ok(audio) => audio,
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "could not read the replay's narration");
            RecordedAudio::default()
        }
    }
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn shift_audio_after_video(
    audio: RecordedAudio,
    video_duration_ms: u64,
) -> (Option<RecordedAudio>, u64) {
    if audio.sample_count() == 0 {
        return (None, video_duration_ms);
    }
    let shifted_start = video_duration_ms.saturating_add(audio.start_offset_ms);
    let shifted_stop = audio
        .audio_stopped_at_ms()
        .map(|at| video_duration_ms.saturating_add(at));
    let shifted_gaps = audio
        .gaps
        .into_iter()
        .map(|g| GapSpan {
            start_ms: video_duration_ms.saturating_add(g.start_ms),
            end_ms: video_duration_ms.saturating_add(g.end_ms),
        })
        .collect();
    let shifted = RecordedAudio::new(
        audio.samples,
        audio.sample_rate,
        shifted_start,
        shifted_gaps,
    )
    .stopping_audio_at(shifted_stop);
    let total_ms = video_duration_ms.max(shifted.total_duration_ms());
    (Some(shifted), total_ms)
}

// ---------------------------------------------------------------------------
// `capture.json` v1 manifest writer (matches `crates/capture-core/src/manifest.rs`).

#[cfg(any(target_os = "macos", test))]
pub(super) struct ManifestParams<'a> {
    pub(super) anchor_ns: u64,
    pub(super) started_at: Option<String>,
    pub(super) display_id: u32,
    pub(super) frame: [f64; 4],
    pub(super) scale: f64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) video_duration_ms: u64,
    pub(super) audio: Option<&'a RecordedAudio>,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Serialize)]
struct ReplayManifest {
    version: u32,
    clock: &'static str,
    anchor_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_at: Option<String>,
    sources: Vec<ManifestSource>,
    files: Vec<ManifestFile>,
    audio_gaps: Vec<ManifestAudioGap>,
    missing_permissions: Vec<&'static str>,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Serialize)]
struct ManifestSource {
    source: DisplaySourceTag,
    file: &'static str,
    start_ns: u64,
    duration_ms: u64,
    width: u32,
    height: u32,
    scale: Option<f64>,
    frame: ManifestRect,
    audio_tracks: Vec<&'static str>,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Serialize)]
struct DisplaySourceTag {
    #[serde(rename = "type")]
    kind: &'static str,
    id: u32,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Serialize)]
struct ManifestRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Serialize)]
struct ManifestFile {
    name: &'static str,
    #[serde(flatten)]
    kind: ManifestFileKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_ns: Option<u64>,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ManifestFileKind {
    Video { source: usize },
    Microphone { sample_rate: u32 },
}

#[cfg(any(target_os = "macos", test))]
#[derive(Serialize)]
struct ManifestAudioGap {
    start_ns: u64,
    duration_ns: u64,
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn write_capture_manifest(
    bundle_dir: &Path,
    params: &ManifestParams<'_>,
) -> anyhow::Result<()> {
    let mut files = vec![ManifestFile {
        name: "recording.mp4",
        kind: ManifestFileKind::Video { source: 0 },
        start_ns: Some(params.anchor_ns),
    }];
    let mut audio_gaps = Vec::new();
    if let Some(audio) = params.audio {
        let audio_start_ns = params
            .anchor_ns
            .saturating_add(audio.start_offset_ms.saturating_mul(1_000_000));
        files.push(ManifestFile {
            name: "audio.wav",
            kind: ManifestFileKind::Microphone {
                sample_rate: audio.sample_rate,
            },
            start_ns: Some(audio_start_ns),
        });
        for gap in &audio.gaps {
            let start_ns = params
                .anchor_ns
                .saturating_add(gap.start_ms.saturating_mul(1_000_000));
            let duration_ns = gap
                .end_ms
                .saturating_sub(gap.start_ms)
                .saturating_mul(1_000_000);
            audio_gaps.push(ManifestAudioGap {
                start_ns,
                duration_ns,
            });
        }
    }
    let manifest = ReplayManifest {
        version: 1,
        clock: "mach_host_ns",
        anchor_ns: params.anchor_ns,
        started_at: params.started_at.clone(),
        sources: vec![ManifestSource {
            source: DisplaySourceTag {
                kind: "display",
                id: params.display_id,
            },
            file: "recording.mp4",
            start_ns: params.anchor_ns,
            duration_ms: params.video_duration_ms,
            width: params.width,
            height: params.height,
            scale: (params.scale.is_finite() && params.scale > 0.0).then_some(params.scale),
            frame: ManifestRect {
                x: params.frame[0],
                y: params.frame[1],
                width: params.frame[2],
                height: params.frame[3],
            },
            audio_tracks: Vec::new(),
        }],
        files,
        audio_gaps,
        missing_permissions: Vec::new(),
    };
    let mut json = serde_json::to_vec_pretty(&manifest)?;
    json.push(b'\n');
    let path = bundle_dir.join("capture.json");
    crate::durable::write_private(&path, &json)
        .with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn iso8601_utc_at(wall: SystemTime, rewind: Duration) -> String {
    let total_ms = wall
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_sub(rewind)
        .as_millis() as i64;
    let secs = total_ms.div_euclid(1_000);
    let millis = total_ms.rem_euclid(1_000);
    let days = secs.div_euclid(86_400);
    let day_secs = secs.rem_euclid(86_400);
    let hour = day_secs / 3_600;
    let minute = (day_secs % 3_600) / 60;
    let second = day_secs % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

// ---------------------------------------------------------------------------
