use super::*;

impl OfflineGgufSession {
    /// The audio a whole-clip run gets, and where it starts in `samples`.
    /// Whisper decodes a whole 30 s window and fills a near-silent opening or
    /// tail with text nobody said (a Turkish "thanks for watching", #1770), so
    /// its clip keeps only the speech the detector hears plus
    /// [`WHISPER_EDGE_MARGIN_SAMPLES`]. Another model, a detector that is
    /// unavailable, and a clip it hears no speech in all keep every sample.
    fn whisper_audio<'a>(&self, samples: &'a [f32]) -> (Cow<'a, [f32]>, usize) {
        let bounds = if self.architecture == "whisper" {
            crate::transcription::speech_detector::speech_bounds(samples)
        } else {
            None
        };
        let (audio, trimmed) = trimmed_audio(samples, &self.architecture, bounds);
        if let Cow::Owned(audio) = &audio {
            tracing::info!(
                trimmed_ms = trimmed / 16,
                kept_ms = audio.len() / 16,
                "trimmed near-silent edges before a Whisper run"
            );
        }
        (audio, trimmed)
    }

    pub(crate) fn transcribe_chunked(
        &mut self,
        samples: &[f32],
        options: &transcribe_cpp::RunOptions,
        max_audio_samples: Option<usize>,
    ) -> Result<Heard> {
        let (audio, _) = self.whisper_audio(samples);
        let samples = audio.as_ref();
        let Some(max_samples) =
            max_audio_samples.filter(|&max_samples| samples.len() > max_samples)
        else {
            return self
                .run(samples, options)
                .map(|transcript| Heard::new(transcript.text, transcript.language))
                .wrap_err("transcription failed");
        };
        let mut output = Vec::new();
        let mut languages = Vec::new();
        for range in chunk_ranges(samples, max_samples) {
            let samples = &samples[range];
            if job_cancel().is_some_and(|cancel| cancel.is_cancelled()) {
                return Err(eyre!("transcription was cancelled"));
            }
            let hearing = chunk_hearing(samples);
            if hearing == Hearing::Silence {
                tracing::info!(
                    chunk_ms = samples.len() / 16,
                    "skipped a chunk of a long clip with no speech"
                );
                continue;
            }
            let mut chunk = samples.to_vec();
            crate::dictation::pad_for_parakeet(&mut chunk);
            let transcript = self.run(&chunk, options).wrap_err("transcription failed")?;
            let text = transcript.text.trim();
            if !text.is_empty() && hearing.keeps(text) {
                output.push(text.to_string());
                languages.push(transcript.language);
            }
        }
        Ok(Heard {
            text: crate::transcription::cjk_spacing::tidy(
                &crate::transcription::cjk_spacing::join_pieces(output.iter().map(String::as_str)),
            ),
            language: crate::transcription::transcript::agreed_language(
                languages.iter().map(Option::as_deref),
            ),
            ocr_prompt: None,
        })
    }

    /// [`Self::transcribe_chunked`] with the model's own segment and word
    /// times, moved onto the clip's timeline by each chunk's sample position.
    /// Text is joined exactly as the untimed run joins it.
    pub(crate) fn transcribe_chunked_timed(
        &mut self,
        samples: &[f32],
        options: &transcribe_cpp::RunOptions,
        max_audio_samples: Option<usize>,
    ) -> Result<crate::transcription::transcript::Transcript> {
        let (audio, trimmed) = self.whisper_audio(samples);
        let samples = audio.as_ref();
        let Some(max_samples) =
            max_audio_samples.filter(|&max_samples| samples.len() > max_samples)
        else {
            let transcript = self
                .run(samples, options)
                .wrap_err("transcription failed")?;
            return Ok(timed(transcript, chunk_offset_ms(trimmed, 0)));
        };
        let mut timed = crate::transcription::transcript::Transcript::default();
        let mut texts = Vec::new();
        for range in chunk_ranges(samples, max_samples) {
            let offset = chunk_offset_ms(trimmed, range.start);
            let samples = &samples[range];
            if job_cancel().is_some_and(|cancel| cancel.is_cancelled()) {
                return Err(eyre!("transcription was cancelled"));
            }
            let hearing = chunk_hearing(samples);
            if hearing == Hearing::Silence {
                tracing::info!(
                    chunk_ms = samples.len() / 16,
                    "skipped a chunk of a long clip with no speech"
                );
                continue;
            }
            let mut chunk = samples.to_vec();
            crate::dictation::pad_for_parakeet(&mut chunk);
            let transcript = self.run(&chunk, options).wrap_err("transcription failed")?;
            let text = transcript.text.trim();
            if !hearing.keeps(text) {
                continue;
            }
            if !text.is_empty() {
                texts.push(text.to_string());
            }
            // The offset comes from where the range sits in the clip, never
            // from how many chunks produced text.
            let spans = timed_spans(transcript, offset);
            timed.segments.extend(spans.segments);
            timed.words.extend(spans.words);
        }
        timed.text = crate::transcription::cjk_spacing::tidy(
            &crate::transcription::cjk_spacing::join_pieces(texts.iter().map(String::as_str)),
        );
        Ok(timed)
    }
}

