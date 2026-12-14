//! Slippy's attachments on this Mac, so a thread opens without downloading
//! its images again: each attachment's full bytes (`.img`) and a small
//! thumbnail (`.thumb`), in an owner-only folder beside the notification
//! cursor. Attachments never change once stored, so nothing here expires;
//! the least recently used go once the folder passes [`CAP`]. An upload Hex
//! just sent waits as `.sent` until its thread names the file's id. The
//! worker deletes the folder when it stops: sign-out, the lab off, or
//! another account. Visual captures and their thread details only live in RAM.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use super::client::{Attachment, Detail, FILE_BYTES, Message, Role, Task, valid_file_id, valid_ts};
use super::sync::FileKey;

/// The folder's largest total size before the least recently used go.
pub(super) const CAP: u64 = 50 * 1024 * 1024;
const KINDS: [&str; 4] = ["img", "thumb", "sent", "detail"];

// Prepared visual uploads are reconciled by (task, message, index) in
// memory. Even an evicted preview must stay off disk when downloaded again.
#[derive(Default)]
struct Volatile {
    uploads: VecDeque<Upload>,
    files: HashSet<FileKey>,
}

struct Upload {
    task: String,
    seq: u64,
    message: Option<String>,
    text: String,
    previews: Vec<Preview>,
}

struct Preview {
    name: &'static str,
    file: Option<String>,
    bytes: Arc<[u8]>,
    thumb: Arc<[u8]>,
}

fn images(message: &Message) -> impl Iterator<Item = &super::AttachmentMeta> {
    message
        .files
        .iter()
        .filter(|f| f.mime_type.starts_with("image/"))
}

impl Volatile {
    fn get(&self, ts: &str, id: &str) -> Option<&Preview> {
        self.uploads
            .iter()
            .rev()
            .filter(|u| u.task == ts)
            .flat_map(|u| &u.previews)
            .find(|p| p.file.as_deref() == Some(id))
    }

    fn bind(&mut self, detail: &Detail) {
        let task = &detail.task;
        if !self
            .uploads
            .iter()
            .any(|u| u.task == task.ts && u.previews.iter().any(|p| p.file.is_none()))
        {
            return;
        }
        let mut claimed: HashSet<_> = self
            .uploads
            .iter()
            .filter(|u| u.task == task.ts)
            .filter_map(|u| u.message.clone())
            .collect();
        // Reserve exact message IDs first, then reconcile whole uploads in
        // reverse order. A stale detail (including an optimistic seed) cannot
        // steal the preview of a later write with the same filenames.
        for upload in self.uploads.iter_mut().rev().filter(|u| u.task == task.ts) {
            if upload.previews.iter().all(|p| p.file.is_some()) {
                continue;
            }
            let mut users = detail
                .messages
                .iter()
                .rev()
                .filter(|m| m.role == Role::User);
            let message = if let Some(ts) = &upload.message {
                users.find(|m| m.ts == *ts)
            } else if task.seq >= upload.seq {
                // The privacy set also contains unclaimed files observed by
                // a concurrent poll before the POST was acknowledged.
                let mut candidates =
                    users.filter(|m| !claimed.contains(&m.ts) && images(m).next().is_some());
                candidates
                    .clone()
                    .find(|m| m.text.trim() == upload.text)
                    .or_else(|| {
                        candidates.find(|m| {
                            images(m)
                                .map(|f| f.name.as_str())
                                .eq(upload.previews.iter().map(|p| p.name))
                        })
                    })
            } else {
                None
            };
            if let Some(message) = message {
                claimed.insert(message.ts.clone());
                upload.message = Some(message.ts.clone());
                for (preview, file) in upload.previews.iter_mut().zip(images(message)) {
                    preview.file = Some(file.id.clone());
                    self.files.insert((task.ts.clone(), file.id.clone()));
                }
            }
        }
    }
}

pub(super) struct DiskCache {
    volatile: Mutex<Volatile>,
    dir: PathBuf,
    cap: u64,
}

impl DiskCache {
    pub(super) fn new(dir: PathBuf) -> Self {
        Self::with_cap(dir, CAP)
    }

    pub(super) fn with_cap(dir: PathBuf, cap: u64) -> Self {
        Self {
            dir,
            cap,
            volatile: Mutex::default(),
        }
    }

    /// The attachment's thumbnail, made again from its full bytes when only
    /// those are here.
    pub(super) fn thumb(&self, ts: &str, file_id: &str) -> Option<Arc<[u8]>> {
        if let Some(preview) = self.volatile.lock().unwrap().get(ts, file_id) {
            return Some(preview.thumb.clone());
        }
        let thumb = self.path(ts, file_id, "thumb")?;
        if let Some(bytes) = read(&thumb) {
            return Some(bytes.into());
        }
        let full = read(&self.path(ts, file_id, "img")?)?;
        Some(match super::image::thumbnail(&full) {
            Some(small) => {
                if self.ensure() {
                    let _ = crate::durable::write_private_cached(&thumb, &small);
                }
                small.into()
            }
            None => full.into(),
        })
    }

