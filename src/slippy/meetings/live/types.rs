//! Data types and wire payloads for the live in-call meeting assistant.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::meeting::{MeetingSource, NameSource, Speakers, TranscriptEntry};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrepBullet {
    pub section: String,
    pub text: String,
    #[serde(default)]
    pub priority: u8,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrepSheet {
    #[serde(default)]
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub as_of_ms: u64,
    #[serde(default)]
    pub word_count: usize,
    #[serde(default)]
    pub cap_words: usize,
    #[serde(default)]
    pub empty_reason: Option<String>,
    #[serde(default)]
    pub bullets: Vec<PrepBullet>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ActiveTask {
    pub id: String,
    pub topic: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CardKind {
    Whisper,
    Answer,
    Finding,
    PdfReady,
}

#[derive(Clone, Debug)]
pub(crate) struct LiveCard {
    pub seq: u64,
    pub kind: CardKind,
    pub question: Option<String>,
    pub text: String,
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamingAsk {
    pub question: String,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot {
    pub recording_id: Option<String>,
    pub title: String,
    pub prep: Option<PrepSheet>,
    pub prep_loading: bool,
    pub cards: Vec<LiveCard>,
    pub streaming_ask: Option<StreamingAsk>,
    pub active_tasks: Vec<ActiveTask>,
    pub asking: bool,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LiveEventWire {
    pub(super) seq: u64,
    pub(super) kind: String,
    #[serde(default)]
    pub(super) payload: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnResponseWire {
    #[serde(default)]
    pub(super) events: Vec<LiveEventWire>,
    #[serde(default)]
    pub(super) active_tasks: Vec<ActiveTask>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EventsResponseWire {
    #[serde(default)]
    pub(super) next_seq: u64,
    #[serde(default)]
    pub(super) events: Vec<LiveEventWire>,
    #[serde(default)]
    pub(super) active_tasks: Vec<ActiveTask>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnWire {
    pub(super) id: String,
    pub(super) start_ms: u64,
    pub(super) end_ms: u64,
    pub(super) speaker: String,
    pub(super) text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnRequestWire {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) turns: Vec<TurnWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) provisional: Option<TurnWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ask: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) heartbeat_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) prep: Option<PrepSheet>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cancel_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) sent_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) recording_started_ms: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PrepRequestWire {
    pub(super) recording_id: String,
    pub(super) title: String,
    pub(super) attendees: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) uid_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) call_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) occurrence_start_ms: Option<u64>,
    pub(super) force_refresh: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FeedbackRequestWire {
    pub(super) event_seq: u64,
    pub(super) helpful: bool,
}

pub(super) fn build_turns(
    slice: &[TranscriptEntry],
    offset: usize,
    speakers: &Speakers,
) -> Vec<TurnWire> {
    slice
        .iter()
        .enumerate()
        .filter_map(|(i, entry)| {
            let text = entry.text.trim();
            if text.is_empty() {
                return None;
            }
            let speaker = match entry.source {
                MeetingSource::Microphone => "You".to_owned(),
                MeetingSource::System => match entry.speaker {
                    Some(ref id) => match speakers.get(id) {
                        Some(found)
                            if found.is_named()
                                && matches!(
                                    found.name_source(),
                                    NameSource::CallApp | NameSource::User
                                ) =>
                        {
                            found.display_label().to_owned()
                        }
                        Some(found) => found
                            .voice_label()
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("Speaker {}", id.number())),
                        None => format!("Speaker {}", id.number()),
                    },
                    None => "Remote".to_owned(),
                },
            };
            Some(TurnWire {
                id: format!("t{}", offset + i + 1),
                start_ms: entry.start_ms,
                end_ms: entry.end_ms,
                speaker,
                text: text.to_owned(),
            })
        })
        .collect()
}

fn extract_sources(payload: &Value) -> Vec<String> {
    payload
        .get("sources")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("label").and_then(|l| l.as_str()))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .take(3)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn wire_event_to_card(ev: LiveEventWire) -> Option<LiveCard> {
    match ev.kind.as_str() {
        "whisper" => {
            let text = ev.payload.get("text")?.as_str()?.trim().to_owned();
            if text.is_empty() {
                return None;
            }
            Some(LiveCard {
                seq: ev.seq,
                kind: CardKind::Whisper,
                question: None,
                text,
                sources: extract_sources(&ev.payload),
            })
        }
        "answer" => {
            let text = ev.payload.get("text")?.as_str()?.trim().to_owned();
            if text.is_empty() {
                return None;
            }
            let question = ev
                .payload
                .get("question")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            Some(LiveCard {
                seq: ev.seq,
                kind: CardKind::Answer,
                question,
                text,
                sources: extract_sources(&ev.payload),
            })
        }
        "subagent" => {
            let sub_kind = ev
                .payload
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match sub_kind {
                "finding" => {
                    let text = ev.payload.get("text")?.as_str()?.trim().to_owned();
                    if text.is_empty() {
                        return None;
                    }
                    let topic = ev
                        .payload
                        .get("topic")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                    Some(LiveCard {
                        seq: ev.seq,
                        kind: CardKind::Finding,
                        question: topic,
                        text,
                        sources: Vec::new(),
                    })
                }
                "pdf_ready" => {
                    let filename = ev
                        .payload
                        .get("filename")
                        .and_then(|v| v.as_str())
                        .unwrap_or("research-brief.pdf");
                    Some(LiveCard {
                        seq: ev.seq,
                        kind: CardKind::PdfReady,
                        question: None,
                        text: format!("{filename} ready (attaches to #meeting-notes)"),
                        sources: Vec::new(),
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}
