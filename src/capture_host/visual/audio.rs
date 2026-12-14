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

fn config(mode: Mode) -> RollingConfig {
    let (window, search) = if mode == Mode::Hold { (8, 3) } else { (15, 5) };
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
        let mut audio = Self::new(t0, rx);
        audio.lease =
            Some(Lease::open(tx, t0, audio.mask.clone()).ok_or(StartError::AnnotateRecording)?);
        audio.rolling =
            Rolling::start_with_config(transcribe_cpp::CancelToken::new(), config(mode));
        Ok(audio)
    }

    pub fn new(t0: CaptureInstant, input: mpsc::Receiver<CaptureAudio>) -> Self {
        Self {
            t0,
            lease: None,
            input,
            mask: Mask::default(),
            resampler: None,
            pcm: Vec::with_capacity(MAX),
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
    fn position(&self, at: CaptureInstant) -> usize {
        (at.duration_since(self.t0).as_nanos() * RATE as u128 / 1_000_000_000).min(MAX as u128)
            as usize
    }
    fn append(&mut self, data: &[f32]) {
        self.pcm
            .extend_from_slice(&data[..data.len().min(MAX - self.pcm.len())]);
    }
    fn flush(&mut self) {
        if let Some((_, r)) = self.resampler.take() {
            self.append(&r.finish());
        }
    }
    fn pad(&mut self, at: CaptureInstant) {
        let end = self.position(at);
        if self.pcm.len() < end {
            self.gaps
                .push((self.pcm.len() as u64 / 16, end as u64 / 16));
            self.pcm.resize(end, 0.);
        }
    }

    pub fn drain(&mut self) {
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
        self.offer(self.pcm.len().saturating_sub(RATE / 4));
    }

    fn offer(&mut self, through: usize) {
        let spans = self.mask.spans();
        let previous = self.intervals;
        self.intervals = spans.len();
        self.dictation.clear();
        for (index, (start, end)) in spans.into_iter().enumerate() {
            let a = self.position(start).min(self.pcm.len());
            let b = end.map_or(MAX, |e| self.position(e)).min(self.pcm.len());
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
        self.gaps.retain_mut(|(a, b)| {
            *b = (*b).min(end as u64 / 16);
            *a < *b
        });
        self.pad(cutoff);
        self.offer(self.pcm.len());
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
            .filter(|&b| {
                let (r, p) = rms(b);
                r >= 0.008 && p >= 0.018
            })
            .take(10)
            .count()
            == 10
    }
    #[cfg(test)]
    pub fn frames(&self) -> usize {
        self.pcm.len()
    }
    pub fn finish(mut self) -> Option<TranscriptData> {
        if !self.voiced() {
            return None;
        }
        #[cfg(test)]
        if self.transcript.is_some() {
            return self.transcript;
        }
        self.rolling.take()?.finish_pcm(self.pcm.len())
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
        AudioCollector::new(t(0), rx)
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
}
