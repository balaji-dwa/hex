use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use super::{
    Command, FileKey, MAX_IMAGES, PREWARM_LIMIT, Shared, current, enqueue, remember, report,
};
use crate::slippy::client::{AttachmentMeta, Client, Detail, Error, Role};
use crate::team_auth::AuthError;

/// Picks the newest recent task whose detail or thumbnails are not yet cached
/// on disk, only while the Slippy pane is open.
pub(super) fn next_prewarm(
    shared: &Shared,
    tried: &HashSet<(String, u64)>,
) -> Option<(String, u64)> {
    if !shared.pane.load(Ordering::Acquire) {
        return None;
    }
    let candidates: Vec<(String, u64)> = {
        let state = shared.state.lock().unwrap();
        let mut tasks: Vec<_> = state.tasks.values().collect();
        tasks.sort_by(|a, b| (&b.updated_at, &b.ts).cmp(&(&a.updated_at, &a.ts)));
        tasks
            .into_iter()
            .take(PREWARM_LIMIT)
            .filter(|task| !tried.contains(&(task.ts.clone(), task.seq)))
            .map(|task| (task.ts.clone(), task.seq))
            .collect()
    };
    for (ts, seq) in candidates {
        let cached = {
            let state = shared.state.lock().unwrap();
            state.details.get(&ts).cloned()
        }
        .or_else(|| shared.cache.detail(&ts));
        let fresh = cached
            .as_ref()
            .is_some_and(|detail| detail.task.seq >= seq && shared.cache.has_all_thumbs(detail));
        if !fresh {
            return Some((ts, seq));
        }
    }
    None
}

pub(super) fn prewarm_one(
    shared: &Shared,
    client: &Client,
    ts: &str,
    commands: &Receiver<Command>,
    pending: &mut VecDeque<Command>,
) {
    let started = Instant::now();
    let cached = {
        let state = shared.state.lock().unwrap();
        current(&state, ts)
    }
    .or_else(|| {
        let detail = shared.cache.detail(ts)?;
        let fresh = shared
            .state
            .lock()
            .unwrap()
            .tasks
            .get(ts)
            .is_none_or(|task| detail.task.seq >= task.seq);
        fresh.then_some(detail)
    });
    let detail = match cached {
        Some(detail) => detail,
        None => match client.detail(ts) {
            Ok(detail) => {
                shared.cache.store_detail(&detail);
                shared.update(|state| remember(state, detail.clone()));
                detail
            }
            Err(Error::Auth(AuthError::Refresh)) => {
                report(shared, Error::Auth(AuthError::Refresh));
                return;
            }
            Err(_) => return,
        },
    };
    // Yield right away if the user clicked another task or opened a preview.
    while let Ok(command) = commands.try_recv() {
        enqueue(pending, command);
    }
    if pending
        .iter()
        .any(|command| !matches!(command, Command::Poll))
    {
        return;
    }
    thumbs(shared, client, &detail);
    tracing::info!(
        target: "hex::slippy",
        ts = %ts,
        ms = started.elapsed().as_millis() as u64,
        "Slippy prewarmed task"
    );
}

/// Loads the selected thread's image thumbnails not yet in memory: from
/// this Mac's cache, from an upload Hex just sent, or downloaded (and kept)
/// once. A transient failure leaves the image loading for the next detail;
/// one that won't change (not found, not an image) shows the file's name
/// instead.
pub(super) fn thumbs(shared: &Shared, client: &Client, detail: &Detail) {
    let is_image = |file: &&AttachmentMeta| file.mime_type.starts_with("image/");
    // The task's first message carries the files Hex uploaded, in order.
    let sent: Vec<&str> = detail
        .messages
        .iter()
        .find(|message| message.role == Role::User)
        .into_iter()
        .flat_map(|message| message.files.iter().filter(is_image))
        .map(|file| file.id.as_str())
        .collect();
    let wanted = detail
        .messages
        .iter()
        .flat_map(|message| &message.files)
        .filter(is_image)
        .map(|file| (detail.task.ts.clone(), file.id.clone()))
        .take(MAX_IMAGES);
    for key in wanted {
        if shared.cancelled.load(Ordering::Acquire) {
            return;
        }
        if shared
            .state
            .lock()
            .unwrap()
            .thumbs
            .entries
            .contains_key(&key)
        {
            continue;
        }
        if let Some(index) = sent.iter().position(|id| *id == key.1) {
            shared.cache.claim(&key.0, index, &key.1);
        }
        let started = Instant::now();
        if let Some(thumb) = shared.cache.thumb(&key.0, &key.1) {
            tracing::info!(
                target: "hex::slippy",
                ts = %key.0,
                file = %key.1,
                source = "disk",
                bytes = thumb.len(),
                ms = started.elapsed().as_millis() as u64,
                "Slippy thumbnail ready"
            );
            shared.update(|state| state.thumbs.insert(key, Some(thumb)));
            continue;
        }
        let thumb = match download(shared, client, &key) {
            Ok(Some(bytes)) => {
                let raw_bytes = bytes.len();
                let thumb = shared.cache.store(&key.0, &key.1, &bytes);
                tracing::info!(
                    target: "hex::slippy",
                    ts = %key.0,
                    file = %key.1,
                    source = "download",
                    raw_bytes,
                    thumb_bytes = thumb.len(),
                    ms = started.elapsed().as_millis() as u64,
                    "Slippy thumbnail ready"
                );
                Some(thumb)
            }
            Ok(None) => None,
            Err(()) => return,
        };
        shared.update(|state| state.thumbs.insert(key, thumb));
    }
}

/// Downloads the open preview's full-size image when this Mac has none.
pub(super) fn preview(shared: &Shared, client: &Client) {
    let Some((key, None)) = shared.state.lock().unwrap().preview.clone() else {
        return;
    };
    let Ok(Some(bytes)) = download(shared, client, &key) else {
        return;
    };
    let thumb = shared.cache.store(&key.0, &key.1, &bytes);
    let full = Arc::<[u8]>::from(bytes);
    shared.update(|state| {
        if state.preview.as_ref().is_some_and(|(open, _)| *open == key) {
            state.preview = Some((key.clone(), Some(full)));
        }
        if !state.thumbs.entries.contains_key(&key) {
            state.thumbs.insert(key, Some(thumb));
        }
    });
}

/// An attachment's bytes: `Ok(None)` when it won't load (not found, not an
/// image), `Err` for a failure worth trying again.
fn download(shared: &Shared, client: &Client, key: &FileKey) -> Result<Option<Vec<u8>>, ()> {
    let bytes = match client.file(&key.0, &key.1) {
        Ok((mime, bytes)) => (mime.starts_with("image/") && !bytes.is_empty()).then_some(bytes),
        Err(Error::Auth(AuthError::Refresh)) => {
            report(shared, Error::Auth(AuthError::Refresh));
            return Err(());
        }
        Err(Error::Rejected(status)) if status < 500 && status != 429 => None,
        Err(Error::Response) => None,
        Err(_) => return Err(()),
    };
    if bytes.is_none() {
        tracing::warn!(target: "hex::slippy", ts = %key.0, file = %key.1, "Slippy attachment unavailable");
    }
    Ok(bytes)
}
