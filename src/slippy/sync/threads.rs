//! Conversation directory. Titles are reloaded on launch. Only watermarks
//! and the last server selection belong in the private progress file.
use super::*;
use crate::slippy::client::Patch;
use serde::{Deserialize, Serialize};

pub(crate) const DEFAULT_TS: &str = "9900000000.000001";

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Target {
    #[default]
    Default,
    Local(String),
    Existing(String),
}

impl Target {
    pub(crate) fn server(ts: &str) -> Self {
        if ts == DEFAULT_TS {
            Self::Default
        } else {
            Self::Existing(ts.to_owned())
        }
    }
    pub(crate) fn destination(&self) -> SubmitDestination {
        match self {
            Self::Default => SubmitDestination::Primary,
            Self::Local(id) => SubmitDestination::NewDraft(id.clone()),
            Self::Existing(ts) => SubmitDestination::Explicit(ts.clone()),
        }
    }
}

#[derive(Default, Serialize, Deserialize, Clone)]
pub(super) struct Progress {
    change_seq: u64,
    read_through: HashMap<String, u64>,
    last_notified: HashMap<String, u64>,
    selected: Option<String>,
}

impl State {
    pub(super) fn switch(&mut self, target: Target, selection: Option<String>) {
        if self.target == target && self.selection == selection {
            return;
        }
        self.stop_stream();
        self.selection_generation = self.selection_generation.wrapping_add(1);
        self.target = target;
        self.detail = selection
            .as_ref()
            .and_then(|ts| self.details.get(ts))
            .cloned()
            .map(Ok);
        if self.threads_capable && selection.is_some() {
            self.progress.selected = selection.clone();
        }
        self.selection = selection;
        self.preview = None;
    }

    pub(super) fn stop_stream(&mut self) {
        if let Some(flag) = self.stream_cancel.take() {
            flag.store(true, Ordering::Release);
        }
        self.live_stream = None;
    }

    pub(super) fn promote(&mut self, id: &str, ts: &str) {
        if matches!(&self.target,Target::Local(current) if current==id) {
            self.switch(Target::server(ts), Some(ts.into()));
        }
    }
    pub(super) fn reconcile_selection(&mut self) {
        if matches!(self.target, Target::Local(_)) {
            return;
        }
        self.select_fallback();
    }

    fn select_fallback(&mut self) {
        let preferred = self.selection.as_ref().or(self.progress.selected.as_ref());
        let selected = preferred
            .and_then(|ts| self.tasks.get(ts))
            .filter(|t| !t.archived)
            .or_else(|| self.tasks.get(DEFAULT_TS))
            .or_else(|| {
                self.tasks
                    .values()
                    .filter(|task| !task.archived)
                    .max_by_key(|task| task.updated_at)
            });
        let ts = selected.map(|task| task.ts.clone());
        self.switch(ts.as_deref().map(Target::server).unwrap_or_default(), ts);
    }
}

impl Handle {
    pub(crate) fn new_draft(&self, id: String) {
        self.shared.update(|s| {
            if s.threads_capable {
                s.switch(Target::Local(id), None)
            }
        });
        let _ = self.send(Command::Select);
    }

    pub(crate) fn discard_draft(&self, id: &str) {
        let mut changed = false;
        self.shared.update(|s| {
            if matches!(&s.target, Target::Local(current) if current == id) {
                s.select_fallback();
                changed = true;
            }
        });
        if changed {
            let _ = self.send(Command::Select);
        }
    }

    pub(crate) fn mark_read(&self, ts: &str, generation: u64, rendered_seq: u64) {
        self.shared.update(|s| {
            if s.selection_generation == generation
                && s.selection.as_deref() == Some(ts)
                && let Some(task) = s.tasks.get(ts)
                && task.seq <= rendered_seq
            {
                s.unread.remove(ts);
                s.progress.read_through.insert(ts.into(), attention(task));
            }
        });
        let _ = self.send(Command::Persist);
    }

    pub(crate) fn patch_thread(&self, task: &Task, patch: Patch) {
        if self.shared.state.lock().unwrap().threads_capable
            && !(task.ts == DEFAULT_TS && matches!(patch, Patch::Archived(true)))
        {
            let _ = self.send(Command::Patch(task.ts.clone(), task.meta_version, patch));
        }
    }
}

pub(super) fn path(v1: &Path) -> std::path::PathBuf {
    v1.with_extension("threads-v2.json")
}

