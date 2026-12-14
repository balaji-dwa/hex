//! The only meeting data that crosses the team upload boundary.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::meeting::{
    MeetingCalendar, MeetingManifest, MeetingSource, NameSource, SpeakerId, TitleSource,
    TranscriptEntry,
};

const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
const MAX_DURATION_MS: u64 = 8 * 60 * 60 * 1000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MeetingUploadV1<'a> {
    v: u8,
    recording_id: &'a str,
    started_at_ms: u64,
    ended_at_ms: u64,
    duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    app: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    calendar: Option<Calendar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speakers: Option<Vec<WireSpeaker>>,
    entries: Vec<Entry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireSpeaker {
    id: String,
    label: String,
    kind: &'static str,
    from: &'static str,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Calendar {
    #[serde(skip_serializing_if = "Option::is_none")]
    uid_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    call_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    occurrence_start_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    occurrence_end_ms: Option<u64>,
}

impl Calendar {
    fn from_manifest(calendar: &MeetingCalendar) -> Option<Self> {
        let uid_hash = calendar
            .external_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .map(sha256);
        let call_hash = calendar
            .room_key
            .as_deref()
            .filter(|key| !key.is_empty())
            .map(sha256);
        let occurrence_start_ms = calendar.scheduled_start_ms.filter(|start| *start > 0);
        let occurrence_end_ms = calendar
            .scheduled_end_ms
            .filter(|end| occurrence_start_ms.is_some_and(|start| *end >= start));
        (uid_hash.is_some() || call_hash.is_some() || occurrence_start_ms.is_some()).then_some(
            Self {
                uid_hash,
                call_hash,
                occurrence_start_ms,
                occurrence_end_ms,
            },
        )
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    source: MeetingSource,
    start_ms: u64,
    end_ms: u64,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    speaker: Option<String>,
}

#[derive(Debug)]
pub(super) enum PayloadError {
    Read,
    Rejected(u16),
}

impl From<io::Error> for PayloadError {
    fn from(_: io::Error) -> Self {
        Self::Read
    }
}

pub(super) fn payload(
    directory: &Path,
    manifest: &MeetingManifest,
    recording_id: &str,
) -> Result<Vec<u8>, PayloadError> {
    let started_at_ms = manifest.created_at_ms;
    let ended_at_ms = manifest.ended_at_ms.ok_or(PayloadError::Rejected(400))?;
    let duration_ms = manifest.duration_ms.ok_or(PayloadError::Rejected(400))?;
    if started_at_ms == 0
        || ended_at_ms < started_at_ms
        || !(1..=MAX_DURATION_MS).contains(&duration_ms)
    {
        return Err(PayloadError::Rejected(400));
    }

    // .ndjson includes local speaker IDs and can be larger than the wire
    // body. Bound reads as well as the exact serialized request below.
    const MAX_LOCAL_BYTES: u64 = 4 * MAX_BODY as u64;
    let file = File::open(directory.join("transcript.ndjson"))?;
    if file.metadata()?.len() > MAX_LOCAL_BYTES {
        return Err(PayloadError::Rejected(413));
    }
    let reader = BufReader::new(file.take(MAX_LOCAL_BYTES + 1));
    let mut entries = Vec::new();
    let mut referenced_speakers: HashSet<SpeakerId> = HashSet::new();
    for line in reader.lines() {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        let line: TranscriptEntry =
            serde_json::from_str(&line).map_err(|_| PayloadError::Rejected(400))?;
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        if entries.len() == MAX_ENTRIES
            || line.end_ms < line.start_ms
            || text.encode_utf16().count() > 4_000
        {
            return Err(PayloadError::Rejected(400));
        }
        let speaker = match (line.source, line.speaker.as_ref()) {
            (MeetingSource::System, Some(id)) if manifest.speakers.get(id).is_some() => {
                referenced_speakers.insert(id.clone());
                Some(id.to_string())
            }
            _ => None,
        };
        entries.push(Entry {
            source: line.source,
            start_ms: line.start_ms,
            end_ms: line.end_ms,
            text: text.to_owned(),
            speaker,
        });
    }
    if entries.is_empty() {
        return Err(PayloadError::Rejected(400));
    }

    let wire_speakers: Vec<WireSpeaker> = manifest
        .speakers
        .iter()
        .filter(|speaker| referenced_speakers.contains(speaker.id()))
        .map(|speaker| WireSpeaker {
            id: speaker.id().to_string(),
            label: speaker.display_label().to_owned(),
            kind: if speaker.is_named() { "named" } else { "voice" },
            from: match speaker.name_source() {
                NameSource::CallApp => "app",
                NameSource::User => "user",
                NameSource::Voice => "voice",
                NameSource::Calendar => "calendar",
            },
        })
        .collect();
    let speakers = (!wire_speakers.is_empty()).then_some(wire_speakers);

    let title = match manifest.title_source() {
        TitleSource::User => Some(manifest.title.as_str()),
        TitleSource::Calendar if manifest.title != "Meeting" => Some(manifest.title.as_str()),
        _ => None,
    };
    let body = serde_json::to_vec(&MeetingUploadV1 {
        v: 1,
        recording_id,
        started_at_ms,
        ended_at_ms,
        duration_ms,
        title: bounded(title, 200),
        app: bounded(manifest.app.as_deref(), 64),
        calendar: manifest.calendar.as_ref().and_then(Calendar::from_manifest),
        speakers,
        entries,
    })
    .map_err(|_| PayloadError::Rejected(400))?;
    if body.len() > MAX_BODY {
        return Err(PayloadError::Rejected(413));
    }
    Ok(body)
}

pub(super) fn sha256(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

fn bounded(value: Option<&str>, limit: usize) -> Option<&str> {
    trimmed(value).filter(|text| text.encode_utf16().count() <= limit)
}