/// A whole clip's segments and words, from its single run.
pub(super) fn timed(
    transcript: transcribe_cpp::Transcript,
    offset_ms: i64,
) -> crate::transcription::transcript::Transcript {
    let text = transcript.text.clone();
    let spans = timed_spans(transcript, offset_ms);
    crate::transcription::transcript::Transcript {
        text,
        segments: spans.segments,
        words: spans.words,
    }
}

/// The native timing level a run options timestamp kind asks for.
pub(crate) fn timestamp_level(kind: transcribe_cpp::TimestampKind) -> TimestampLevel {
    match kind {
        transcribe_cpp::TimestampKind::Word | transcribe_cpp::TimestampKind::Token => {
            TimestampLevel::Word
        }
        transcribe_cpp::TimestampKind::Segment | transcribe_cpp::TimestampKind::Auto => {
            TimestampLevel::Segment
        }
        transcribe_cpp::TimestampKind::None => TimestampLevel::None,
    }
}

/// 100 ms at 16 kHz: the span a long clip is cut through.
pub(super) const QUIET_SPAN_SAMPLES: usize = 1_600;
/// How far back from a window's end the quietest span is looked for.
pub(super) const QUIET_SEARCH_SAMPLES: usize = 5 * 16_000;

/// Where a window is cut into the next one: the middle of the quietest 100 ms
/// in its last five seconds (or its last half, when that is shorter), never
/// its first sample. `samples` must hold at least `max_samples`, and only
/// those are read, so a streaming reader can cut before it has read the rest
/// of the clip.
pub(crate) fn quiet_cut(samples: &[f32], max_samples: usize) -> usize {
    quiet_cut_within(
        samples,
        max_samples,
        QUIET_SEARCH_SAMPLES.min(max_samples / 2),
    )
}

pub(crate) fn quiet_cut_within(samples: &[f32], max_samples: usize, search_len: usize) -> usize {
    let max_samples = max_samples.max(1);
    let search = search_len.clamp(1, max_samples);
    let span = QUIET_SPAN_SAMPLES.min(search);
    let quiet =
        max_samples - search + quietest_span(&samples[max_samples - search..max_samples], span);
    quiet.max(1)
}

