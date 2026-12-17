//! Dedicated continuous programmatic voice channel for Skydive Lab.
//!
//! Uses Hex's `DictationControl::{Start, Heartbeat, Finish, Cancel}` service
//! channel directly instead of global dictation so Skydive Lab never triggers
//! the dictation HUD, never writes to the clipboard or dictation history, and
//! never overrides regular Option-key voice-to-text.
//!
//! Continuous streaming:
//! - Fast natural-clause endpointing (280 ms silence).
//! - Nonstop ongoing flush: even without pausing, flushes rolling chunks on any
//!   120 ms breath dip after 1.4 s (or hard flush at 2.2 s) so commands act live
//!   while the user keeps speaking.
//! - Zero-gap handoff: `DictationControl::Finish` releases the active capture
//!   immediately while Parakeet transcribes on GPU (~55 ms) in parallel with
//!   the next capture starting.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use crate::dictation::service::{
    DictationControl, DictationLevel, ProgrammaticDictationResult, ProgrammaticDictationStart,
};
use crate::macos_rune::RuntimeHandle;
use crate::recognition::RecognitionControl;

const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
const FINISH_TIMEOUT: Duration = Duration::from_secs(10);
const LEVEL_POLL_TIMEOUT: Duration = Duration::from_millis(45);
const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(2_500);
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(180);
const SILENCE_ENDPOINT: Duration = Duration::from_millis(280);
const STREAM_SOFT_AFTER: Duration = Duration::from_millis(1_400);
const STREAM_SOFT_DIP: Duration = Duration::from_millis(120);
const STREAM_HARD_FLUSH: Duration = Duration::from_millis(2_200);
const IDLE_RECYCLE: Duration = Duration::from_secs(6);
const LEVEL_QUEUE: usize = 64;
const ONSET_CHUNKS_REQUIRED: u8 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum VoicePhase {
    #[default]
    Off,
    Listening,
    Hearing,
    Thinking,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct VoiceStatus {
    pub(crate) phase: VoicePhase,
    pub(crate) active: bool,
    pub(crate) error: Option<String>,
    pub(crate) last_level_db: f32,
}

struct ActiveSession {
    id: u64,
    stop: Arc<AtomicBool>,
}

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);
static HOST: OnceLock<Mutex<Option<ActiveSession>>> = OnceLock::new();
static STATUS: OnceLock<Mutex<VoiceStatus>> = OnceLock::new();

fn host_lock() -> &'static Mutex<Option<ActiveSession>> {
    HOST.get_or_init(|| Mutex::new(None))
}

fn status_lock() -> &'static Mutex<VoiceStatus> {
    STATUS.get_or_init(|| Mutex::new(VoiceStatus::default()))
}

fn set_status(update: impl FnOnce(&mut VoiceStatus)) {
    if let Ok(mut guard) = status_lock().lock() {
        update(&mut guard);
    }
}

