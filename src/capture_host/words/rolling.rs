//! Opportunistic, non-overlapping pieces on the shared model owner. Audio is
//! already durable before it is offered here. One pending request is the
//! entire queue; backlog abandons this optimization, never the recording.

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use color_eyre::eyre::{Result, eyre};
use scrawl_capture::audio::RecordedAudio;
use scrawl_capture::model::TranscriptData;
use scrawl_capture::transcribe::Transcriber;
use transcribe_cpp::CancelToken;

use super::{ChosenTranscriber, HeardPiece, TranscribedPieces, heard_words, words_from_transcript};
use crate::capture_host::{DICTATION_ENGINE, SAMPLE_RATE};
use crate::transcription::engine::{TranscriptionEngine, dictation_transcribing};
use crate::transcription::gguf_session::{quiet_cut_within, with_job_cancel};
use crate::transcription::models::{TranscriptionModelId, TranscriptionSelection};
use crate::transcription::pieces::PIECE_SAMPLES;

const SECOND: usize = SAMPLE_RATE as usize;
const WINDOW: usize = 15 * SECOND;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::capture_host) enum TailPolicy {
    FullClip,
    #[cfg(any(test, all(target_os = "macos", hex_capture)))]
    PadToOneSecond,
}

#[derive(Clone, Copy)]
pub(in crate::capture_host) struct RollingConfig {
    pub window_samples: usize,
    pub quiet_search_samples: usize,
    pub tail_policy: TailPolicy,
}

impl RollingConfig {
    pub fn annotate_default() -> Self {
        Self {
            window_samples: WINDOW,
            quiet_search_samples: 5 * SECOND,
            tail_policy: TailPolicy::FullClip,
        }
    }
}

const STOP_BUDGET: Duration = Duration::from_secs(2);
type Reply = mpsc::Receiver<Option<Result<HeardPiece>>>;
type Submit = Box<dyn FnMut(Vec<f32>, CancelToken) -> Result<Reply> + Send>;

struct Pending {
    valid_frames: usize,
    padded: bool,
    reply: Reply,
}

pub(in crate::capture_host) struct Rolling {
    config: RollingConfig,
    cancel: CancelToken,
    selection: TranscriptionSelection,
    submit: Submit,
    samples: Vec<f32>,
    submitted: usize,
    pending: Option<Pending>,
    joined: TranscribedPieces,
    padded_tail: Option<(usize, usize)>,
    failed: bool,
}

impl Rolling {
    pub(in crate::capture_host) fn start(cancel: CancelToken) -> Option<Self> {
        Self::start_with_config(cancel, RollingConfig::annotate_default())
    }

    pub(in crate::capture_host) fn start_with_config(
        cancel: CancelToken,
        config: RollingConfig,
    ) -> Option<Self> {
        if !(1..=PIECE_SAMPLES).contains(&config.window_samples)
            || (config.tail_policy == TailPolicy::FullClip && !uses_hex())
        {
            return None;
        }
        let (_, selection) = crate::app_settings::transcription_selection();
        // Even when "Hex's model" is selected, Apple Speech stays single-shot.
        if selection.model == TranscriptionModelId::AppleSpeech {
            return None;
        }
        let engine = DICTATION_ENGINE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()?;
        let chosen = selection.clone();
        Some(Self::configured(
            config,
            cancel,
            selection,
            Box::new(move |samples, cancel| {
                if dictation_transcribing() || cancel.is_cancelled() {
                    return Err(eyre!("capture words yielded"));
                }
                let engine = engine
                    .upgrade()
                    .ok_or_else(|| eyre!("the transcription engine stopped"))?;
                submit(&engine, chosen.clone(), samples, cancel)
            }),
        ))
    }

    #[cfg(test)]
    fn new(cancel: CancelToken, selection: TranscriptionSelection, submit: Submit) -> Self {
        Self::configured(RollingConfig::annotate_default(), cancel, selection, submit)
    }

    fn configured(
        config: RollingConfig,
        cancel: CancelToken,
        selection: TranscriptionSelection,
        submit: Submit,
    ) -> Self {
        Self {
            config,
            cancel,
            selection,
            submit,
            samples: Vec::new(),
            submitted: 0,
            pending: None,
            joined: TranscribedPieces::default(),
            padded_tail: None,
            failed: false,
        }
    }

