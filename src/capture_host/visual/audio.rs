use super::*;
use crate::capture_host::{
    CaptureAudio,
    words::rolling::{Rolling, RollingConfig, TailPolicy},
};
use crate::dictation::{
    StreamingResampler,
    audio::visual::{Lease, Mask},
};
use scrawl_capture::model::TranscriptData;

const RATE: usize = 16_000;
const MAX: usize = RATE * 120;
const BLOCK: usize = RATE / 50;
const IDLE: usize = RATE * 400 / 1000;
const PRE_ROLL: usize = RATE * 300 / 1000;

fn speech(block: &[f32]) -> bool {
    let (r, p) = rms(block);
    r >= 0.008 && p >= 0.018
}

fn config(mode: Mode) -> RollingConfig {
    let (window, search) = if mode == Mode::Hold { (5, 2) } else { (6, 2) };
    RollingConfig {
        window_samples: window * RATE,
        quiet_search_samples: search * RATE,
        tail_policy: TailPolicy::PadToOneSecond,
    }
}

fn rms(block: &[f32]) -> (f32, f32) {
    let mut peak = 0f32;
    let mut sum = 0.;
    for &v in block {
        peak = peak.max(v.abs());
        sum += v * v;
    }
    ((sum / block.len().max(1) as f32).sqrt(), peak)
}

pub(super) struct AudioCollector {
    t0: CaptureInstant,
    lease: Option<Lease>,
    input: mpsc::Receiver<CaptureAudio>,
    mask: Mask,
    resampler: Option<(u32, StreamingResampler)>,
    pcm: Vec<f32>,
    // Absolute 16 kHz sample offsets since the lease opened. Only the
    // pre-roll precedes onset in the PCM offered to Rolling.
    base: usize,
    scanned: usize,
    first_voice_sample: Option<usize>,
    onset: Option<usize>,
    rolling: Option<Rolling>,
    offered: usize,
    masked: usize,
    intervals: usize,
    pub gaps: Vec<(u64, u64)>,
    pub dictation: Vec<(u64, u64)>,
    #[cfg(test)]
    pub transcript: Option<TranscriptData>,
}

impl AudioCollector {
    pub fn open(t0: CaptureInstant, mode: Mode) -> Result<Self, StartError> {
        let (tx, rx) = mpsc::sync_channel(128);
        let mut audio = Self::new(t0, rx, mode);
        audio.lease =
            Some(Lease::open(tx, t0, audio.mask.clone()).ok_or(StartError::AudioUnavailable)?);
        audio.rolling =
            Rolling::start_with_config(transcribe_cpp::CancelToken::new(), config(mode));
        if !cfg!(test)
            && audio.rolling.is_some()
            && !crate::transcription::engine::dictation_transcribing()
            && let Some(engine) = crate::capture_host::DICTATION_ENGINE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(Weak::upgrade)
        {
            engine.prewarm();
        }
        Ok(audio)
    }

