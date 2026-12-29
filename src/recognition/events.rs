//! What the dictation worker's events do to the HUD, the Caps Lock light, and
//! the activity log.

use color_eyre::Result;

use super::DictationSink;
use crate::desktop::events::{DictationPhase, EventLog, VoiceEvent, VoiceState, now_ms};
use crate::dictation::audio::DictationAudio;
use crate::dictation::indicator::DictationIndicatorEvent;
use crate::feedback::{self, Tone};
use crate::parakeet::{
    DictationJobStage, DictationWorker, PasteKind, TranscriptionTarget, WorkerEvent,
};
use crate::suppression::DiscardCause;

/// Reports one finished stage of the dictation worker's work.
pub(super) fn handle_dictation_event(
    event: WorkerEvent,
    events: &mut EventLog,
    indicator: DictationSink<'_>,
) -> Result<()> {
    match event {
        WorkerEvent::Completed {
            job_id,
            result: Ok(text),
            ..
        } if text.trim().is_empty() => {
            events.dictation(DictationPhase::Discarded, "")?;
            indicator.send(DictationIndicatorEvent::JobCompleted {
                job_id: job_id.value(),
            });
        }
        WorkerEvent::Completed {
            job_id,
            target,
            result: Ok(text),
            processing,
        } => {
            let phase = match target {
                TranscriptionTarget::Paste
                | TranscriptionTarget::CopyOnlyPaste
                | TranscriptionTarget::RawCopyOnlyPaste
                | TranscriptionTarget::RawPaste => DictationPhase::Pasted,
                TranscriptionTarget::Print
                | TranscriptionTarget::RawPrint
                | TranscriptionTarget::Translate => DictationPhase::Printed,
                TranscriptionTarget::Service => return Ok(()),
            };
            feedback::play(Tone::DictationDone);
            if matches!(target, TranscriptionTarget::Translate) {
                events.dictation(phase, "")?;
            } else {
                events.processed_dictation(phase, text, processing)?;
            }
            indicator.send(DictationIndicatorEvent::JobCompleted {
                job_id: job_id.value(),
            });
        }
        WorkerEvent::Completed {
            job_id,
            result: Err(error),
            ..
        } => {
            tracing::error!(%error, "dictation failed");
            feedback::play(Tone::Error);
            events.dictation(DictationPhase::Failed(error.clone()), "")?;
            indicator.send(DictationIndicatorEvent::JobFailed {
                job_id: job_id.value(),
                message: Some(error),
            });
        }
        WorkerEvent::Stage { job_id, stage } => {
            indicator.send(match stage {
                DictationJobStage::Transcribing => DictationIndicatorEvent::Transcribing {
                    job_id: job_id.value(),
                },
                DictationJobStage::Processing => DictationIndicatorEvent::Processing {
                    job_id: job_id.value(),
                },
            });
        }
        WorkerEvent::ModelFailed(error) => {
            tracing::error!(%error, "dictation failed");
            feedback::play(Tone::Error);
            events.dictation(DictationPhase::Failed(error.clone()), "")?;
            indicator.send(DictationIndicatorEvent::Failed {
                message: Some(error),
            });
        }
        WorkerEvent::Pasted {
            kind,
            result: Ok(text),
        } => {
            let phase = match kind {
                PasteKind::LastTranscript => DictationPhase::Repasted,
            };
            events.dictation(phase, text)?;
        }
        WorkerEvent::Pasted {
            result: Err(error), ..
        } => {
            feedback::play(Tone::Error);
            if crate::paste::refused_by_macos(&error) {
                // The same notice a refused dictation paste shows: Paste Last
                // has no job, so it goes out as a capture-level failure. Other
                // Paste Last failures keep the tone and the log alone.
                indicator.send(DictationIndicatorEvent::Failed {
                    message: Some(error.clone()),
                });
            }
            events.dictation(DictationPhase::Failed(error), "")?;
        }
    }
    Ok(())
}

pub(super) fn fail_capture(
    message: String,
    worker: &DictationWorker,
    device: &str,
    events: &mut EventLog,
    indicator: DictationSink<'_>,
) -> Result<()> {
    feedback::play(Tone::Error);
    events.dictation(DictationPhase::Failed(message.clone()), "")?;
    indicator.send(DictationIndicatorEvent::Failed {
        message: Some(message),
    });
    emit_engine_state(events, false, worker, device)
}

#[derive(Clone, Copy)]
pub(super) enum CaptureEnd {
    /// The capture never became a dictation; no feedback tone.
    Discarded(Option<DiscardCause>),
    /// The capture ended unfinished: the cancel shortcut, or Hex itself
    /// when its shortcuts were suspended or the event tap was lost.
    Cancelled,
}

/// Cancels the active capture before reporting the ending.
pub(super) fn end_capture(
    end: CaptureEnd,
    dictation: &DictationAudio,
    device: &str,
    events: &mut EventLog,
    indicator: DictationSink<'_>,
) -> Result<()> {
    dictation.cancel()?;
    report_capture_end(end, device, events, indicator)
}

pub(super) fn report_capture_end(
    end: CaptureEnd,
    device: &str,
    events: &mut EventLog,
    indicator: DictationSink<'_>,
) -> Result<()> {
    let indicator_event = match end {
        CaptureEnd::Discarded(cause) => {
            events.discarded_dictation(cause.map(DiscardCause::as_str))?;
            DictationIndicatorEvent::Discarded
        }
        CaptureEnd::Cancelled => {
            events.dictation(DictationPhase::Cancelled, "")?;
            DictationIndicatorEvent::Cancelled
        }
    };
    indicator.send(indicator_event);
    emit_state(events, false, device)
}

/// Emits the listener's voice state for the HUD and Activity.
pub(super) fn emit_state(events: &mut EventLog, suppressed: bool, device: &str) -> Result<()> {
    emit_voice_state(events, suppressed, false, device)
}

pub(super) fn emit_engine_state(
    events: &mut EventLog,
    capturing: bool,
    worker: &DictationWorker,
    device: &str,
) -> Result<()> {
    emit_voice_state(events, capturing, worker.is_busy(), device)
}

fn emit_voice_state(
    events: &mut EventLog,
    capturing: bool,
    transcribing: bool,
    device: &str,
) -> Result<()> {
    events.emit(&VoiceEvent::State {
        timestamp_ms: now_ms(),
        state: if capturing {
            VoiceState::Dictating
        } else if transcribing {
            VoiceState::Transcribing
        } else {
            VoiceState::Listening
        },
        device: device.into(),
    })?;
    Ok(())
}