    /// The attachment's full bytes, for the preview.
    pub(super) fn full(&self, ts: &str, file_id: &str) -> Option<Arc<[u8]>> {
        let preview = self
            .volatile
            .lock()
            .unwrap()
            .get(ts, file_id)
            .map(|p| p.bytes.clone());
        preview.or_else(|| read(&self.path(ts, file_id, "img")?).map(Arc::from))
    }

    /// Keeps a downloaded attachment and returns its thumbnail: `full`
    /// itself when ImageIO can't make one. Without a folder it only
    /// returns the thumbnail.
    pub(super) fn store(&self, ts: &str, file_id: &str, full: &[u8]) -> Arc<[u8]> {
        let thumb = super::image::thumbnail(full);
        if self
            .volatile
            .lock()
            .unwrap()
            .files
            .contains(&(ts.to_owned(), file_id.to_owned()))
        {
            return thumb.unwrap_or_else(|| full.to_vec()).into();
        }
        if let (Some(img), Some(thumb_path)) = (
            self.path(ts, file_id, "img"),
            self.path(ts, file_id, "thumb"),
        ) && self.ensure()
        {
            let _ = crate::durable::write_private_cached(&img, full);
            if let Some(thumb) = &thumb {
                let _ = crate::durable::write_private_cached(&thumb_path, thumb);
            }
            self.prune();
        }
        thumb.unwrap_or_else(|| full.to_vec()).into()
    }

    pub(super) fn stage_visual(
        &self,
        task: &Task,
        message: Option<&str>,
        text: &str,
        files: &[Attachment],
    ) {
        // Do the ImageIO work once, outside the lock and off the reader thread.
        let previews: Vec<_> = files
            .iter()
            .filter(|f| f.mime_type.starts_with("image/"))
            .map(|f| {
                let bytes: Arc<[u8]> = f.raw.as_slice().into();
                let thumb = super::image::thumbnail(&bytes)
                    .map(Arc::from)
                    .unwrap_or_else(|| bytes.clone());
                Preview {
                    name: f.name,
                    file: None,
                    bytes,
                    thumb,
                }
            })
            .collect();
        if previews.is_empty() {
            return;
        }
        let mut state = self.volatile.lock().unwrap();
        state.uploads.push_back(Upload {
            task: task.ts.clone(),
            seq: task.seq,
            message: message.map(str::to_owned),
            text: text.trim().to_owned(),
            previews,
        });
        while state
            .uploads
            .iter()
            .map(|u| u.previews.len())
            .sum::<usize>()
            > 64
            || state
                .uploads
                .iter()
                .flat_map(|u| &u.previews)
                .map(|p| p.bytes.len())
                .sum::<usize>()
                > 8 << 20
        {
            state.uploads.pop_front();
        }
    }

    /// Keeps the `index`th image Hex uploaded with task `ts` until its
    /// thread names the file's id ([`claim`](Self::claim)).
    pub(super) fn stage(&self, ts: &str, message_ts: &str, index: usize, full: &[u8]) {
        if let Some(path) = self.sent(ts, message_ts, index)
            && self.ensure()
        {
            let _ = crate::durable::write_private_cached(&path, full);
            self.prune();
        }
    }

    /// Files a staged upload under the id its thread gave it. Whether one
    /// was waiting.
    pub(super) fn claim(&self, ts: &str, message_ts: &str, index: usize, file_id: &str) -> bool {
        match (
            self.sent(ts, message_ts, index),
            self.path(ts, file_id, "img"),
        ) {
            (Some(from), Some(to)) => fs::rename(from, to).is_ok(),
            _ => false,
        }
    }

