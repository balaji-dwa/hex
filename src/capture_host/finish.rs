use super::*;

/// One word and its times, in ms from the clip's start.
pub struct TimedWord {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

/// How late a model's word times run, in ms: the median against Apple's
/// SpeechAnalyzer on 36 real captures (fitted on half, checked on the
/// other half; no drift, and the 30 s chunk seams cost nothing). Starts run
/// later after a pause.
#[derive(Debug, PartialEq)]
pub(super) struct WordLag {
    start: i64,
    /// For a word whose gap since the previous word's end is at least
    /// `pause`, and for the first word.
    pub(super) start_after_pause: i64,
    pause: i64,
    end: i64,
}

/// Each measured model with the pinned file it was measured on. A model or
/// file without an entry keeps its raw times: changing the pin drops the
/// correction until it is measured again (a test fails to say so).
pub(super) const WORD_LAGS: &[(TranscriptionModelId, &str, WordLag)] = &[(
    TranscriptionModelId::ParakeetUnifiedEnglish,
    // parakeet-unified-en-0.6b-Q8_0.gguf, measured 2026-10-25.
    "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
    WordLag {
        start: 280,
        start_after_pause: 520,
        pause: 250,
        end: 195,
    },
)];

pub(super) fn word_lag(model: TranscriptionModelId) -> Option<&'static WordLag> {
    let ModelRuntime::Gguf(artifact) = &crate::transcription::models::definition(model).runtime
    else {
        return None;
    };
    WORD_LAGS
        .iter()
        .find(|(id, sha256, _)| *id == model && *sha256 == artifact.sha256)
        .map(|(_, _, lag)| lag)
}

/// The model's words in ms from the clip's start, moved earlier by `lag`.
/// Pauses are judged on the raw times. Times stay at 0 or later, each word
/// ends no earlier than it starts, and starts and ends never go backwards.
/// Neighbours may overlap a little, as Apple's times do: starts move further
/// than ends.
pub(super) fn corrected_words(words: Vec<TimedWord>, lag: Option<&WordLag>) -> Vec<WordTiming> {
    let mut previous_end: Option<i64> = None;
    let (mut floor_t0, mut floor_t1) = (0, 0);
    words
        .into_iter()
        .map(|word| {
            let (mut t0, mut t1) = (word.start_ms, word.end_ms);
            if let Some(lag) = lag {
                let paused = previous_end.is_none_or(|end| t0 - end >= lag.pause);
                previous_end = Some(t1);
                t0 -= if paused {
                    lag.start_after_pause
                } else {
                    lag.start
                };
                t1 -= lag.end;
            }
            let t0 = t0.max(floor_t0);
            let t1 = t1.max(t0).max(floor_t1);
            (floor_t0, floor_t1) = (t0, t1);
            WordTiming {
                t0: t0 as u64,
                t1: t1 as u64,
                text: word.text,
            }
        })
        .collect()
}

/// Creates missing directories owner-only. Never chmod an existing custom
/// location (it may be a shared folder, or the user's home directory).
/// On Windows the folder inherits the profile's ACL, which is the user's.
pub(super) fn private_dirs(dir: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder
        .create(dir)
        .wrap_err_with(|| format!("could not create {}", dir.display()))?;
    Ok(())
}

/// A fresh owner-only annotation package; never adopts one
/// that exists. Stamps never repeat within the process: a discarded capture's
/// folder is removed on its collector's thread, so a switch in the same
/// millisecond could otherwise reuse its path while it is still unfinished.
pub(super) fn new_bundle_dir(captures_dir: &Path) -> Result<PathBuf> {
    color_eyre::eyre::ensure!(
        captures_dir.is_absolute(),
        "No absolute annotations folder is available"
    );
    private_dirs(captures_dir)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    for _ in 0..100 {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|e| eyre!("Could not create annotation id: {e}"))?;
        let name = format!(
            "{stamp}-{:032x}.{}",
            u128::from_be_bytes(random),
            scrawl_capture::bundle::EXTENSION
        );
        let dir = captures_dir.join(name);
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).wrap_err_with(|| format!("could not create {}", dir.display()));
            }
        }
    }
    Err(eyre!(
        "could not name a new capture in {}",
        captures_dir.display()
    ))
}

/// Makes everything in `dir` owner-only. Scrawl writes its manifest, audio,
/// and frames `0600`, but the movie, the window log, and folders still get
/// the process umask. Windows files inherit the folder's ACL.
#[cfg(not(unix))]
pub(super) fn restrict_bundle(_: &Path) {}

#[cfg(unix)]
pub(super) fn restrict_bundle(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let mode = if kind.is_dir() {
                pending.push(entry.path());
                0o700
            } else if kind.is_file() {
                0o600
            } else {
                continue;
            };
            if let Err(error) = fs::set_permissions(entry.path(), fs::Permissions::from_mode(mode))
            {
                tracing::warn!(%error, path = %entry.path().display(), "could not restrict a capture file");
            }
        }
    }
}

