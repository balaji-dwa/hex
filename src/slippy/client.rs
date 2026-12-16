use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::team_auth::{AuthError, Client as AuthClient};

const TASKS: &str = "/api/hex/tasks";
const JSON_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const FILE_BYTES: u64 = 12 * 1024 * 1024;
pub(super) const MAX_TEXT_UTF16: usize = 12_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Dictation,
    Screenshot,
    Annotate,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Running,
    Waiting,
    Done,
    Failed,
}

impl Status {
    pub(crate) fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    pub(crate) fn working(self) -> bool {
        !matches!(self, Self::Done | Self::Failed)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Waiting => "Waiting",
            Self::Done => "Done",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveTaskStatusItem {
    pub task_id: String,
    pub label: String,
    #[serde(default)]
    pub phase: Option<String>,
    pub status: String,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub ts: String,
    pub origin: Origin,
    pub title: String,
    pub status: Status,
    pub seq: u64,
    #[serde(default)]
    pub change_seq: u64,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub meta_version: u64,
    #[serde(default)]
    pub latest_assistant_seq: Option<u64>,
    #[serde(default)]
    pub attention_seq: Option<u64>,
    #[serde(default)]
    pub title_source: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, rename = "activeTasks")]
    pub active_tasks: Vec<ActiveTaskStatusItem>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentMeta {
    pub id: String,
    pub name: String,
    pub mime_type: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Message {
    #[serde(default)]
    pub seq: Option<u64>,
    pub ts: String,
    pub role: Role,
    pub text: String,
    pub files: Vec<AttachmentMeta>,
}

#[derive(Clone)]
pub(crate) struct Attachment {
    pub name: &'static str,
    pub mime_type: &'static str,
    pub raw: Vec<u8>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Create<'a> {
    idempotency_key: &'a str,
    origin: Origin,
    text: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Reply<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<Origin>,
    idempotency_key: &'a str,
    text: &'a str,
}

#[derive(Deserialize)]
pub(super) struct Created {
    #[serde(default, rename = "messageSeq")]
    pub message_seq: Option<u64>,
    #[serde(default, rename = "messageTs")]
    pub message_ts: Option<String>,
    pub task: Task,
    #[cfg(test)]
    pub deduplicated: bool,
    #[serde(skip)]
    pub payload_bytes: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThreadPage {
    pub threads_version: u32,
    pub cursor: u64,
    pub has_more: bool,
    pub through: u64,
    pub tasks: Vec<Task>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Patch {
    Title(String),
    Archived(bool),
}

#[derive(Deserialize)]
pub(super) struct Listed {
    pub cursor: u64,
    pub tasks: Vec<Task>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Detail {
    pub task: Task,
    pub messages: Vec<Message>,
    #[serde(default, rename = "activeTasks")]
    pub active_tasks: Vec<ActiveTaskStatusItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Replied {
    pub task: Task,
    #[serde(default, rename = "messageSeq")]
    pub message_seq: Option<u64>,
    pub message_ts: String,
    #[cfg(test)]
    pub deduplicated: bool,
    #[serde(skip)]
    pub payload_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Error {
    Auth(AuthError),
    Text,
    Image,
    Response,
    Unavailable,
    Rejected(u16),
}

impl Error {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Auth(AuthError::Refresh) => AuthError::Refresh.message(),
            Self::Text => "Enter between 1 and 12,000 characters.",
            Self::Image => "Couldn't prepare the image for Slippy.",
            Self::Rejected(404) => "Slippy task not found.",
            Self::Rejected(429) => "Too many open Slippy tasks.",
            _ => "Couldn't reach Slippy. Try again.",
        }
    }
}

impl From<AuthError> for Error {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

pub(super) struct Client<'a> {
    pub auth: &'a AuthClient,
    pub member: &'a str,
    pub cancel: &'a AtomicBool,
    pub dispatch_cancel: Option<&'a AtomicBool>,
    pub tasks_mode: bool,
}

impl<'a> Client<'a> {
    pub(super) fn reader(shared: &'a super::sync::Shared) -> Self {
        Self {
            auth: &shared.auth,
            member: &shared.member,
            cancel: &shared.cancelled,
            dispatch_cancel: None,
            tasks_mode: shared.tasks_mode,
        }
    }

    fn mode_path(&self, path: &str) -> String {
        if !self.tasks_mode {
            return path.to_owned();
        }
        let sep = if path.contains('?') { '&' } else { '?' };
        format!("{path}{sep}mode=tasks")
    }
    pub(super) fn create(
        &self,
        origin: Origin,
        text: &str,
        files: &[Attachment],
    ) -> Result<Created, Error> {
        self.create_keyed(origin, text, files, &idempotency_key()?)
    }

    pub(super) fn create_keyed(
        &self,
        origin: Origin,
        text: &str,
        files: &[Attachment],
        key: &str,
    ) -> Result<Created, Error> {
        self.create_at(TASKS, origin, text, files, key)
    }

    pub(super) fn create_thread(
        &self,
        origin: Origin,
        text: &str,
        files: &[Attachment],
        key: &str,
    ) -> Result<Created, Error> {
        let created = self.create_at("/api/hex/tasks/threads", origin, text, files, key)?;
        if !thread_ts(&created.task.ts) || created.task.ts == super::sync::DEFAULT_TS {
            return Err(Error::Response);
        }
        Ok(created)
    }

    pub(super) fn list_threads(
        &self,
        since: u64,
        through: Option<u64>,
    ) -> Result<ThreadPage, Error> {
        let mut path = format!("{TASKS}/threads?since={since}&limit=100");
        if let Some(end) = through {
            path.push_str(&format!("&through={end}"));
        }
        let page: ThreadPage = self.request(&path, None)?;
        if page.threads_version != 1
            || page.cursor < since
            || page.cursor > page.through
            || (page.has_more && page.cursor == since)
            || through.is_some_and(|end| end != page.through)
            || page.tasks.iter().any(|t| !thread_ts(&t.ts))
        {
            return Err(Error::Response);
        }
        Ok(page)
    }

    pub(super) fn patch_thread(
        &self,
        ts: &str,
        version: u64,
        patch: &Patch,
    ) -> Result<Task, Error> {
        #[derive(Serialize)]
        struct Body<'a> {
            #[serde(rename = "ifMetaVersion")]
            version: u64,
            #[serde(flatten)]
            patch: &'a Patch,
        }
        #[derive(Deserialize)]
        struct Updated {
            task: Task,
        }
        let bytes = serde_json::to_vec(&Body { version, patch }).map_err(|_| Error::Response)?;
        let mut response = self.auth.patch_authorized(
            self.member,
            &self.mode_path(&task_path(ts)?),
            &bytes,
            self.cancel,
        )?;
        if !response.status().is_success() {
            return Err(Error::Rejected(response.status().as_u16()));
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(JSON_BYTES)
            .read_to_vec()
            .map_err(|_| Error::Response)?;
        let updated: Updated = serde_json::from_slice(&bytes).map_err(|_| Error::Response)?;
        if updated.task.ts != ts {
            return Err(Error::Response);
        }
        Ok(updated.task)
    }

    fn create_at(
        &self,
        path: &str,
        origin: Origin,
        text: &str,
        files: &[Attachment],
        key: &str,
    ) -> Result<Created, Error> {
        validate_key(key)?;
        let text = request_text(text)?;
        let (mut created, payload_bytes): (Created, u64) = if files.is_empty() {
            let body = Create {
                idempotency_key: key,
                origin,
                text,
            };
            self.post_measured(path, &body)?
        } else {
            self.post_multipart(path, key, Some(origin), text, files)?
        };
        created.payload_bytes = payload_bytes;
        Ok(created)
    }

    pub(super) fn list(&self, since: u64, limit: u8) -> Result<Listed, Error> {
        self.request(&format!("{TASKS}?since={since}&limit={limit}"), None)
    }

    pub(super) fn detail(&self, ts: &str) -> Result<Detail, Error> {
        let detail: Detail = self.request(&task_path(ts)?, None)?;
        if detail.task.ts != ts {
            return Err(Error::Response);
        }
        Ok(detail)
    }

    pub(super) fn reply(
        &self,
        ts: &str,
        text: &str,
        files: &[Attachment],
    ) -> Result<Replied, Error> {
        self.reply_keyed(ts, text, files, &idempotency_key()?, None)
    }

    pub(super) fn reply_keyed(
        &self,
        ts: &str,
        text: &str,
        files: &[Attachment],
        key: &str,
        origin: Option<Origin>,
    ) -> Result<Replied, Error> {
        validate_key(key)?;
        let text = request_text(text)?;
        let path = format!("{}/messages", task_path(ts)?);
        let (mut replied, payload_bytes): (Replied, u64) = if files.is_empty() {
            let body = Reply {
                origin,
                idempotency_key: key,
                text,
            };
            self.post_measured(&path, &body)?
        } else {
            self.post_multipart(&path, key, origin, text, files)?
        };
        if replied.task.ts != ts {
            return Err(Error::Response);
        }
        replied.payload_bytes = payload_bytes;
        Ok(replied)
    }

    /// An attachment's bytes and their `Content-Type`, at most
    /// [`FILE_BYTES`].
    pub(super) fn file(&self, ts: &str, file_id: &str) -> Result<(String, Vec<u8>), Error> {
        if !valid_file_id(file_id) {
            return Err(Error::Rejected(404));
        }
        let path = format!("{}/files/{file_id}", task_path(ts)?);
        self.fetch(&path, None, FILE_BYTES)
    }

    fn post_measured<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<(T, u64), Error> {
        let body = serde_json::to_vec(body).map_err(|_| Error::Response)?;
        let len = body.len() as u64;
        self.request(path, Some(("application/json", &body)))
            .map(|parsed| (parsed, len))
    }

    fn post_multipart<T: DeserializeOwned>(
        &self,
        path: &str,
        idempotency_key: &str,
        origin: Option<Origin>,
        text: &str,
        files: &[Attachment],
    ) -> Result<(T, u64), Error> {
        // A valid key can be 128 bytes. Keep the multipart delimiter
        // below 70 bytes and stable across retries, even for short keys.
        use sha2::{Digest, Sha256};
        let boundary = format!(
            "hex-{}",
            hex_bytes(&Sha256::digest(idempotency_key.as_bytes()))
        );
        let body = build_multipart(&boundary, idempotency_key, origin, text, files);
        let len = body.len() as u64;
        let content_type = format!("multipart/form-data; boundary={boundary}");
        self.request(path, Some((&content_type, &body)))
            .map(|parsed| (parsed, len))
    }

    fn request<T: DeserializeOwned>(
        &self,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<T, Error> {
        let (_, bytes) = self.fetch(path, body, JSON_BYTES)?;
        serde_json::from_slice(&bytes).map_err(|_| Error::Response)
    }

    fn fetch(
        &self,
        path: &str,
        body: Option<(&str, &[u8])>,
        limit: u64,
    ) -> Result<(String, Vec<u8>), Error> {
        let path = self.mode_path(path);
        let mut response = self.auth.send_authorized_with_content_type(
            self.member,
            &path,
            body,
            self.cancel,
            self.dispatch_cancel,
        )?;
        if !response.status().is_success() {
            return Err(Error::Rejected(response.status().as_u16()));
        }
        let mime = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|_| Error::Response)?;
        Ok((mime, bytes))
    }
}

fn thread_ts(ts: &str) -> bool {
    ts.len() == 17 && ts.starts_with("99") && valid_ts(ts)
}

pub(crate) fn valid_ts(ts: &str) -> bool {
    ts.split_once('.').is_some_and(|(seconds, micros)| {
        (10..=12).contains(&seconds.len())
            && micros.len() == 6
            && seconds
                .bytes()
                .chain(micros.bytes())
                .all(|byte| byte.is_ascii_digit())
    })
}

pub(super) fn valid_file_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn task_path(ts: &str) -> Result<String, Error> {
    valid_ts(ts)
        .then(|| format!("{TASKS}/{ts}"))
        .ok_or(Error::Rejected(404))
}

fn request_text(text: &str) -> Result<&str, Error> {
    let text = text.trim();
    if text.is_empty() || text.encode_utf16().count() > MAX_TEXT_UTF16 {
        return Err(Error::Text);
    }
    Ok(text)
}

fn validate_key(key: &str) -> Result<(), Error> {
    if valid_file_id(key) && key.as_bytes()[0].is_ascii_alphanumeric() {
        Ok(())
    } else {
        Err(Error::Rejected(400))
    }
}

pub(crate) fn idempotency_key() -> Result<String, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
    Ok(hex_bytes(&bytes))
}

fn hex_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut key = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(key, "{byte:02x}").unwrap();
    }
    key
}

fn build_multipart(
    boundary: &str,
    idempotency_key: &str,
    origin: Option<Origin>,
    text: &str,
    files: &[Attachment],
) -> Vec<u8> {
    let raw_total: usize = files.iter().map(|f| f.raw.len() + 192).sum();
    let mut out = Vec::with_capacity(256 + text.len() + raw_total);
    let push_field = |buf: &mut Vec<u8>, name: &str, value: &str| {
        buf.extend_from_slice(b"--");
        buf.extend_from_slice(boundary.as_bytes());
        buf.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        buf.extend_from_slice(name.as_bytes());
        buf.extend_from_slice(b"\"\r\n\r\n");
        buf.extend_from_slice(value.as_bytes());
        buf.extend_from_slice(b"\r\n");
    };
    push_field(&mut out, "idempotencyKey", idempotency_key);
    if let Some(origin) = origin {
        let origin_str = match origin {
            Origin::Dictation => "dictation",
            Origin::Screenshot => "screenshot",
            Origin::Annotate => "annotate",
        };
        push_field(&mut out, "origin", origin_str);
    }
    push_field(&mut out, "text", text);
    for file in files {
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"file\"; filename=\"");
        out.extend_from_slice(file.name.as_bytes());
        out.extend_from_slice(b"\"\r\nContent-Type: ");
        out.extend_from_slice(file.mime_type.as_bytes());
        out.extend_from_slice(b"\r\n\r\n");
        out.extend_from_slice(&file.raw);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_and_detail_deserialize_without_and_with_active_tasks() {
        let legacy_task: Task = serde_json::from_str(
            r#"{
                "ts": "1796000001.000001",
                "origin": "dictation",
                "title": "Legacy",
                "status": "done",
                "seq": 2,
                "createdAt": 1000,
                "updatedAt": 2000
            }"#,
        )
        .unwrap();
        assert!(legacy_task.active_tasks.is_empty());

        let with_tasks: Detail = serde_json::from_str(
            r#"{
                "task": {
                    "ts": "1796000001.000001",
                    "origin": "dictation",
                    "title": "Main",
                    "status": "done",
                    "seq": 3,
                    "createdAt": 1000,
                    "updatedAt": 2500,
                    "activeTasks": [
                        {
                            "taskId": "bg-1",
                            "label": "Build deal memo",
                            "phase": "Researching comps",
                            "status": "running",
                            "updatedAt": 2500
                        }
                    ]
                },
                "messages": [],
                "activeTasks": [
                    {
                        "taskId": "bg-1",
                        "label": "Build deal memo",
                        "phase": "Researching comps",
                        "status": "running",
                        "updatedAt": 2500
                    },
                    {
                        "taskId": "bg-2",
                        "label": "Refresh CRM contacts",
                        "status": "queued"
                    }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(with_tasks.task.active_tasks.len(), 1);
        assert_eq!(with_tasks.active_tasks.len(), 2);
        assert_eq!(
            with_tasks.active_tasks[0],
            ActiveTaskStatusItem {
                task_id: "bg-1".into(),
                label: "Build deal memo".into(),
                phase: Some("Researching comps".into()),
                status: "running".into(),
                updated_at: 2500,
            }
        );
        assert_eq!(
            with_tasks.active_tasks[1],
            ActiveTaskStatusItem {
                task_id: "bg-2".into(),
                label: "Refresh CRM contacts".into(),
                phase: None,
                status: "queued".into(),
                updated_at: 0,
            }
        );
    }
}
