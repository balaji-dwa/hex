use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::wire::sha256;
use crate::meeting::{MeetingManifest, MeetingStatus};

#[derive(Deserialize, Serialize)]
pub(super) struct ShareMarker {
    pub recording_id: String,
    pub origin: String,
    pub member_sub: String,
    pub local_id: String,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub(super) enum OutboxState {
    AwaitingFinal,
    Ready {
        frozen_digest: String,
        next_attempt_ms: u64,
        attempts: u32,
    },
    Sent,
    Rejected {
        code: u16,
    },
}

impl OutboxState {
    pub(super) fn ready(body: &[u8]) -> Self {
        Self::Ready {
            frozen_digest: sha256(body),
            next_attempt_ms: 0,
            attempts: 0,
        }
    }

    pub(super) fn defer(&mut self, now: u64) {
        if let Self::Ready {
            next_attempt_ms,
            attempts,
            ..
        } = self
        {
            let delay = (15_000 << (*attempts).min(6)).min(900_000);
            *attempts = attempts.saturating_add(1);
            *next_attempt_ms = now.saturating_add(delay);
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Record {
    pub marker: ShareMarker,
    pub state: OutboxState,
}

impl Record {
    pub(super) fn load(path: &Path) -> io::Result<Self> {
        let record: Self = serde_json::from_slice(&fs::read(path)?)?;
        if record.marker.local_id.starts_with('.')
            || path.file_stem().and_then(|name| name.to_str()) != Some(&record.marker.local_id)
        {
            return Err(io::Error::other("invalid team meeting record"));
        }
        Ok(record)
    }

    pub(super) fn save(&self, path: &Path) -> io::Result<()> {
        crate::durable::write_private(path, &serde_json::to_vec(self)?)
    }
}

pub(super) struct Outbox {
    pub directory: PathBuf,
}

impl Outbox {
    pub(super) fn for_account(root: &Path, origin: &str, member_sub: &str) -> Self {
        Self {
            directory: root.join(sha256(format!("{origin}\0{member_sub}"))),
        }
    }

    pub(super) fn enroll(
        root: &Path,
        manifest: &MeetingManifest,
        identity: Option<(&str, &str)>,
    ) -> io::Result<()> {
        let Some((origin, member_sub)) = identity else {
            return Ok(());
        };
        if manifest.imported || manifest.status != MeetingStatus::Recording {
            return Ok(());
        }
        let outbox = Self::for_account(root, origin, member_sub);
        let path = record_path(&outbox.directory, &manifest.id);
        if path.exists() {
            return Ok(());
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&outbox.directory)?;
        let record = Record {
            marker: ShareMarker {
                recording_id: recording_id()?,
                origin: origin.into(),
                member_sub: member_sub.into(),
                local_id: manifest.id.clone(),
            },
            state: OutboxState::AwaitingFinal,
        };
        record.save(&path)?;
        // The bucket itself may have been created by this enrollment.
        crate::durable::sync_directory(root)?;
        if let Some(support) = root.parent() {
            crate::durable::sync_directory(support)?;
        }
        Ok(())
    }

    pub(super) fn records(&self) -> impl Iterator<Item = PathBuf> {
        files(&self.directory)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
    }
}

pub(super) fn records_for_meeting(root: &Path, id: &str) -> impl Iterator<Item = PathBuf> {
    files(root)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| record_path(&entry.path(), id))
}

fn files(directory: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(directory).into_iter().flatten().flatten()
}

fn record_path(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}.json"))
}

fn recording_id() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("could not generate recording ID"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        u32::from_be_bytes(bytes[..4].try_into().unwrap()),
        u16::from_be_bytes(bytes[4..6].try_into().unwrap()),
        u16::from_be_bytes(bytes[6..8].try_into().unwrap()),
        u16::from_be_bytes(bytes[8..10].try_into().unwrap()),
        u64::from_be_bytes([
            0, 0, bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
        ]),
    ))
}