    /// Widen the next cut without losing a partial window or pending piece.
    #[cfg(all(target_os = "macos", hex_capture))]
    pub(in crate::capture_host) fn widen(&mut self, config: RollingConfig) {
        assert!(config.window_samples >= self.config.window_samples);
        self.config = config;
    }

    #[cfg(all(target_os = "macos", hex_capture))]
    pub(in crate::capture_host) fn finish_pcm(mut self, kept: usize) -> Option<TranscriptData> {
        self.samples.truncate(kept.checked_sub(self.submitted)?);
        self.finish(STOP_BUDGET)
    }

    /// Called only by collectors, never the microphone callback.
    /// Quantize exactly like audio.wav, so rolling and fallback hear the same
    /// samples. Oversized gap blocks cannot grow the rolling buffer.
    pub(in crate::capture_host) fn push(&mut self, mut samples: &[f32]) {
        while !samples.is_empty() && !self.failed {
            if self.cancel.is_cancelled() {
                self.abort();
                return;
            }
            let take = samples
                .len()
                .min(self.config.window_samples - self.samples.len());
            self.samples.extend(
                samples[..take]
                    .iter()
                    .map(|&sample| f32::from(scrawl_capture::audio::pcm16(sample)) / 32768.0),
            );
            samples = &samples[take..];
            if self.samples.len() == self.config.window_samples {
                if !self.collect(None) {
                    self.abort();
                    return;
                }
                let cut = quiet_cut_within(
                    &self.samples,
                    self.config.window_samples,
                    self.config.quiet_search_samples,
                );
                let rest = self.samples.split_off(cut);
                let piece = std::mem::replace(&mut self.samples, rest);
                if !self.enqueue(piece, cut) {
                    self.abort();
                }
            }
        }
    }

    pub(in crate::capture_host) fn silence(&mut self, mut frames: usize) {
        let block = [0.0; 4096];
        while frames > 0 && !self.failed {
            let take = frames.min(block.len());
            self.push(&block[..take]);
            frames -= take;
        }
    }

    pub(in crate::capture_host) fn abort(&mut self) {
        self.cancel.cancel();
        self.failed = true;
        self.pending = None;
        self.samples.clear();
        self.joined = TranscribedPieces::default();
    }

    /// Trim audio delivered after Stop. If any already-submitted piece crosses
    /// that boundary, only the authoritative final WAV can be trusted.
    pub(in crate::capture_host) fn seal(mut self, kept: usize) -> Option<Arc<dyn Transcriber>> {
        if self.failed
            || self.cancel.is_cancelled()
            || (self.submitted == 0 && self.config.tail_policy == TailPolicy::FullClip)
            || kept < self.submitted
            || kept > self.submitted + self.samples.len()
        {
            return None;
        }
        self.samples.truncate(kept - self.submitted);
        Some(Arc::new(Finished(Mutex::new(Some(self)))))
    }

    fn enqueue(&mut self, samples: Vec<f32>, valid_frames: usize) -> bool {
        if self.cancel.is_cancelled() || samples.len() > PIECE_SAMPLES {
            return false;
        }
        let padded = samples.len() > valid_frames;
        match (self.submit)(samples, self.cancel.clone()) {
            Ok(reply) => {
                self.submitted += valid_frames;
                self.pending = Some(Pending {
                    valid_frames,
                    padded,
                    reply,
                });
                true
            }
            Err(_) => false,
        }
    }

    /// With no deadline this is strictly nonblocking. On Stop all remaining
    /// work shares one deadline; no unbounded worker thread needs joining.
    fn collect(&mut self, deadline: Option<Instant>) -> bool {
        let Some(pending) = self.pending.take() else {
            return true;
        };
        let reply = match deadline {
            Some(deadline) => pending
                .reply
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok(),
            None => pending.reply.try_recv().ok(),
        };
        match reply {
            Some(Some(Ok(heard))) if !self.cancel.is_cancelled() => {
                // Remember the timed tail only. Untimed text is spread over
                // the real frames by append, so it needs no trimming.
                if pending.padded && !heard.words.is_empty() {
                    self.padded_tail = Some((self.joined.words.len(), self.joined.text.len()));
                }
                self.joined.append(pending.valid_frames, heard);
                true
            }
            _ => false,
        }
    }