/// Splits a clip into consecutive ranges of at most `max_samples`, cutting
/// each window at the middle of the quietest 100 ms in its last five seconds
/// (or half the window, when that is shorter), adapted from Cohere's reference
/// processor. An exact sample cut lands mid-word, and each slice starts a
/// fresh sentence with a capital and a closing full stop, so a long dictation
/// reads as many sentences instead of one. Each cut is [`quiet_cut`]'s.
///
/// Every sample is covered exactly once by a non-empty range. Ties pick the
/// latest span, so the ranges are deterministic. The search is energy-based,
/// so continuous speech with no quieter stretch there still cuts at its
/// quietest point, which can land inside a word.
pub(crate) fn chunk_ranges(samples: &[f32], max_samples: usize) -> Vec<Range<usize>> {
    let max_samples = max_samples.max(1);
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < samples.len() {
        if samples.len() - start <= max_samples {
            ranges.push(start..samples.len());
            break;
        }
        let cut = start + quiet_cut(&samples[start..], max_samples);
        ranges.push(start..cut);
        start = cut;
    }
    ranges
}

/// The midpoint of the quietest `span` samples, the latest one on a tie.
pub(super) fn quietest_span(samples: &[f32], span: usize) -> usize {
    if samples.is_empty() {
        return 0;
    }
    let span = span.clamp(1, samples.len());

    let sample_energy = |sample: f32| f64::from(sample) * f64::from(sample);
    let mut energy = samples[..span]
        .iter()
        .copied()
        .map(sample_energy)
        .sum::<f64>();
    let mut quietest = energy;
    let mut quietest_start = 0;
    for next in 1..=samples.len() - span {
        let leaving = sample_energy(samples[next - 1]);
        let entering = sample_energy(samples[next + span - 1]);
        energy += entering - leaving;
        // Ties keep the latest span.
        if energy <= quietest {
            quietest = energy;
            quietest_start = next;
        }
    }
    quietest_start + span / 2
}

/// Where `sample` sits in the clip, in whole milliseconds.
pub(crate) fn sample_offset_ms(sample: usize) -> i64 {
    i64::try_from(sample / 16).unwrap_or(i64::MAX)
}

/// Where a chunk starting at `chunk_start` in the trimmed audio sits in the
/// original clip, in whole milliseconds. A trimmed clip's segment and word
/// times move by this, so they stay on the clip's timeline; the whole clip is
/// the chunk that starts at 0.
pub(super) fn chunk_offset_ms(trim_start: usize, chunk_start: usize) -> i64 {
    sample_offset_ms(trim_start.saturating_add(chunk_start))
}

pub(super) fn timed_spans(
    transcript: transcribe_cpp::Transcript,
    offset_ms: i64,
) -> crate::transcription::transcript::Transcript {
    use crate::transcription::transcript::TranscriptSegment;
    let span = |start_ms: i64, end_ms: i64, text: String| {
        let text = text.trim().to_owned();
        let start_ms = start_ms.max(0);
        (!text.is_empty()).then(|| TranscriptSegment {
            start_ms: start_ms.saturating_add(offset_ms),
            end_ms: end_ms.max(start_ms).saturating_add(offset_ms),
            text,
        })
    };
    crate::transcription::transcript::Transcript {
        segments: transcript
            .segments
            .into_iter()
            .filter_map(|segment| span(segment.t0_ms, segment.t1_ms, segment.text))
            .collect(),
        words: transcript
            .words
            .into_iter()
            .filter_map(|word| span(word.t0_ms, word.t1_ms, word.text))
            .collect(),
        ..Default::default()
    }
}

/// How much audio a trimmed Whisper run keeps around the speech the detector
/// hears, on each side.
const WHISPER_EDGE_MARGIN_SAMPLES: usize = 8_000;

/// The span of a clip of `len` samples a whole-clip run keeps. A Whisper clip
/// loses everything outside its detected speech plus
/// [`WHISPER_EDGE_MARGIN_SAMPLES`]; any other model, and a clip without speech
/// bounds, keeps every sample.
pub(super) fn whisper_span(
    len: usize,
    architecture: &str,
    bounds: Option<Range<usize>>,
) -> Range<usize> {
    match (architecture, bounds) {
        ("whisper", Some(bounds)) => crate::transcription::speech_detector::edge_bounds(
            len,
            bounds,
            WHISPER_EDGE_MARGIN_SAMPLES,
        ),
        _ => 0..len,
    }
}

