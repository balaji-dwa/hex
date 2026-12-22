use std::sync::Arc;

use scrawl_capture::audio::RecordedAudio;
use scrawl_capture::capture::{InputSink, Start};
use scrawl_capture::transcribe::Transcriber;

#[cfg(target_os = "macos")]
use super::context_probe;
use super::{CaptureEngine, Recording, Sealed, Written};

impl CaptureEngine for scrawl_capture::capture::Engine {
    fn start(&self, start: Start) -> anyhow::Result<Box<dyn Recording>> {
        Ok(Box::new(scrawl_capture::capture::Engine::start(
            self, start,
        )?))
    }
}

impl Recording for scrawl_capture::capture::Capture {
    fn route_context(&self) -> Option<scrawl_capture::capture::RouteContext> {
        Some(scrawl_capture::capture::Capture::route_context(self))
    }
    fn cancel(self: Box<Self>) {
        scrawl_capture::capture::Capture::cancel(*self);
    }

    fn stop(self: Box<Self>) -> Box<dyn Sealed> {
        let sealed = scrawl_capture::capture::Capture::stop(*self);
        #[cfg(target_os = "macos")]
        context_probe::capture_early(sealed.dir(), sealed.route_context());
        Box::new(sealed)
    }

    fn input(&self) -> Option<InputSink> {
        Some(scrawl_capture::capture::Capture::input(self).clone())
    }

    fn failure(&self) -> Option<String> {
        scrawl_capture::capture::Capture::screen_failure(self)
    }
}

impl Sealed for scrawl_capture::capture::SealedCapture {
    fn set_transcriber(&mut self, transcriber: Arc<dyn Transcriber>) {
        scrawl_capture::capture::SealedCapture::set_transcriber(self, transcriber);
    }

    fn cancel(self: Box<Self>) {
        #[cfg(target_os = "macos")]
        context_probe::discard(self.dir());
        scrawl_capture::capture::SealedCapture::cancel(*self);
    }

    fn finish(self: Box<Self>, audio: Option<RecordedAudio>) -> anyhow::Result<Written> {
        #[cfg(target_os = "macos")]
        let early = context_probe::take_early(self.dir());
        let finished = scrawl_capture::capture::SealedCapture::finish(*self, audio)?;
        #[cfg(target_os = "macos")]
        context_probe::enrich_finished(&finished, early);
        tracing::info!(
            bundle = %finished.dir.display(),
            duration_ms = finished.duration_ms,
            // Counts only: the summary holds the capture's transcript.
            summary_chars = finished.summary.chars().count(),
            "capture written"
        );
        Ok(Written {
            words: finished.words,
            gaps: finished.gaps,
            audio_stopped_at_ms: finished.bundle.audio_stopped_at_ms,
            missing_transcript: finished.missing_transcript,
            transcript_pending: finished.transcript_pending,
            deferred_transcript: finished.deferred_transcript,
        })
    }

    fn route_context(&self) -> Option<scrawl_capture::capture::RouteContext> {
        Some(scrawl_capture::capture::SealedCapture::route_context(self).clone())
    }
}