pub(super) fn persist(shared: &Shared, v1: &Path) {
    let s = shared.state.lock().unwrap();
    if !s.threads_capable {
        return;
    }
    let progress = s.progress.clone();
    drop(s);
    if let Ok(bytes) = serde_json::to_vec(&progress)
        && crate::durable::write_private_cached(&path(v1), &bytes).is_err()
    {
        tracing::warn!(target:"hex::slippy","Could not save thread progress");
    }
}

fn attention(task: &Task) -> u64 {
    task.attention_seq
        .or(task.latest_assistant_seq)
        .unwrap_or_default()
}

pub(super) fn sync(shared: &Shared, client: &Client, v1: &Path) -> Result<bool, Error> {
    let (initial, mut cursor) = {
        let s = shared.state.lock().unwrap();
        (!s.threads_capable, s.progress.change_seq)
    };
    let saved: Option<Progress> = if initial {
        std::fs::read(path(v1))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
    } else {
        None
    };
    let mut through = None;
    let mut tasks = Vec::new();
    loop {
        let page = match client.list_threads(cursor, through) {
            Err(Error::Rejected(404)) if initial && saved.is_none() && through.is_none() => {
                return Ok(false);
            }
            other => other?,
        };
        tasks.extend(page.tasks);
        cursor = page.cursor;
        if !page.has_more {
            break;
        }
        through = Some(page.through);
    }
    let mut notify = Vec::new();
    shared.update(|s| {
        let seed = initial && saved.is_none();
        if initial {
            s.progress = saved.unwrap_or_default();
            s.threads_capable = true;
            s.unread.clear();
        }
        for task in tasks {
            let ts = task.ts.clone();

            let historical = seed
                && !s
                    .tasks
                    .get(&ts)
                    .is_some_and(|t| t.seq < task.seq && t.status.active());
            upsert(s, task);
            let task = &s.tasks[&ts];
            let seq = attention(task);
            let read = s.progress.read_through.entry(ts.clone()).or_default();
            if historical {
                *read = seq
            }
            if task.archived || *read >= seq {
                s.unread.remove(&ts);
            } else {
                s.unread.insert(ts.clone());
            }
            let notified = s.progress.last_notified.entry(ts).or_default();
            if seq > *notified {
                *notified = seq;
                if !historical && !task.archived && *read < seq {
                    notify.push(task.clone());
                }
            }
        }
        s.progress.change_seq = cursor;
        s.reconcile_selection();
        s.error = None;
    });
    persist(shared, v1);
    for task in notify {
        if should_stop(shared) {
            break;
        }
        let detail = client.detail(&task.ts).ok();
        let reply = detail
            .as_ref()
            .and_then(|d| d.messages.iter().rev().find(|m| m.role == Role::Assistant));
        shared.telemetry.lock().unwrap().on_settle(
            client.member,
            &task.ts,
            reply.map(|m| m.ts.as_str()),
            task.status == Status::Failed,
        );
        if !should_stop(shared) {
            let body = reply
                .map(|m| m.text.chars().take(180).collect::<String>())
                .unwrap_or_else(|| crate::desktop::i18n::tr(task.status.label()).into());
            crate::slippy::notify::post(&task.ts, task.seq, "Slippy", &body);
        }
        if let Some(detail) = detail {
            shared.cache.store_detail(&detail);
            shared.update(|s| {
                remember(s, detail);
                if s.selection.as_ref() == Some(&task.ts)
                    && let Some(current) = current(s, &task.ts)
                {
                    s.detail = Some(Ok(current));
                }
            });
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returning_to_the_same_thread_revokes_the_first_stream() {
        let mut state = State::default();
        state.switch(Target::Default, Some(DEFAULT_TS.into()));
        let first = state.selection_generation;
        let cancelled = Arc::new(AtomicBool::new(false));
        state.stream_cancel = Some(cancelled.clone());
        state.live_stream = Some(LiveStream {
            ts: DEFAULT_TS.into(),
            status: Status::Running,
            phase: String::new(),
            text: "old".into(),
            active_tasks: vec![],
        });
        let b = "9900000000.000002";
        state.switch(Target::server(b), Some(b.into()));
        assert!(cancelled.load(Ordering::Acquire));
        assert!(state.live_stream.is_none());
        state.switch(Target::server(DEFAULT_TS), Some(DEFAULT_TS.into()));
        assert_ne!(first, state.selection_generation);
        assert_eq!(state.target, Target::Default);
    }
}