/// `samples` for a whole-clip run: the span [`whisper_span`] keeps, padded to
/// the minimum duration every chunk and every caller pads to, and where that
/// span starts in `samples`. A clip the span covers whole is borrowed, never
/// copied or padded.
pub(super) fn trimmed_audio<'a>(
    samples: &'a [f32],
    architecture: &str,
    bounds: Option<Range<usize>>,
) -> (Cow<'a, [f32]>, usize) {
    let span = whisper_span(samples.len(), architecture, bounds);
    if span.start == 0 && span.end == samples.len() {
        return (Cow::Borrowed(samples), 0);
    }
    let mut audio = samples[span.clone()].to_vec();
    crate::dictation::pad_for_parakeet(&mut audio);
    (Cow::Owned(audio), span.start)
}

/// Whether one chunk of a long clip, or one piece of a long file, goes to the
/// model. The recording as a whole held speech, but a chunk of it can be only
/// silence (a locked dictation left waiting before the words, or a pause
/// between two pieces), and models such as Cohere and Whisper invent long,
/// repeating text for that (#1194, #1770), or run to their generation cap
/// (#968). Without the detector every chunk runs.
pub(crate) fn chunk_may_hold_speech(samples: &[f32]) -> bool {
    crate::transcription::speech_detector::contains_speech(samples) != Some(false)
}

/// How a whole clip or one chunk of a long clip reaches the model:
/// [`chunk_may_hold_speech`], or, when the detector heard nothing, a second
/// of speech over steady background noise it missed (#4284). A decode of
/// the latter that is only a stock phrase is dropped ([`Hearing::keeps`]).
pub(crate) fn chunk_hearing(samples: &[f32]) -> Hearing {
    Hearing::of(
        !chunk_may_hold_speech(samples),
        samples,
        crate::transcription::noisy_speech::CLIP,
    )
}

/// Whether `error` is a decode stopped at its output limit. A decoder that
/// runs to its generation cap on silence (Qwen3-ASR 1.7B, #968) still ran the
/// whole graph on the device, so a warm-up that ends this way leaves the model
/// warm: it is not a failed device, and not a failed selection.
pub(crate) fn output_truncated(error: &color_eyre::eyre::Report) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<transcribe_cpp::Error>(),
            Some(transcribe_cpp::Error::OutputTruncated { .. })
        )
    })
}

/// Salvages partial transcripts from decodes stopped for repeating
/// (transcribe-cpp 0.4+) or hitting the generation cap on real transcripts
/// (for example Cohere Transcribe 2 looping on trailing silence to its
/// 512-token cap), and treats tiny chunks rejected as too short as empty
/// transcripts instead of failing the run. Warm-up runs keep
/// `OutputTruncated` so callers log their own silence warm-up note.
pub(super) fn salvage_recoverable_outcome(
    result: transcribe_cpp::Result<transcribe_cpp::Transcript>,
    kind: RunKind,
) -> transcribe_cpp::Result<transcribe_cpp::Transcript> {
    match result {
        Err(transcribe_cpp::Error::OutputRepetition {
            partial: Some(partial),
            ..
        }) => Ok(*partial),
        Err(transcribe_cpp::Error::OutputTruncated {
            message,
            partial: Some(partial),
        }) if matches!(kind, RunKind::Transcript) => {
            tracing::warn!(
                %message,
                "transcription output hit the generation cap; salvaging partial transcript"
            );
            Ok(*partial)
        }
        Err(transcribe_cpp::Error::InputTooShort(message)) => {
            tracing::debug!(
                %message,
                "audio chunk was too short for the model; returning an empty transcript"
            );
            Ok(transcribe_cpp::Transcript::default())
        }
        result => result,
    }
}