pub(super) fn remove_bundle(dir: &Path) {
    match fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => tracing::warn!(%error, bundle = %dir.display(), "could not remove a capture"),
    }
}

/// Waits for `thread` until `deadline`, then leaves it running.
pub(super) fn join_by(thread: JoinHandle<()>, deadline: Instant, name: &str) {
    while !thread.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    if thread.is_finished() {
        let _ = thread.join();
    } else {
        tracing::warn!(
            thread = name,
            "capture thread did not stop in time; leaving it"
        );
    }
}

/// The `capture-events` thread: logs the engine's progress and hands it to
/// the host's outcomes, and so to the snapshot.
pub(super) fn log_events(events: Receiver<Event>) {
    for event in events {
        if let Event::PhoneEnded = event {
            tracing::info!("the iPhone mirror ended on its own");
            let live = LIVE_OUTCOMES
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .upgrade();
            if let Some(outcomes) = live {
                lock(&outcomes).phone_ended = true;
            }
        }
        if let Event::Progress { bundle, stage } = event {
            tracing::info!(bundle = %bundle.display(), stage = stage.label(), "capture progress");
            let live = LIVE_OUTCOMES
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .upgrade();
            if let Some(outcomes) = live {
                lock(&outcomes).progress(&bundle, stage);
            }
        }
    }
}

/// The `capture-finish` thread: writes stopped captures in order, one at a
/// time, copies each to the clipboard, settles each outcome, and hands
/// written ones to the `capture-route` thread.
pub(super) fn finish_captures(
    jobs: Receiver<FinishJob>,
    outcomes: &Mutex<Outcomes>,
    route_jobs: &Mutex<Option<SyncSender<routing::Job>>>,
) {
    for FinishJob {
        bundle,
        capture,
        audio,
        look,
        hud_finish,
    } in jobs
    {
        let finished = capture.finish(audio);
        let look = look.recv().ok();
        restrict_bundle(&bundle);
        let clip = lock(outcomes).is_clip(&bundle);
        match finished {
            Ok(written) if clip => {
                if let Some(hud_finish) = hud_finish
                    && let Err(failure) = hud::finish_recording_effects(&bundle, hud_finish)
                {
                    tracing::error!(
                        code = failure.code,
                        detail = failure.message,
                        "could not finish recording effects"
                    );
                    crate::rune_ui::live_text::show_notice(
                        crate::desktop::i18n::tr("Could not finish the recording").to_owned(),
                        Duration::from_millis(950),
                    );
                    crate::feedback::play(crate::feedback::Tone::Error);
                    staging::after_delivery(&bundle);
                    lock(outcomes).settle(bundle, CaptureEnd::Failed(failure.message.into()));
                    continue;
                }
                tracing::info!(bundle = %bundle.display(), words = written.words, "recording finished");
                lock(outcomes).settle(
                    bundle.clone(),
                    CaptureEnd::Written {
                        audio: written,
                        copy_error: None,
                        route: None,
                    },
                );
                #[cfg(target_os = "macos")]
                if let Some(written) = CLIP_WRITTEN.get() {
                    written(bundle);
                }
                #[cfg(not(target_os = "macos"))]
                portable_delivery::written(bundle);
            }
            Ok(written) => {
                tracing::info!(
                    bundle = %bundle.display(),
                    words = written.words,
                    gaps = written.gaps,
                    missing_transcript = written.missing_transcript.as_deref(),
                    "capture finished"
                );
                let copy_error = copy_bundle(&bundle).err().map(|error| format!("{error:#}"));
                // Routing exists only while Annotate is on; if it was
                // turned off while this capture finished, leave it unrouted
                // rather than starting or waking a router.
                let jobs = route_jobs
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                let annotate_on = jobs.is_some();
                let routed = look.is_some() && annotate_on;
                let route = routed.then(CaptureRoute::looking);
                #[cfg(target_os = "macos")]
                if annotate_on
                    && let Err(error) = paste_source::mark_ready(&bundle, crate::history::now_ms())
                {
                    tracing::warn!(%error, "capture written without Paste Last provenance");
                }
                lock(outcomes).settle(
                    bundle.clone(),
                    CaptureEnd::Written {
                        audio: written,
                        copy_error,
                        route,
                    },
                );
                if let (Some(look), Some(jobs)) = (look, jobs) {
                    let job = routing::Job::Written {
                        bundle: bundle.clone(),
                        look,
                    };
                    if !routing::send(&jobs, job) {
                        lock(outcomes).routed(&bundle, routing::unrouted());
                    }
                }
            }
            Err(error) => {
                if let Some(hud_finish) = hud_finish {
                    hud_finish.discard_camera();
                }
                let error = format!("{error:#}");
                tracing::error!(error, "capture failed");
                lock(outcomes).settle(bundle, CaptureEnd::Failed(error));
            }
        }
    }
}

/// Who learns of each written Screenshots recording, on the
/// `capture-finish` thread: it must only hand the bundle on.
static CLIP_WRITTEN: OnceLock<fn(PathBuf)> = OnceLock::new();