    /// A thread's last cached detail JSON, so switching to it after a restart
    /// shows its messages and cached thumbnails before any network call.
    pub(super) fn detail(&self, ts: &str) -> Option<Detail> {
        let bytes = read(&self.detail_path(ts)?)?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Saves `detail` beside its attachments.
    pub(super) fn store_detail(&self, detail: &Detail) {
        if self.claim_uploads(detail) {
            return;
        }
        let Some(path) = self.detail_path(&detail.task.ts) else {
            return;
        };
        let Ok(bytes) = serde_json::to_vec(detail) else {
            return;
        };
        if self.ensure() {
            let _ = crate::durable::write_private_cached(&path, &bytes);
            self.prune();
        }
    }

    /// A reply's image zero belongs to that message alone. The original
    /// task message retains its legacy staging path across upgrades.
    pub(super) fn claim_uploads(&self, detail: &Detail) -> bool {
        let ts = &detail.task.ts;
        let mut state = self.volatile.lock().unwrap();
        state.bind(detail);
        let mut private = false;
        let mut regular = Vec::new();
        for message in &detail.messages {
            let visual = super::visual_pack::is_context(&message.text)
                || (message.role == Role::User
                    && images(message).any(|f| {
                        super::VISUAL_WEBP_NAMES.contains(&f.name.as_str())
                            || super::VISUAL_PNG_NAMES.contains(&f.name.as_str())
                    }));
            private |= visual;
            for (index, file) in images(message).enumerate() {
                let key = (ts.clone(), file.id.clone());
                if visual || state.files.contains(&key) {
                    state.files.insert(key);
                    private = true;
                } else if message.role == Role::User {
                    regular.push((&message.ts, index, &file.id));
                }
            }
        }
        drop(state);
        for (message, index, file) in regular {
            self.claim(ts, message, index, file);
        }
        private
    }

    /// Loads thumbnails already present on disk. Never touches the network.
    pub(super) fn local_thumbs(&self, detail: &Detail) -> Vec<(FileKey, Arc<[u8]>)> {
        self.claim_uploads(detail);
        let is_image = |file: &&super::AttachmentMeta| file.mime_type.starts_with("image/");
        let mut found = Vec::new();
        for file in detail
            .messages
            .iter()
            .flat_map(|message| &message.files)
            .filter(is_image)
        {
            if let Some(thumb) = self.thumb(&detail.task.ts, &file.id) {
                found.push(((detail.task.ts.clone(), file.id.clone()), thumb));
            }
        }
        found
    }

    /// Whether every image attachment in `detail` already has a thumbnail on disk.
    pub(super) fn has_all_thumbs(&self, detail: &Detail) -> bool {
        detail
            .messages
            .iter()
            .flat_map(|message| &message.files)
            .filter(|file| file.mime_type.starts_with("image/"))
            .all(|file| {
                self.volatile
                    .lock()
                    .unwrap()
                    .get(&detail.task.ts, &file.id)
                    .is_some()
                    || self
                        .path(&detail.task.ts, &file.id, "thumb")
                        .is_some_and(|path| path.is_file())
                    || self
                        .path(&detail.task.ts, &file.id, "img")
                        .is_some_and(|path| path.is_file())
            })
    }

    pub(super) fn clear(&self) {
        *self.volatile.lock().unwrap() = Volatile::default();
        let _ = fs::remove_dir_all(&self.dir);
    }

    fn detail_path(&self, ts: &str) -> Option<PathBuf> {
        valid_ts(ts).then(|| self.dir.join(format!("{}.detail", ts.replace('.', "_"))))
    }

    fn path(&self, ts: &str, file_id: &str, kind: &str) -> Option<PathBuf> {
        (valid_ts(ts) && valid_file_id(file_id)).then(|| {
            self.dir
                .join(format!("{}-{file_id}.{kind}", ts.replace('.', "_")))
        })
    }

    fn sent(&self, ts: &str, message_ts: &str, index: usize) -> Option<PathBuf> {
        if !valid_ts(ts) || !valid_ts(message_ts) {
            return None;
        }
        let mut stem = ts.replace('.', "_");
        if message_ts != ts {
            stem.push('-');
            stem.push_str(&message_ts.replace('.', "_"));
        }
        Some(self.dir.join(format!("{stem}-{index}.sent")))
    }

    fn ensure(&self) -> bool {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .is_ok()
            && fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700)).is_ok()
    }

    /// Removes the least recently used attachments, each with its
    /// thumbnail, until the folder fits [`CAP`].
    fn prune(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut groups: HashMap<String, (u64, SystemTime, Vec<PathBuf>)> = HashMap::new();
        let mut total = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some((stem, kind)) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.rsplit_once('.'))
            else {
                continue;
            };
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !KINDS.contains(&kind) || !metadata.is_file() {
                continue;
            }
            let used = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let group =
                groups
                    .entry(stem.to_owned())
                    .or_insert((0, SystemTime::UNIX_EPOCH, Vec::new()));
            group.0 += metadata.len();
            group.1 = group.1.max(used);
            total += metadata.len();
            group.2.push(path);
        }
        if total <= self.cap {
            return;
        }
        let mut groups: Vec<_> = groups.into_values().collect();
        groups.sort_by_key(|(_, used, _)| *used);
        for (size, _, paths) in groups {
            if total <= self.cap {
                break;
            }
            for path in paths {
                let _ = fs::remove_file(path);
            }
            total = total.saturating_sub(size);
        }
    }
}

/// A cached file's bytes, at most [`FILE_BYTES`], marking it used now.
fn read(path: &Path) -> Option<Vec<u8>> {
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    (&file).take(FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.is_empty() || bytes.len() as u64 > FILE_BYTES {
        return None;
    }
    let _ = file.set_modified(SystemTime::now());
    Some(bytes)
}