    pub fn new(t0: CaptureInstant, input: mpsc::Receiver<CaptureAudio>, mode: Mode) -> Self {
        Self {
            t0,
            lease: None,
            input,
            mask: Mask::default(),
            resampler: None,
            pcm: Vec::with_capacity(IDLE * 2),
            base: 0,
            scanned: 0,
            onset: (mode == Mode::Hold).then_some(0),
            first_voice_sample: None,
            rolling: None,
            offered: 0,
            masked: 0,
            intervals: 0,
            gaps: vec![],
            dictation: vec![],
            #[cfg(test)]
            transcript: None,
        }
    }
    pub fn escalate(&mut self) {
        if let Some(r) = &mut self.rolling {
            r.widen(config(Mode::Walk));
        }
    }
    fn absolute(&self, at: CaptureInstant) -> usize {
        (at.duration_since(self.t0).as_nanos() * RATE as u128 / 1_000_000_000) as usize
    }
    fn capacity(&self) -> usize {
        MAX.saturating_add_signed(self.onset.unwrap_or(self.base) as isize - self.base as isize)
    }
    fn position(&self, at: CaptureInstant) -> usize {
        self.absolute(at)
            .saturating_sub(self.base)
            .min(self.capacity())
    }
    pub fn first_voice_ms(&self) -> Option<u64> {
        self.first_voice_sample.map(|s| s as u64 / 16)
    }
    pub fn onset_ms(&self) -> Option<u64> {
        self.onset.map(|s| s as u64 / 16)
    }
    // PCM time zero can precede onset (pre-roll) or follow it when a
    // delayed drawing event predates the oldest retained idle samples.
    fn pcm_offset_ms(&self) -> i64 {
        (self.base as i64 - self.onset.unwrap_or(self.base) as i64) / 16
    }
    fn advance(&mut self, base: usize) {
        let remove = base.saturating_sub(self.base);
        if remove == 0 {
            return;
        }
        self.pcm.drain(..remove.min(self.pcm.len()));
        self.base = base;
        self.masked = self.masked.saturating_sub(remove);
        self.scanned = self.scanned.saturating_sub(remove);
        let trim = remove as u64 / 16;
        self.gaps.retain_mut(|(a, b)| {
            *a = a.saturating_sub(trim);
            *b = b.saturating_sub(trim);
            *a < *b
        });
    }
    fn activate(&mut self, ms: u64) {
        if self.onset.is_some() {
            return;
        }
        let onset = ms as usize * 16;
        let start = onset.saturating_sub(PRE_ROLL);
        self.advance(start);
        self.onset = Some(onset);
    }
    fn append(&mut self, data: &[f32]) {
        for chunk in data.chunks(IDLE) {
            let room = self.capacity().saturating_sub(self.pcm.len());
            self.pcm.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if self.onset.is_none() && self.pcm.len() > IDLE * 2 {
                self.offer(0, None);
            }
        }
    }
    fn flush(&mut self) {
        if let Some((_, r)) = self.resampler.take() {
            self.append(&r.finish());
        }
    }
    fn pad(&mut self, at: CaptureInstant) {
        if self.onset.is_none() && self.absolute(at) > self.base + IDLE {
            self.offer(0, None);
            if self.onset.is_none() {
                self.advance((self.absolute(at) - IDLE) / BLOCK * BLOCK);
            }
        }
        let end = self.position(at);
        if self.pcm.len() < end {
            self.gaps
                .push((self.pcm.len() as u64 / 16, end as u64 / 16));
            self.pcm.resize(end, 0.);
        }
    }

    pub fn drain(&mut self) {
        self.drain_for(None);
    }

    pub fn drain_for(&mut self, draw_ms: Option<u64>) {
        while let Ok(chunk) = self.input.try_recv() {
            match chunk {
                CaptureAudio::Gap { through, .. } => {
                    self.flush();
                    self.pad(through);
                }
                CaptureAudio::Samples {
                    samples,
                    sample_rate,
                    captured_through,
                } if sample_rate > 0 => {
                    if self
                        .resampler
                        .as_ref()
                        .is_none_or(|(rate, _)| *rate != sample_rate)
                    {
                        self.flush();
                        self.pad(captured_through.sub_frames(samples.len(), sample_rate));
                        self.resampler = StreamingResampler::new(sample_rate)
                            .ok()
                            .map(|r| (sample_rate, r));
                    }
                    if let Some((_, r)) = &mut self.resampler {
                        let data = r.push(&samples);
                        self.append(&data);
                    } else {
                        self.pad(captured_through);
                    }
                }
                _ => {}
            }
        }
        // Allow an in-flight dictation start to catch up to the audio clock.
        self.offer(self.pcm.len().saturating_sub(RATE / 4), draw_ms);
    }