/// Sends each written Screenshots recording to `written`; the first caller
/// wins.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn on_clip_written(written: fn(PathBuf)) {
    let _ = CLIP_WRITTEN.set(written);
}

/// `hex dev capture-replay`: runs a capture through [`CaptureHost`] on a
/// fresh transcription engine with the selected model, feeding `wavs` in
/// place of the dictation timeline, and returns the finished bundle. Scrawl's
/// engine records the screen meanwhile, which needs Screen Recording.
#[cfg(all(debug_assertions, target_os = "macos"))]
pub fn replay(wavs: &[PathBuf]) -> Result<PathBuf> {
    let mut samples = Vec::new();
    let mut sample_rate = None;
    for wav in wavs {
        let (audio, rate) = crate::audio::voice_filter::read_wav_mono_f32(wav)
            .map_err(|error| eyre!("{}: {error}", wav.display()))?;
        if *sample_rate.get_or_insert(rate) != rate {
            return Err(eyre!(
                "{} is not {} Hz",
                wav.display(),
                sample_rate.unwrap_or(rate)
            ));
        }
        if !samples.is_empty() {
            samples.extend(std::iter::repeat_n(0.0, rate as usize * 3 / 10));
        }
        samples.extend(audio);
    }
    let sample_rate = sample_rate.ok_or_else(|| eyre!("no WAV files"))?;
    let engine = Arc::new(TranscriptionEngine::start(Default::default())?);
    let mut host = CaptureHost::with(shared_engine(Some(&engine))?, None)?;
    let timeline = WavTimeline {
        samples: Arc::new(samples),
        sample_rate,
        feeder: Mutex::new(None),
    };
    let ControlReply::ScrawlCapture(started) = host.control(ScrawlCaptureAction::Start, &timeline)
    else {
        return Err(eyre!("the capture did not start"));
    };
    let bundle = started
        .bundle
        .ok_or_else(|| eyre!("the capture has no bundle"))?;
    let ends = CaptureInstant::from_nanos(started_at(&host)?)
        + crate::audio::duration_for_frames(timeline.samples.len(), sample_rate);
    while CaptureInstant::now() < ends + Duration::from_millis(20) {
        thread::sleep(Duration::from_millis(20));
    }
    host.control(ScrawlCaptureAction::Stop, &timeline);
    for _ in 0..60_000 {
        let ControlReply::ScrawlCapture(status) =
            host.control(ScrawlCaptureAction::Status, &timeline)
        else {
            break;
        };
        if let Some(last) = status.last.filter(|last| last.bundle == bundle) {
            if last.stage != "done" {
                return Err(eyre!("the capture {}", last.stage));
            }
            return Ok(bundle);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err(eyre!("the capture never finished"))
}

#[cfg(all(debug_assertions, target_os = "macos"))]
pub(super) fn started_at(host: &CaptureHost) -> Result<u64> {
    host.active
        .as_ref()
        .map(|active| active.t0.as_nanos())
        .ok_or_else(|| eyre!("no capture is recording"))
}

/// Recorded audio standing in for the dictation timeline: the whole file is
/// delivered at once, stamped as if captured from the capture's start.
#[cfg(all(debug_assertions, target_os = "macos"))]
struct WavTimeline {
    samples: Arc<Vec<f32>>,
    sample_rate: u32,
    feeder: Mutex<Option<(CaptureLease, thread::JoinHandle<()>, CaptureInstant)>>,
}

#[cfg(all(debug_assertions, target_os = "macos"))]
impl AudioTimeline for WavTimeline {
    fn open_sink(
        &self,
        sink: SyncSender<CaptureAudio>,
        since: CaptureInstant,
    ) -> Result<CaptureLease> {
        let mut active = self.feeder.lock().unwrap_or_else(|e| e.into_inner());
        color_eyre::eyre::ensure!(active.is_none(), "capture sink already in use");
        let lease = CaptureLease::fresh();
        let samples = self.samples.clone();
        let sample_rate = self.sample_rate;
        let chunk = (sample_rate as usize / 100).max(1);
        let feeder = thread::spawn(move || {
            for (index, part) in samples.chunks(chunk).enumerate() {
                let through = since
                    + crate::audio::duration_for_frames(index * chunk + part.len(), sample_rate);
                let audio = CaptureAudio::Samples {
                    samples: part.to_vec(),
                    sample_rate,
                    captured_through: through,
                };
                if sink.send(audio).is_err() {
                    return;
                }
            }
        });
        let ends = since + crate::audio::duration_for_frames(self.samples.len(), sample_rate);
        *active = Some((lease, feeder, ends));
        Ok(lease)
    }

    fn close_sink(
        &self,
        lease: CaptureLease,
        _through: CaptureInstant,
    ) -> Result<Option<CaptureSinkClosed>> {
        let feeder = self
            .feeder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_if(|(current, _, _)| *current == lease);
        Ok(feeder.map(|(_, feeder, ends)| {
            let _ = feeder.join();
            CaptureSinkClosed {
                pending_gap: None,
                accounted_through: ends,
            }
        }))
    }
}
