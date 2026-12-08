//! Uploads live recordings that started with a verified team session.

pub(crate) mod live;
mod outbox;
mod wire;

#[cfg(test)]
mod tests;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::meeting::{MeetingManifest, MeetingStatus};
use crate::team_auth::{AuthError, Client, now_ms};

use outbox::{Outbox, OutboxState, Record};
use wire::{PayloadError, payload, sha256};

const ENDPOINT: &str = "/api/hex/meetings";
const POLL: Duration = Duration::from_secs(15);

static WORKER: Mutex<Option<Worker>> = Mutex::new(None);
static ENROLLMENT_PAUSED: AtomicBool = AtomicBool::new(false);

struct Worker {
    member: String,
    origin: String,
    cancelled: Arc<AtomicBool>,
    signal: SyncSender<()>,
    done: Receiver<Option<AuthError>>,
}

fn root() -> Option<PathBuf> {
    Some(crate::app_paths::support_dir().ok()?.join("meeting-sync"))
}

/// Called by the recorder after the capture queues and their writer start.
/// The saved session read and marker write never run on an audio callback.
pub(crate) fn enroll(manifest: &MeetingManifest) {
    if ENROLLMENT_PAUSED.load(Ordering::Acquire) || !crate::labs::team_auth_for_recording() {
        return;
    }
    let (Some(root), Ok(auth)) = (root(), Client::configured()) else {
        return;
    };
    let Some(member) = auth.stored_member_sub() else {
        return;
    };
    if Outbox::enroll(&root, manifest, Some((auth.origin(), &member))).is_err() {
        tracing::warn!("Could not create team meeting share marker");
    }
}

pub(crate) fn calendar_hashes(
    calendar: &crate::meeting::MeetingCalendar,
) -> (Option<String>, Option<String>) {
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
    (uid_hash, call_hash)
}

/// Returns the server-side `recording_id` (UUIDv4) enrolled for `local_id`,
/// so live turns, compiled research briefs, and the final meeting upload all
/// share the exact same `recording_id`.
pub(crate) fn recording_id_for_local(local_id: &str) -> Option<String> {
    let root = root()?;
    let auth = Client::configured().ok()?;
    let member = auth.stored_member_sub();
    for path in outbox::records_for_meeting(&root, local_id) {
        let Ok(record) = Record::load(&path) else {
            continue;
        };
        if record.marker.origin == auth.origin()
            && member
                .as_deref()
                .is_none_or(|sub| record.marker.member_sub == sub)
        {
            return Some(record.marker.recording_id);
        }
    }
    None
}

/// Freeze the exact bytes while publishing Complete, before local edits can
/// change them. Recovery uses the same path. No transcript is stored here.
pub(crate) fn freeze(directory: &Path, manifest: &MeetingManifest) {
    if let Some(root) = root() {
        freeze_in(&root, directory, manifest);
    }
}

fn freeze_in(root: &Path, directory: &Path, manifest: &MeetingManifest) {
    if manifest.imported {
        return;
    }
    for path in outbox::records_for_meeting(root, &manifest.id) {
        let Ok(mut record) = Record::load(&path) else {
            continue;
        };
        if record.state == OutboxState::AwaitingFinal {
            match payload(directory, manifest, &record.marker.recording_id) {
                Ok(body) => record.state = OutboxState::ready(&body),
                Err(PayloadError::Rejected(code)) => record.state = OutboxState::Rejected { code },
                Err(PayloadError::Read) => continue,
            }
            if record.save(&path).is_err() {
                tracing::warn!("Could not freeze team meeting payload");
            }
        }
    }
}

pub(crate) fn wake() {
    if let Some(worker) = WORKER.lock().unwrap().as_ref() {
        let _ = worker.signal.try_send(());
    }
}

pub(crate) fn stop() {
    if let Some(worker) = WORKER.lock().unwrap().as_ref() {
        worker.stop();
    }
}

/// Sign-out clears the session asynchronously. A rejected token may stay
/// on disk until the user signs in again.
pub(crate) fn pause_enrollment(paused: bool) {
    ENROLLMENT_PAUSED.store(paused, Ordering::Release);
}

pub(crate) fn reconcile(
    member: Option<&str>,
    wake_ui: Arc<dyn Fn() + Send + Sync>,
) -> Option<AuthError> {
    let expected_origin = crate::team_auth::effective_origin_normalized();
    let mut current = WORKER.lock().unwrap();
    if let Some(worker) = current.as_ref() {
        let same = member == Some(worker.member.as_str())
            && expected_origin
                .as_deref()
                .is_none_or(|origin| origin == worker.origin);
        if !same {
            worker.stop();
        }
        let error = match worker.done.try_recv() {
            Ok(error) => error,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
        };
        let cancelled = worker.cancelled.load(Ordering::Acquire);
        *current = None;
        if same && !cancelled && error.is_some() {
            return error;
        }
    }
    if let Some(member) = member {
        *current = Worker::start(member, wake_ui);
    }
    None
}