    fn offer(&mut self, through: usize, draw_ms: Option<u64>) {
        let spans = self.mask.spans();
        let previous = self.intervals;
        self.intervals = spans.len();
        self.dictation.clear();
        for (index, (start, end)) in spans.into_iter().enumerate() {
            let a = self.position(start).min(self.pcm.len());
            let b = end
                .map_or(self.capacity(), |e| self.position(e))
                .min(self.pcm.len());
            if a >= b {
                continue;
            }
            self.dictation.push((a as u64 / 16, b.div_ceil(16) as u64));
            // Only newly arrived samples need clearing on an existing interval.
            let a = if index < previous {
                a.max(self.masked)
            } else {
                a
            };
            if a >= b {
                continue;
            }
            if a < self.offered && self.pcm[a..b.min(self.offered)].iter().any(|v| *v != 0.) {
                // A late edge could have reached a submitted piece. Fail closed.
                self.rolling = None;
            }
            self.pcm[a..b].fill(0.);
        }
        self.masked = self.pcm.len();
        if self.first_voice_sample.is_none() {
            let mut blocks = self.pcm[self.scanned..].as_chunks::<BLOCK>().0.iter();
            if let Some(index) = blocks.position(|block| speech(block)) {
                self.first_voice_sample = Some(self.base + self.scanned + index * BLOCK);
            }
            self.scanned = self.pcm.len() / BLOCK * BLOCK;
        }
        let through = if self.onset.is_none() {
            // A slow still may deliver both inputs on one tick. Choose
            // the earlier clock edge before feeding any PCM to Rolling.
            let Some(ms) = self.first_voice_ms().into_iter().chain(draw_ms).min() else {
                let trim = self.pcm.len().saturating_sub(IDLE) / BLOCK * BLOCK;
                self.advance(self.base + trim);
                return;
            };
            let old = self.base;
            self.activate(ms);
            through.saturating_sub(self.base - old)
        } else {
            through
        };
        if through > self.offered {
            if let Some(r) = &mut self.rolling {
                r.push(&self.pcm[self.offered..through]);
            }
            self.offered = through;
        }
    }

    pub fn freeze(&mut self, cutoff: CaptureInstant, cancel: bool) {
        if let Some(mut lease) = self.lease.take() {
            lease.close(if cancel { CaptureInstant::ZERO } else { cutoff });
        }
        self.drain();
        self.flush();
        let end = self.position(cutoff);
        self.pcm.truncate(end);
        self.scanned = self.scanned.min(end);
        self.gaps.retain_mut(|(a, b)| {
            *b = (*b).min(end as u64 / 16);
            *a < *b
        });
        self.pad(cutoff);
        self.offer(self.pcm.len(), None);
        let offset = self.pcm_offset_ms();
        for spans in [&mut self.gaps, &mut self.dictation] {
            spans.retain_mut(|(a, b)| {
                *a = a.saturating_add_signed(offset);
                *b = b.saturating_add_signed(offset);
                *a < *b
            });
        }
    }