    pub(in crate::capture_host) fn finish(mut self, budget: Duration) -> Option<TranscriptData> {
        if self.failed
            || self.cancel.is_cancelled()
            || (self.submitted == 0 && self.config.tail_policy == TailPolicy::FullClip)
        {
            return None;
        }
        let deadline = Instant::now() + budget;
        if !self.collect(Some(deadline)) {
            return None;
        }
        if !self.samples.is_empty() {
            let valid_frames = self.samples.len();
            let mut tail = std::mem::take(&mut self.samples);
            if valid_frames < SECOND {
                if self.config.tail_policy == TailPolicy::FullClip {
                    return None;
                }
                tail.resize(SECOND, 0.0);
            }
            if !self.enqueue(tail, valid_frames) || !self.collect(Some(deadline)) {
                return None;
            }
        }
        // into_transcript applies model lag once across all piece boundaries.
        let mut heard = std::mem::take(&mut self.joined).into_transcript(self.selection.model);
        if let Some((word, byte)) = self.padded_tail {
            trim_padding(&mut heard, word, byte, self.submitted);
        }
        Some(heard)
    }
}

/// Compare corrected starts before rounding: even a one-frame tail contains time zero.
fn trim_padding(heard: &mut TranscriptData, word: usize, byte: usize, frames: usize) {
    let end = frames as u64 * 1000;
    let mut tail = heard.words.split_off(word);
    let count = tail.len();
    tail.retain_mut(|w| {
        w.t1 = w.t1.min(end / SECOND as u64);
        w.t0.saturating_mul(SECOND as u64) < end
    });
    if tail.len() != count {
        heard.text.truncate(byte);
        let text =
            crate::transcription::cjk_spacing::join_pieces(tail.iter().map(|w| w.text.as_str()));
        if !heard.text.is_empty() && !text.is_empty() {
            heard.text.push(' ');
        }
        heard.text.push_str(&text);
    }
    heard.words.append(&mut tail);
}

impl Drop for Rolling {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Per-capture override, consumed by the pipeline on its transcription thread.
/// Falling back invokes precisely the previous transcriber over the full WAV.
struct Finished(Mutex<Option<Rolling>>);

impl Finished {
    fn complete(
        &self,
        ready: impl FnOnce(&Rolling) -> bool,
        fallback: impl FnOnce() -> anyhow::Result<Option<TranscriptData>>,
    ) -> anyhow::Result<Option<TranscriptData>> {
        let rolling = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(rolling) = rolling
            && ready(&rolling)
            && let Some(transcript) = rolling.finish(STOP_BUDGET)
        {
            return Ok(Some(transcript));
        }
        fallback()
    }
}

impl Transcriber for Finished {
    fn transcribe(&self, audio: &RecordedAudio) -> anyhow::Result<Option<TranscriptData>> {
        // Rolling uses WAV-clock times including leading silence. This entry
        // point expects sample-relative times, so keep its existing behavior.
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        ChosenTranscriber::default().transcribe(audio)
    }

    fn transcribe_wav(
        &self,
        path: &Path,
        duration_ms: u64,
    ) -> anyhow::Result<Option<TranscriptData>> {
        self.complete(
            |rolling| {
                uses_hex() && crate::app_settings::transcription_selection().1 == rolling.selection
            },
            || ChosenTranscriber::default().transcribe_wav(path, duration_ms),
        )
    }
}

fn uses_hex() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::app_settings::capture_settings().transcriber
            == crate::app_settings::CaptureTranscriber::Parakeet
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

fn submit(
    engine: &TranscriptionEngine,
    selection: TranscriptionSelection,
    samples: Vec<f32>,
    cancel: CancelToken,
) -> Result<Reply> {
    engine.background_pending(move |model| {
        // The engine's generation check refuses queued work when dictation
        // intervenes. Recheck capture/selection at execution time as well.
        if cancel.is_cancelled()
            || dictation_transcribing()
            || model.gguf_selection() != Some(&selection)
            || crate::desktop::process_exit::quitting()
        {
            return Err(eyre!("capture words yielded or the model changed"));
        }
        with_job_cancel(&cancel, || {
            heard_words(samples, |samples| {
                #[cfg(target_os = "macos")]
                let transcript = model
                    .active()
                    .ok_or_else(|| eyre!("the transcription model stopped"))?
                    .transcribe_timed(samples)?;
                #[cfg(not(target_os = "macos"))]
                let transcript = model.transcribe_timed(samples)?;
                Ok(words_from_transcript(transcript, Some(selection.model)))
            })
        })
    })
}

#[cfg(test)]
mod tests;