impl Worker {
    fn start(member: &str, wake_ui: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let auth = Client::configured().ok()?;
        let origin = auth.origin().to_owned();
        let outbox = Outbox::for_account(&root()?, auth.origin(), member);
        let meetings = crate::meeting::root().ok()?;
        let member = member.to_owned();
        let worker_member = member.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let (signal, signals) = mpsc::sync_channel(1);
        let (finish, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("hex-team-meetings".into())
            .spawn(move || {
                let (member, cancelled) = (worker_member.as_str(), worker_cancelled.as_ref());
                let error = loop {
                    if let Err(error) =
                        reconcile_outbox(&outbox, &meetings, &auth, member, cancelled)
                    {
                        break Some(error);
                    }
                    if cancelled.load(Ordering::Acquire) {
                        break None;
                    }
                    let _ = signals.recv_timeout(POLL);
                };
                let _ = finish.send(error);
                wake_ui();
            })
            .ok()?;
        Some(Self {
            member,
            origin,
            cancelled,
            signal,
            done,
        })
    }

    fn stop(&self) {
        self.cancelled.store(true, Ordering::Release);
        let _ = self.signal.try_send(());
    }
}

fn reconcile_outbox(
    outbox: &Outbox,
    meetings: &Path,
    auth: &Client,
    member: &str,
    cancelled: &AtomicBool,
) -> Result<(), AuthError> {
    for path in outbox.records() {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        let Ok(mut record) = Record::load(&path) else {
            continue;
        };
        if record.marker.origin != auth.origin() || record.marker.member_sub != member {
            continue;
        }
        let directory = meetings.join(&record.marker.local_id);
        process(&path, &mut record, &directory, now_ms(), |body| {
            auth.send_authorized(member, ENDPOINT, Some(body), cancelled)
                .map(|response| response.status().as_u16())
        })?;
    }
    Ok(())
}

fn process(
    path: &Path,
    record: &mut Record,
    directory: &Path,
    now: u64,
    send: impl FnOnce(&[u8]) -> Result<u16, AuthError>,
) -> Result<(), AuthError> {
    if missing(directory) {
        let _ = fs::remove_file(path);
        return Ok(());
    }
    match &record.state {
        OutboxState::Sent | OutboxState::Rejected { .. } => return Ok(()),
        OutboxState::Ready {
            next_attempt_ms, ..
        } if now < *next_attempt_ms => return Ok(()),
        _ => {}
    }
    let Ok(manifest) = crate::meeting::read_manifest(directory) else {
        return Ok(());
    };
    if manifest.imported
        || manifest.id != record.marker.local_id
        || manifest.status != MeetingStatus::Complete
    {
        return Ok(());
    }
    if record.state == OutboxState::AwaitingFinal {
        // Final publication freezes the digest before writing Complete. A
        // scan that loaded the marker before that write must use its new state.
        let Ok(latest) = Record::load(path) else {
            return Ok(());
        };
        record.state = latest.state;
        if matches!(
            record.state,
            OutboxState::Sent | OutboxState::Rejected { .. }
        ) {
            return Ok(());
        }
    }
    let body = match payload(directory, &manifest, &record.marker.recording_id) {
        Ok(body) => body,
        Err(PayloadError::Read) => return Ok(()),
        Err(PayloadError::Rejected(code)) => {
            record.state = OutboxState::Rejected { code };
            let _ = record.save(path);
            return Ok(());
        }
    };
    match &record.state {
        OutboxState::AwaitingFinal => {
            record.state = OutboxState::ready(&body);
            if record.save(path).is_err() {
                return Ok(());
            }
        }
        OutboxState::Ready { frozen_digest, .. } if sha256(&body) != *frozen_digest => {
            // Replaying this ID with edited bytes could conflict with a
            // request that was accepted before the connection was lost.
            record.state = OutboxState::Rejected { code: 409 };
            let _ = record.save(path);
            return Ok(());
        }
        _ => {}
    }
    if missing(directory) {
        let _ = fs::remove_file(path);
        return Ok(());
    }
    match send(&body) {
        Ok(200 | 202) => record.state = OutboxState::Sent,
        Ok(code @ (400 | 409 | 413)) => record.state = OutboxState::Rejected { code },
        Ok(401) => return Err(AuthError::Refresh),
        Ok(403) => return Err(AuthError::Denied),
        Err(error) if error.requires_reauth() => return Err(error),
        Err(AuthError::Cancelled) => return Ok(()),
        Ok(_) | Err(_) => record.state.defer(now_ms().max(now)),
    }
    let _ = record.save(path);
    Ok(())
}

fn missing(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound)
}