    pub fn level(&self) -> f32 {
        let (r, p) = rms(&self.pcm[self.pcm.len().saturating_sub(RATE / 20)..]);
        (r * 6. + p * 0.4).min(1.)
    }
    pub fn voiced(&self) -> bool {
        self.pcm
            .as_chunks::<320>()
            .0
            .iter()
            .filter(|&b| speech(b))
            .take(10)
            .count()
            == 10
    }
    #[cfg(test)]
    pub fn frames(&self) -> usize {
        self.pcm.len()
    }
    pub fn finish_voiced(mut self) -> Option<TranscriptData> {
        let offset = self.pcm_offset_ms();
        #[cfg(test)]
        let fixture = self.transcript.take();
        #[cfg(not(test))]
        let fixture: Option<TranscriptData> = None;
        let mut transcript = fixture.or_else(|| self.rolling.take()?.finish_pcm(self.pcm.len()))?;
        for word in &mut transcript.words {
            word.t0 = word.t0.saturating_add_signed(offset);
            word.t1 = word.t1.saturating_add_signed(offset);
        }
        for segment in &mut transcript.segments {
            segment.t0 = segment.t0.saturating_add_signed(offset);
            segment.t1 = segment.t1.saturating_add_signed(offset);
        }
        Some(transcript)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn t(ms: u64) -> CaptureInstant {
        CaptureInstant::from_nanos(ms * 1_000_000)
    }
    fn pcm(ms: u64) -> AudioCollector {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(CaptureAudio::Samples {
            samples: vec![0.1; ms as usize * 16],
            sample_rate: 16_000,
            captured_through: t(ms),
        })
        .unwrap();
        AudioCollector::new(t(0), rx, Mode::Hold)
    }
    #[test]
    fn concurrent_dictation_is_silence_on_the_same_clock() {
        let mut audio = pcm(1000);
        audio.mask.interval(t(100), t(900));
        audio.freeze(t(950), false);
        assert_eq!(audio.dictation, [(100, 900)]);
        assert_eq!(audio.frames(), 950 * 16);
        assert_eq!(audio.pcm[99 * 16], 0.1);
        assert!(audio.pcm[100 * 16..900 * 16].iter().all(|v| *v == 0.));
        assert_eq!(audio.pcm[900 * 16], 0.1);
        assert!(!audio.voiced());
    }
    #[test]
    fn energy_requires_two_hundred_ms_and_pcm_stops_at_the_walk_cap() {
        for ms in [199, 200] {
            let mut audio = pcm(ms);
            audio.freeze(t(ms), false);
            assert_eq!(audio.voiced(), ms >= 200);
            assert!(audio.level() > 0.);
        }
        let mut audio = pcm(1000);
        audio.freeze(t(150_000), false);
        assert_eq!(audio.frames(), 120 * 16_000);
        assert_eq!(audio.gaps, [(1000, 120_000)]);
    }

    #[test]
    fn idle_chat_retains_only_pre_roll_and_rebases_word_times() {
        let (tx, rx) = mpsc::channel();
        let mut audio = AudioCollector::new(t(0), rx, Mode::Walk);
        for second in 1..=145 {
            tx.send(CaptureAudio::Samples {
                samples: vec![0.; RATE],
                sample_rate: RATE as u32,
                captured_through: t(second * 1000),
            })
            .unwrap();
            audio.drain();
            assert_eq!(audio.first_voice_ms(), None);
            assert_eq!(audio.onset_ms(), None);
            assert_eq!(audio.offered, 0);
            assert_eq!(audio.frames(), IDLE);
        }
        tx.send(CaptureAudio::Samples {
            samples: vec![0.1; RATE],
            sample_rate: RATE as u32,
            captured_through: t(146_000),
        })
        .unwrap();
        audio.drain();
        assert_eq!(audio.first_voice_ms(), Some(145_000));
        assert_eq!(audio.onset_ms(), Some(145_000));
        audio.freeze(t(146_000), false);
        assert_eq!(audio.frames(), RATE + PRE_ROLL);
        assert_eq!(audio.offered, audio.frames());
        assert!(audio.pcm[..PRE_ROLL].iter().all(|v| *v == 0.));
        assert_eq!(audio.pcm[PRE_ROLL], 0.1);
        audio.transcript = Some(TranscriptData {
            words: vec![scrawl_capture::model::WordTiming {
                t0: 290,
                t1: 730,
                text: "word".into(),
            }],
            ..Default::default()
        });
        let word = &audio.finish_voiced().unwrap().words[0];
        assert_eq!((word.t0, word.t1), (0, 430));
    }

    #[test]
    fn draw_before_retained_audio_moves_words_segments_and_spans_later() {
        let (tx, rx) = mpsc::channel();
        let mut audio = AudioCollector::new(t(0), rx, Mode::Walk);
        tx.send(CaptureAudio::Samples {
            samples: vec![0.1; RATE / 4],
            sample_rate: RATE as u32,
            captured_through: t(2250),
        })
        .unwrap();
        audio.drain_for(Some(1000));
        assert_eq!(audio.onset_ms(), Some(1000));
        assert_eq!(audio.pcm_offset_ms(), 600);
        audio.freeze(t(2250), false);
        assert_eq!(audio.gaps, [(600, 1000)]);
        audio.transcript = Some(TranscriptData {
            words: vec![scrawl_capture::model::WordTiming {
                t0: 400,
                t1: 650,
                text: "word".into(),
            }],
            segments: vec![scrawl_capture::model::TranscriptSegment {
                t0: 400,
                t1: 650,
                text: "word".into(),
            }],
            ..Default::default()
        });
        let transcript = audio.finish_voiced().unwrap();
        let word = &transcript.words[0];
        let segment = &transcript.segments[0];
        assert_eq!((word.t0, word.t1), (1000, 1250));
        assert_eq!((segment.t0, segment.t1), (1000, 1250));
    }

    #[test]
    fn masked_dictation_cannot_arm_chat_and_mark_onset_keeps_the_entire_cap() {
        let mut audio = pcm(1000);
        audio.onset = None;
        audio.mask.interval(t(0), t(1000));
        audio.drain();
        assert_eq!(audio.first_voice_ms(), None);
        assert_eq!(audio.onset_ms(), None);
        audio.activate(1000);
        audio.freeze(t(130_000), false);
        assert_eq!(audio.frames(), MAX + PRE_ROLL);
        assert_eq!(audio.gaps, [(0, 120_000)]);
        assert!(audio.dictation.is_empty());
    }
}
