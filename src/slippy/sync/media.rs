use std::collections::{HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use super::{
    Command, FileKey, MAX_IMAGES, PREWARM_LIMIT, Shared, current, enqueue, remember, report,
};
use crate::slippy::client::{Client, Detail, Error};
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
    pool: &mut Pool,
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
    thumbs(shared, pool, &detail);
    tracing::info!(
        target: "hex::slippy",
        ts = %ts,
        ms = started.elapsed().as_millis() as u64,
        "Slippy prewarmed task"
    );
}

#[derive(Default)]
struct Jobs {
    pending: VecDeque<FileKey>,
    active: HashSet<FileKey>,
    closed: bool,
}

/// Account-scoped. Join before the reader clears the disk cache on sign-out.
pub(super) struct Pool {
    shared: Arc<Shared>,
    jobs: Arc<(Mutex<Jobs>, Condvar)>,
    workers: Vec<JoinHandle<()>>,
}

impl Pool {
    pub(super) fn new(shared: &Arc<Shared>) -> Self {
        Self {
            shared: shared.clone(),
            jobs: Arc::default(),
            workers: Vec::new(),
        }
    }

    fn schedule(&mut self, keys: Vec<FileKey>, foreground: bool) {
        if keys.is_empty() {
            return;
        }
        let (lock, wake) = &*self.jobs;
        let mut jobs = lock.lock().unwrap();
        let state = self.shared.state.lock().unwrap();
        let mut fresh = VecDeque::new();
        for key in keys {
            if jobs.active.contains(&key)
                || state.thumbs.entries.contains_key(&key)
                || fresh.contains(&key)
            {
                continue;
            }
            if let Some(i) = jobs.pending.iter().position(|pending| *pending == key) {
                if !foreground {
                    continue;
                }
                jobs.pending.remove(i);
            }
            fresh.push_back(key);
        }
        drop(state);
        if foreground {
            fresh.append(&mut jobs.pending);
            jobs.pending = fresh;
        } else {
            jobs.pending.append(&mut fresh);
        }
        jobs.pending.truncate(MAX_IMAGES);
        while self.workers.len() < 4.min(jobs.pending.len() + jobs.active.len()) {
            let queue = self.jobs.clone();
            let shared = self.shared.clone();
            let Ok(worker) = thread::Builder::new()
                .name("hex-slippy-thumb".into())
                .spawn(move || {
                    let client = Client::reader(&shared);
                    let (lock, wake) = &*queue;
                    loop {
                        let mut jobs = wake
                            .wait_while(lock.lock().unwrap(), |j| !j.closed && j.pending.is_empty())
                            .unwrap();
                        if jobs.closed {
                            break;
                        }
                        let key = jobs.pending.pop_front().unwrap();
                        jobs.active.insert(key.clone());
                        drop(jobs);
                        if !super::should_stop(&shared) {
                            fetch_thumb(&shared, &client, &key);
                        }
                        lock.lock().unwrap().active.remove(&key);
                        wake.notify_all();
                    }
                })
            else {
                if self.workers.is_empty() {
                    jobs.pending.clear();
                }
                break;
            };
            self.workers.push(worker);
        }
        wake.notify_all();
    }

    #[cfg(test)]
    pub(super) fn drain(&self) {
        let (lock, wake) = &*self.jobs;
        drop(
            wake.wait_while(lock.lock().unwrap(), |j| {
                !j.pending.is_empty() || !j.active.is_empty()
            })
            .unwrap(),
        );
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let (lock, wake) = &*self.jobs;
        lock.lock().unwrap().closed = true;
        wake.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

pub(super) fn thumbs(shared: &Shared, pool: &mut Pool, detail: &Detail) {
    shared.cache.claim_uploads(detail);
    let ts = &detail.task.ts;
    let state = shared.state.lock().unwrap();
    let foreground = state.selection.as_ref() == Some(ts);
    let wanted: Vec<_> = detail
        .messages
        .iter()
        .rev()
        .flat_map(|message| &message.files)
        .filter(|file| file.mime_type.starts_with("image/"))
        .take(MAX_IMAGES)
        .map(|file| (ts.clone(), file.id.clone()))
        .filter(|key| !state.thumbs.entries.contains_key(key))
        .collect();
    drop(state);
    let mut ready = Vec::new();
    let mut missing = Vec::new();
    for key in wanted {
        if let Some(thumb) = shared.cache.thumb(ts, &key.1) {
            ready.push((key, thumb));
        } else {
            missing.push(key);
        }
    }
    if !ready.is_empty() {
        shared.update(|state| {
            for (key, thumb) in ready {
                state.thumbs.insert(key, Some(thumb));
            }
        });
    }
    pool.schedule(missing, foreground);
}

fn fetch_thumb(shared: &Shared, client: &Client, key: &FileKey) {
    let started = Instant::now();
    // An upload or a preview can finish while the key waits in the queue.
    let thumb = if let Some(thumb) = shared.cache.thumb(&key.0, &key.1) {
        Some(thumb)
    } else {
        match download(shared, client, key) {
            Ok(Some(bytes)) => {
                let thumb = shared.cache.store(&key.0, &key.1, &bytes);
                tracing::info!(
                    target: "hex::slippy",
                    raw_bytes = bytes.len(),
                    thumb_bytes = thumb.len(),
                    ms = started.elapsed().as_millis() as u64,
                    "Slippy thumbnail ready"
                );
                Some(thumb)
            }
            Ok(None) => None,
            Err(()) => return,
        }
    };
    shared.update(|state| state.thumbs.insert(key.clone(), thumb));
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
        tracing::warn!(target: "hex::slippy", "Slippy attachment unavailable");
    }
    Ok(bytes)
}