pub(crate) fn status() -> VoiceStatus {
    status_lock()
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

pub(crate) fn start(runtime: RuntimeHandle) {
    let stop = Arc::new(AtomicBool::new(false));
    let session_id = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    {
        let Ok(mut guard) = host_lock().lock() else {
            return;
        };
        if let Some(prev) = guard.take() {
            prev.stop.store(true, Ordering::Release);
        }
        *guard = Some(ActiveSession {
            id: session_id,
            stop: Arc::clone(&stop),
        });
    }
    set_status(|s| {
        s.active = true;
        s.phase = VoicePhase::Listening;
        s.error = None;
        s.last_level_db = -60.0;
    });
    let _ = std::thread::Builder::new()
        .name("skydive-voice".into())
        .spawn(move || {
            run_loop(runtime, session_id, stop);
        });
}

pub(crate) fn stop() {
    if let Ok(mut guard) = host_lock().lock()
        && let Some(prev) = guard.take()
    {
        prev.stop.store(true, Ordering::Release);
    }
    set_status(|s| {
        s.active = false;
        s.phase = VoicePhase::Off;
        s.error = None;
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VadAction {
    Continue,
    SpeechStarted,
    FinishUtterance,
    RecycleIdle,
}

#[derive(Debug)]
struct VadState {
    capture_started: Instant,
    noise_floor_db: f32,
    floor_samples: u32,
    consecutive_onset: u8,
    heard_speech: bool,
    speech_started: Option<Instant>,
    last_speech: Option<Instant>,
}

impl VadState {
    fn new(now: Instant, initial_floor_db: f32) -> Self {
        Self {
            capture_started: now,
            noise_floor_db: initial_floor_db.clamp(-65.0, -34.0),
            floor_samples: 0,
            consecutive_onset: 0,
            heard_speech: false,
            speech_started: None,
            last_speech: None,
        }
    }

    fn onset_threshold_db(&self) -> f32 {
        (self.noise_floor_db + 8.5).max(-39.0)
    }

    fn hold_threshold_db(&self) -> f32 {
        (self.noise_floor_db + 5.0).max(-43.0)
    }

    fn on_level(&mut self, level: DictationLevel, now: Instant) -> VadAction {
        let rms = level.rms_db.clamp(-80.0, 0.0);
        let peak = level.peak_db.clamp(-80.0, 0.0);

        if !self.heard_speech {
            let onset = self.onset_threshold_db();
            let above_onset = rms >= onset || peak >= (onset + 6.0);
            if above_onset {
                self.consecutive_onset = self.consecutive_onset.saturating_add(1);
                if self.consecutive_onset >= ONSET_CHUNKS_REQUIRED {
                    self.heard_speech = true;
                    self.speech_started = Some(now);
                    self.last_speech = Some(now);
                    return VadAction::SpeechStarted;
                }
            } else {
                self.consecutive_onset = 0;
                if rms > -79.0 {
                    let clamped = rms.clamp(-65.0, -34.0);
                    let alpha = if self.floor_samples < 6 { 0.25 } else { 0.05 };
                    self.noise_floor_db =
                        (self.noise_floor_db * (1.0 - alpha) + clamped * alpha).clamp(-65.0, -34.0);
                    self.floor_samples = self.floor_samples.saturating_add(1);
                }
            }
            if now.duration_since(self.capture_started) >= IDLE_RECYCLE {
                return VadAction::RecycleIdle;
            }
            return VadAction::Continue;
        }

        let hold = self.hold_threshold_db();
        if rms >= hold || peak >= (hold + 6.0) {
            self.last_speech = Some(now);
        }
        self.check_deadlines(now)
    }

    fn on_tick(&self, now: Instant) -> VadAction {
        if self.heard_speech {
            self.check_deadlines(now)
        } else if now.duration_since(self.capture_started) >= IDLE_RECYCLE {
            VadAction::RecycleIdle
        } else {
            VadAction::Continue
        }
    }

    fn check_deadlines(&self, now: Instant) -> VadAction {
        let Some(started) = self.speech_started else {
            return VadAction::Continue;
        };
        let spoken = now.duration_since(started);
        if spoken >= STREAM_HARD_FLUSH {
            return VadAction::FinishUtterance;
        }
        if let Some(last) = self.last_speech {
            let silent = now.duration_since(last);
            if silent >= SILENCE_ENDPOINT
                || (spoken >= STREAM_SOFT_AFTER && silent >= STREAM_SOFT_DIP)
            {
                return VadAction::FinishUtterance;
            }
        }
        VadAction::Continue
    }
}

fn call_dictation<T>(
    runtime: &RuntimeHandle,
    timeout: Duration,
    build: impl FnOnce(mpsc::SyncSender<Result<T, String>>) -> DictationControl,
) -> Result<T, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    runtime.recognition(RecognitionControl::Dictation(build(tx)))?;
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => Err("skydive-voice-timeout".into()),
    }
}

fn start_capture(
    runtime: &RuntimeHandle,
    owner_token: &str,
) -> Result<(ProgrammaticDictationStart, mpsc::Receiver<DictationLevel>), String> {
    let (level_tx, level_rx) = mpsc::sync_channel(LEVEL_QUEUE);
    let started = call_dictation(runtime, CONTROL_TIMEOUT, |reply| DictationControl::Start {
        source: "skydive-lab".into(),
        owner_token: owner_token.to_owned(),
        levels: level_tx,
        partials: None,
        reply,
    })?;
    Ok((started, level_rx))
}

fn cancel_capture(runtime: &RuntimeHandle, id: u64, owner_token: &str) {
    let _ = call_dictation(runtime, CONTROL_TIMEOUT, |reply| DictationControl::Cancel {
        id,
        owner_token: owner_token.to_owned(),
        reply,
    });
}

fn heartbeat_capture(runtime: &RuntimeHandle, id: u64, owner_token: &str) -> bool {
    call_dictation(runtime, CONTROL_TIMEOUT, |reply| {
        DictationControl::Heartbeat {
            id,
            owner_token: owner_token.to_owned(),
            reply,
        }
    })
    .is_ok()
}

/// Submits `DictationControl::Finish` and waits for Parakeet's reply on a
/// detached helper thread so the main capture loop can start recording the
/// next rolling clause immediately with zero audio gap.
fn submit_finish_async(
    runtime: &RuntimeHandle,
    id: u64,
    owner_token: String,
    session_id: u64,
    stop: Arc<AtomicBool>,
) {
    let (tx, rx) = mpsc::sync_channel::<Result<ProgrammaticDictationResult, String>>(1);
    let finish_start = Instant::now();
    if let Err(error) =
        runtime.recognition(RecognitionControl::Dictation(DictationControl::Finish {
            id,
            owner_token,
            reply: tx,
        }))
    {
        tracing::debug!(%error, "skydive voice could not submit finish");
        return;
    }
    let _ = std::thread::Builder::new()
        .name("skydive-voice-tx".into())
        .spawn(move || {
            let Ok(result) = rx.recv_timeout(FINISH_TIMEOUT) else {
                return;
            };
            match result {
                Ok(done) => {
                    let transcribe_ms = finish_start.elapsed().as_secs_f64() * 1000.0;
                    let trimmed = done.transcript.trim();
                    tracing::info!(
                        transcript = %trimmed,
                        duration_ms = done.duration_ms,
                        transcribe_ms,
                        "skydive voice chunk transcribed"
                    );
                    if !trimmed.is_empty() && is_current_session(session_id, &stop) {
                        let _ = crate::slippy::skydive_lab::forward_voice_command(
                            trimmed,
                            transcribe_ms,
                        );
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "skydive voice finish returned no transcript");
                }
            }
        });
}

fn is_current_session(session_id: u64, stop: &AtomicBool) -> bool {
    if stop.load(Ordering::Acquire) {
        return false;
    }
    host_lock()
        .lock()
        .map(|guard| guard.as_ref().is_some_and(|s| s.id == session_id))
        .unwrap_or(false)
}

fn run_loop(runtime: RuntimeHandle, session_id: u64, stop: Arc<AtomicBool>) {
    let mut cycle = 0_u64;
    let mut carried_floor_db = -52.0_f32;
    while is_current_session(session_id, &stop) {
        cycle = cycle.wrapping_add(1);
        let owner_token = format!("skydive-voice-{session_id}-{cycle}");
        let (started, level_rx) = match start_capture(&runtime, &owner_token) {
            Ok(pair) => pair,
            Err(code) if code == "dictation-busy" => {
                set_status(|s| {
                    if s.active {
                        s.phase = VoicePhase::Listening;
                        s.error = None;
                    }
                });
                std::thread::sleep(BUSY_RETRY_DELAY);
                continue;
            }
            Err(error) => {
                tracing::warn!(%error, "skydive voice could not start programmatic capture");
                set_status(|s| {
                    s.phase = VoicePhase::Listening;
                    s.error = Some(error);
                });
                std::thread::sleep(Duration::from_millis(350));
                continue;
            }
        };

        set_status(|s| {
            if s.active {
                s.phase = VoicePhase::Listening;
                s.error = None;
            }
        });

        let mut vad = VadState::new(Instant::now(), carried_floor_db);
        let mut last_heartbeat = Instant::now();
        let mut should_finish = false;

        loop {
            if !is_current_session(session_id, &stop) {
                cancel_capture(&runtime, started.id, &owner_token);
                break;
            }
            if last_heartbeat.elapsed() >= HEARTBEAT_INTERVAL {
                if !heartbeat_capture(&runtime, started.id, &owner_token) {
                    break;
                }
                last_heartbeat = Instant::now();
            }

            let action = match level_rx.recv_timeout(LEVEL_POLL_TIMEOUT) {
                Ok(level) => {
                    set_status(|s| s.last_level_db = level.rms_db);
                    vad.on_level(level, Instant::now())
                }
                Err(mpsc::RecvTimeoutError::Timeout) => vad.on_tick(Instant::now()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    // Normal Option dictation may have yielded our capture; loop and retry cleanly.
                    break;
                }
            };

            match action {
                VadAction::Continue => {}
                VadAction::SpeechStarted => {
                    set_status(|s| {
                        if s.active {
                            s.phase = VoicePhase::Hearing;
                        }
                    });
                }
                VadAction::RecycleIdle => {
                    cancel_capture(&runtime, started.id, &owner_token);
                    break;
                }
                VadAction::FinishUtterance => {
                    should_finish = true;
                    break;
                }
            }
        }

        carried_floor_db = vad.noise_floor_db;

        if !should_finish || !is_current_session(session_id, &stop) {
            continue;
        }

        // Submit Finish non-blockingly and immediately start the next capture
        // so ongoing speech keeps streaming without waiting for a silence pause.
        submit_finish_async(
            &runtime,
            started.id,
            owner_token,
            session_id,
            Arc::clone(&stop),
        );
        // Tiny yield so recognition loop drains Finish before Start arrives.
        std::thread::sleep(Duration::from_millis(12));
    }

    if let Ok(mut guard) = host_lock().lock()
        && guard.as_ref().is_some_and(|s| s.id == session_id)
    {
        *guard = None;
        set_status(|s| {
            s.active = false;
            s.phase = VoicePhase::Off;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(rms_db: f32) -> DictationLevel {
        DictationLevel {
            rms_db,
            peak_db: (rms_db + 4.0).min(0.0),
        }
    }

    #[test]
    fn vad_adapts_to_room_noise_and_endpoints_fast_after_clause() {
        let t0 = Instant::now();
        let mut vad = VadState::new(t0, -52.0);

        for i in 0..8 {
            let t = t0 + Duration::from_millis(i * 30);
            assert_eq!(vad.on_level(db(-46.0), t), VadAction::Continue);
        }
        assert!(!vad.heard_speech);

        let t_tap = t0 + Duration::from_millis(270);
        assert_eq!(vad.on_level(db(-22.0), t_tap), VadAction::Continue);
        assert_eq!(
            vad.on_level(db(-46.0), t_tap + Duration::from_millis(30)),
            VadAction::Continue
        );
        assert!(!vad.heard_speech);

        let t_sp = t0 + Duration::from_millis(360);
        assert_eq!(vad.on_level(db(-24.0), t_sp), VadAction::Continue);
        assert_eq!(
            vad.on_level(db(-24.0), t_sp + Duration::from_millis(30)),
            VadAction::SpeechStarted
        );
        assert!(vad.heard_speech);

        // Short 150ms gap keeps recording.
        assert_eq!(
            vad.on_level(db(-48.0), t_sp + Duration::from_millis(180)),
            VadAction::Continue
        );
        // Fast 280ms clause pause flushes right away without awkward wait.
        assert_eq!(
            vad.on_level(db(-48.0), t_sp + Duration::from_millis(330)),
            VadAction::FinishUtterance
        );
    }

    #[test]
    fn vad_flushes_ongoing_nonstop_speech_without_requiring_pause() {
        let t0 = Instant::now();
        let mut vad = VadState::new(t0, -50.0);

        assert_eq!(vad.on_level(db(-22.0), t0), VadAction::Continue);
        assert_eq!(
            vad.on_level(db(-22.0), t0 + Duration::from_millis(30)),
            VadAction::SpeechStarted
        );
        // Continuous nonstop speech past STREAM_HARD_FLUSH flushes automatically.
        assert_eq!(
            vad.on_level(db(-22.0), t0 + Duration::from_millis(2_260)),
            VadAction::FinishUtterance
        );
    }

    #[test]
    fn vad_recycles_long_idle_buffer_without_false_transcription() {
        let t0 = Instant::now();
        let mut vad = VadState::new(t0, -50.0);
        assert_eq!(
            vad.on_level(db(-50.0), t0 + IDLE_RECYCLE),
            VadAction::RecycleIdle
        );
    }
}
