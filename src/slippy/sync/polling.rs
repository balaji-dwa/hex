use super::*;

pub(super) fn run(
    shared: &Arc<Shared>,
    auth: &Arc<AuthClient>,
    client: &Client,
    path: &Path,
    commands: Receiver<Command>,
    stream_commands: &Sender<Command>,
) {
    // Ask now, not at the first send: a two-second answer would otherwise
    // post before the permission prompt was answered.
    crate::slippy::notify::authorize();
    tracing::info!(
        target: "hex::slippy",
        "Slippy worker started"
    );
    let mut prewarmed: HashSet<(String, u64)> = HashSet::new();
    let mut pending: VecDeque<Command> = VecDeque::new();
    let mut watcher = StreamWatcher::default();
    let mut pool = media::Pool::new(shared);
    let mut state = SyncState {
        path,
        cursor: Cursor::load(path),
        next_probe: Instant::now(),
    };
    poll(shared, client, &mut state);
    let mut reason = "stop";
    while !should_stop(shared) {
        sync_stream(shared, &mut watcher, auth, client.member, stream_commands);
        while let Ok(command) = commands.try_recv() {
            enqueue(&mut pending, command);
        }
        let command = match pending.pop_front() {
            Some(command) => command,
            None => {
                if let Some((ts, seq)) = next_prewarm(shared, &prewarmed) {
                    prewarmed.insert((ts.clone(), seq));
                    prewarm_one(&mut pool, shared, client, &ts, &commands, &mut pending);
                    continue;
                }
                match commands.recv_timeout(shared.interval()) {
                    Ok(Command::Stop) => {
                        reason = "stop";
                        break;
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        reason = "disconnected";
                        break;
                    }
                    Ok(command) => {
                        enqueue(&mut pending, command);
                        while let Ok(more) = commands.try_recv() {
                            enqueue(&mut pending, more);
                        }
                        match pending.pop_front() {
                            Some(next) => next,
                            None => continue,
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => Command::Poll,
                }
            }
        };
        if should_stop(shared) {
            pending.push_front(command);
            break;
        }
        match command {
            Command::Stop => {
                reason = "stop";
                break;
            }
            Command::Poll | Command::Refresh => {
                let before = selected_seq(&shared.state.lock().unwrap());
                poll(shared, client, &mut state);
                // settle() already fetched the canonical detail for a terminal
                // transition. A stale/missing detail still fails current().
                let force = {
                    let s = shared.state.lock().unwrap();
                    let settled = selected_seq(&s) != before
                        && s.selection
                            .as_ref()
                            .and_then(|ts| s.tasks.get(ts))
                            .is_some_and(|t| !t.status.active());
                    !settled
                        && (matches!(command, Command::Refresh)
                            || selected_has_active_tasks(&s, &watcher))
                };
                detail(shared, client, &mut pool, force);
            }
            Command::ViewerClosed => {}
            #[cfg(test)]
            Command::Barrier(done) => {
                pool.drain();
                let _ = done.send(());
            }
            Command::Select => {
                threads::persist(shared, path);
                detail(shared, client, &mut pool, false)
            }
            Command::Persist => threads::persist(shared, path),
            Command::Patch(ts, version, patch) => match client.patch_thread(&ts, version, &patch) {
                Ok(task) => {
                    shared.update(|s| {
                        upsert(s, task);
                        s.reconcile_selection();
                        s.error = None;
                    });
                    threads::persist(shared, path);
                    detail(shared, client, &mut pool, false);
                }
                Err(error) => {
                    poll(shared, client, &mut state);
                    report(shared, error);
                }
            },
            Command::Preview => preview(shared, client),
            Command::AfterWrite { refresh_detail } => {
                sync_stream(shared, &mut watcher, auth, client.member, stream_commands);
                if refresh_detail && !should_stop(shared) {
                    detail(shared, client, &mut pool, false);
                }
                // Advance the notification cursor even with no visible viewer.
                poll(shared, client, &mut state);
            }
        }
    }
    watcher.stop();
    if shared.reauth.load(Ordering::Acquire) {
        reason = "needs_reauth";
    } else if shared.cancelled.load(Ordering::Acquire) {
        reason = "cancelled";
    }
    tracing::info!(target: "hex::slippy", reason, "Slippy worker stopped");
}

fn sync_stream(
    shared: &Arc<Shared>,
    watcher: &mut StreamWatcher,
    auth: &Arc<AuthClient>,
    member: &str,
    commands: &Sender<Command>,
) {
    let (target, generation, cancel, min_seq) = {
        let mut s = shared.state.lock().unwrap();
        let t = s
            .selection
            .as_ref()
            .filter(|_| !s.threads_capable || shared.viewed())
            .filter(|ts| s.tasks.get(*ts).is_some_and(|t| t.status.active()))
            .cloned();
        if t.is_none() {
            s.stop_stream();
        }
        let min_seq = t.as_ref().map_or(0, |ts| s.tasks[ts].seq);
        let flag = s
            .stream_cancel
            .get_or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone();
        (t, s.selection_generation, flag, min_seq)
    };
    let epoch = shared.epoch;
    let fence = cancel.clone();
    let expected = target.clone();
    let valid = move |s: &State| {
        !fence.load(Ordering::Acquire)
            && s.selection_generation == generation
            && s.selection == expected
    };
    let s_stop = Arc::clone(shared);
    let s_cb = Arc::clone(shared);
    let tx = commands.clone();
    watcher.sync(
        target.as_deref().map(|ts| (ts, cancel, min_seq)),
        auth,
        member,
        shared.tasks_mode,
        move || should_stop(&s_stop),
        move |update| match update {
            StreamUpdate::Live(live) => s_cb.update(|s| {
                if s_cb.epoch != epoch || !valid(s) {
                    return;
                }
                if let Some(task) = s.tasks.get_mut(&live.ts)
                    && task.active_tasks != live.active_tasks
                {
                    task.active_tasks = live.active_tasks.clone();
                }
                if let Some(entry) = s.details.get_mut(&live.ts)
                    && (entry.active_tasks != live.active_tasks
                        || entry.task.active_tasks != live.active_tasks)
                {
                    entry.task.active_tasks = live.active_tasks.clone();
                    entry.active_tasks = live.active_tasks.clone();
                    if s.selection.as_deref() == Some(live.ts.as_str()) {
                        s.detail = Some(Ok(entry.clone()));
                    }
                }
                s.live_stream = Some(live);
            }),
            StreamUpdate::Done {
                ts,
                status,
                message,
                active_tasks,
            } => {
                s_cb.update(|s| {
                    if s_cb.epoch != epoch || !valid(s) {
                        return;
                    }
                    if s.live_stream.as_ref().is_some_and(|l| l.ts == ts) {
                        s.live_stream = None;
                    }
                    apply_stream_done(
                        &mut s.tasks,
                        &mut s.details,
                        &mut s.detail,
                        s.selection.as_deref(),
                        &ts,
                        status,
                        message,
                        active_tasks,
                    );
                });
                let _ = tx.send(Command::Poll);
            }
        },
    );
}

/// Keeps user actions (`Select`, `Preview`) ahead of
/// background `Poll`s and collapses redundant queued `Poll`/`Select` commands.
pub(super) fn enqueue(pending: &mut VecDeque<Command>, command: Command) {
    match command {
        Command::Stop => pending.push_front(Command::Stop),
        Command::Poll => {
            if !pending
                .iter()
                .any(|queued| matches!(queued, Command::Poll | Command::Refresh))
            {
                pending.push_back(Command::Poll);
            }
        }
        Command::Select => {
            if pending
                .iter()
                .any(|queued| matches!(queued, Command::Select))
            {
                return;
            }
            let pos = pending
                .iter()
                .position(|queued| matches!(queued, Command::Poll))
                .unwrap_or(pending.len());
            pending.insert(pos, Command::Select);
        }
        Command::Preview => {
            let pos = pending
                .iter()
                .position(|queued| matches!(queued, Command::Poll))
                .unwrap_or(pending.len());
            pending.insert(pos, Command::Preview);
        }
        other => pending.push_back(other),
    }
}

fn selected_seq(state: &State) -> Option<(String, u64)> {
    let ts = state.selection.as_ref()?;
    Some((ts.clone(), state.tasks.get(ts)?.seq))
}

/// Shows the selected thread: its kept detail while that is as new as the
/// list's task (unless `force`), else a fresh one. A transient failure
/// keeps the kept detail on screen.
fn detail(shared: &Shared, client: &Client, pool: &mut media::Pool, force: bool) {
    if !shared.viewed() {
        return;
    }
    let (ts, kept) = {
        let state = shared.state.lock().unwrap();
        let Some(ts) = state
            .selection
            .clone()
            .filter(|ts| state.tasks.contains_key(ts) || !state.threads_capable)
        else {
            return;
        };
        let kept = (!force).then(|| current(&state, &ts)).flatten();
        (ts, kept)
    };
    let loaded = match kept {
        Some(detail) => {
            let shown = matches!(
                &shared.state.lock().unwrap().detail,
                Some(Ok(shown)) if *shown == detail
            );
            if !shown {
                shared.update(|state| {
                    if state.selection.as_deref() == Some(&ts)
                        && current(state, &ts).as_ref() == Some(&detail)
                    {
                        state.detail = Some(Ok(detail.clone()));
                    }
                });
            }
            Some(detail)
        }
        None => {
            let started = Instant::now();
            let before = shared.state.lock().unwrap().tasks.get(&ts).map(|t| t.seq);
            let result = client.detail(&ts);
            tracing::info!(
                target: "hex::slippy",
                ts = %ts,
                ok = result.is_ok(),
                ms = started.elapsed().as_millis() as u64,
                "Slippy detail fetched"
            );
            if result == Err(Error::Auth(AuthError::Refresh)) {
                report(shared, Error::Auth(AuthError::Refresh));
            }
            let loaded = result.as_ref().ok().cloned();
            if let Some(detail) = &loaded {
                shared.cache.store_detail(detail);
            }
            shared.update(|state| {
                let latest = state.tasks.get(&ts).map(|t| t.seq);
                if (latest > before && result.is_err())
                    || result.as_ref().is_ok_and(|detail| {
                        Some(detail.task.seq) < latest && state.details.contains_key(&ts)
                    })
                {
                    return;
                }
                if let Ok(detail) = &result {
                    remember(state, detail.clone());
                    if let Some(task) = state.tasks.get_mut(&detail.task.ts)
                        && detail.task.seq >= task.seq
                    {
                        task.active_tasks =
                            if state.threads_capable || !detail.active_tasks.is_empty() {
                                detail.active_tasks.clone()
                            } else {
                                detail.task.active_tasks.clone()
                            };
                    }
                }
                if state.selection.as_deref() != Some(&ts) {
                    return;
                }
                let keep = matches!(result, Err(error) if error != Error::Rejected(404))
                    && matches!(&state.detail, Some(Ok(shown)) if shown.task.ts == ts);
                if !keep {
                    state.detail = Some(result);
                }
            });
            loaded
        }
    };
    if let Some(detail) = loaded {
        thumbs(shared, pool, &detail);
    }
}

/// The kept detail of `ts`, if no older than the list's task.
pub(super) fn current(state: &State, ts: &str) -> Option<Detail> {
    let detail = state.details.get(ts)?;
    state
        .tasks
        .get(ts)
        .is_none_or(|task| detail.task.seq >= task.seq)
        .then(|| detail.clone())
}

/// Keeps `detail` unless an equally new one is kept, letting the
/// least recently updated thread go past [`MAX_DETAILS`].
pub(in crate::slippy) fn remember(state: &mut State, detail: Detail) {
    if state
        .tasks
        .get(&detail.task.ts)
        .is_some_and(|task| task.seq > detail.task.seq)
        || state
            .details
            .get(&detail.task.ts)
            .is_some_and(|kept| kept.task.seq > detail.task.seq)
    {
        return;
    }
    state.details.insert(detail.task.ts.clone(), detail);
    while state.details.len() > MAX_DETAILS {
        let oldest = state
            .details
            .values()
            .filter(|kept| state.selection.as_deref() != Some(&kept.task.ts))
            .min_by_key(|kept| (kept.task.updated_at, kept.task.seq))
            .map(|kept| kept.task.ts.clone());
        match oldest {
            Some(ts) => state.details.remove(&ts),
            None => break,
        };
    }
}

pub(in crate::slippy) fn upsert(state: &mut State, task: Task) {
    if state
        .tasks
        .get(&task.ts)
        .is_none_or(|previous| (task.change_seq, task.seq) >= (previous.change_seq, previous.seq))
    {
        if state.selection.as_ref() == Some(&task.ts)
            && state
                .tasks
                .get(&task.ts)
                .is_some_and(|old| old.seq < task.seq || !task.status.active())
        {
            state.stop_stream();
        }
        state.tasks.insert(task.ts.clone(), task);
    }
}

enum Cursor {
    Unseeded,
    Saved(Progress),
    Steady(Progress),
}

impl Cursor {
    fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path)
            .ok()
            .and_then(|value| value.trim().parse().ok())
        {
            Some(seq) => Self::Saved(Progress::new(seq)),
            None => Self::Unseeded,
        }
    }
}

#[derive(Clone, Copy)]
struct Progress {
    seq: u64,
    /// The finished task whose detail lagged the list, and how many polls.
    lagging: Option<(u64, u8)>,
}

impl Progress {
    fn new(seq: u64) -> Self {
        Self { seq, lagging: None }
    }

    /// Whether to wait another poll for `seq`'s detail to catch up.
    fn wait_for(&mut self, seq: u64) -> bool {
        let tries = match self.lagging {
            Some((lagging, tries)) if lagging == seq => tries.saturating_add(1),
            _ => 1,
        };
        self.lagging = Some((seq, tries));
        tries <= LAG_RETRIES
    }

    fn save(&mut self, path: &Path, seq: u64) -> Result<(), Error> {
        crate::durable::write_private_cached(path, seq.to_string().as_bytes())
            .map_err(|_| Error::Unavailable)?;
        self.seq = seq;
        Ok(())
    }
}

struct SyncState<'a> {
    path: &'a Path,
    cursor: Cursor,
    next_probe: Instant,
}

fn poll(shared: &Shared, client: &Client, state: &mut SyncState<'_>) {
    if shared.cancelled.load(Ordering::Acquire) || shared.state.lock().unwrap().needs_reauth {
        return;
    }
    if let Err(error) = sync(shared, client, state) {
        report(shared, error);
    }
}

fn sync(shared: &Shared, client: &Client, state: &mut SyncState<'_>) -> Result<(), Error> {
    if shared.tasks_mode && Instant::now() >= state.next_probe {
        if threads::sync(shared, client, state.path)? {
            return Ok(());
        }
        state.next_probe = Instant::now() + IDLE;
    }
    let SyncState { path, cursor, .. } = state;
    let progress = match cursor {
        Cursor::Unseeded => {
            let full = client.list(0, LIMIT)?;
            // Writes can complete before this GET. Never seed past them:
            // the queued AfterWrite poll must settle any newer answers.
            let first_write = shared.state.lock().unwrap().first_write_seq;
            let seed = first_write.map_or(full.cursor, |seq| seq.min(full.cursor));
            let mut progress = Progress::new(seed);
            progress.save(path, seed)?;
            load_history(
                shared,
                full.tasks.into_iter().filter(|task| task.seq <= seed),
            );
            progress
        }
        Cursor::Saved(progress) => {
            let full = client.list(0, LIMIT)?;
            if progress.seq == full.cursor {
                load_history(shared, full.tasks);
            } else if progress.seq == 0 {
                delta(shared, client, path, progress, Some(full))?;
            } else {
                delta(shared, client, path, progress, None)?;
                // Leave changes deferred by delta out of the initial history.
                let seen = progress.seq;
                load_history(
                    shared,
                    full.tasks.into_iter().filter(|task| task.seq <= seen),
                );
            }
            *progress
        }
        Cursor::Steady(progress) => return delta(shared, client, path, progress, None),
    };
    *cursor = Cursor::Steady(progress);
    Ok(())
}

fn load_history(shared: &Shared, tasks: impl IntoIterator<Item = Task>) {
    shared.update(|state| {
        for task in tasks {
            upsert(state, task);
        }
        state.error = None;
    });
}

fn delta(
    shared: &Shared,
    client: &Client,
    path: &Path,
    progress: &mut Progress,
    mut snapshot: Option<Listed>,
) -> Result<(), Error> {
    loop {
        let mut since = progress.seq;
        let mut page = match snapshot.take() {
            Some(page) => page,
            None => client.list(since, LIMIT)?,
        };
        if since == 0 && page.tasks.len() == usize::from(LIMIT) {
            // Since zero serves a capped snapshot. Sequence 1 can only be
            // the first queued task, so start the paginated scan after it.
            since = 1;
            let first_task = page.tasks.into_iter().find(|task| task.seq == since);
            page = client.list(since, LIMIT)?;
            if let Some(task) = first_task {
                shared.update(|state| upsert(state, task));
            }
        }
        let more = since > 0 && page.tasks.len() == usize::from(LIMIT) && page.cursor > since;
        page.tasks.sort_by_key(|task| task.seq);
        for task in page.tasks {
            let finished = task.seq > since && !task.status.active();
            if finished && settle(shared, client, progress, &task)? == Settled::Lagging {
                // Neither the task nor the cursor moves: the next poll
                // sees the same change again.
                return Ok(());
            }
            let seq = task.seq;
            shared.update(|state| upsert(state, task));
            if finished {
                progress.save(path, seq)?;
            }
        }
        if page.cursor > progress.seq {
            progress.save(path, page.cursor)?;
        }
        shared.update(|state| state.error = None);
        if !more {
            return Ok(());
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Settled {
    Handled,
    Lagging,
}

/// Notifies for a finished (or waiting) `task` the list returned with a
/// newer `seq`: when its status changed, or when Slippy answered again. A
/// change to the title alone (the server naming the thread) notifies
/// nothing.
fn settle(
    shared: &Shared,
    client: &Client,
    progress: &mut Progress,
    task: &Task,
) -> Result<Settled, Error> {
    let previous = shared.state.lock().unwrap().tasks.get(&task.ts).cloned();
    if previous
        .as_ref()
        .is_some_and(|previous| previous.seq >= task.seq)
    {
        return Ok(Settled::Handled);
    }
    // The post-write detail GET can beat the delta announcing completion.
    let cached = shared
        .state
        .lock()
        .unwrap()
        .details
        .get(&task.ts)
        .filter(|detail| detail.task.seq >= task.seq)
        .cloned();
    let detail = match cached.map_or_else(|| client.detail(&task.ts), Ok) {
        Ok(detail) => detail,
        Err(Error::Rejected(404)) => return Ok(Settled::Handled),
        Err(error) => return Err(error),
    };
    if shared.cancelled.load(Ordering::Acquire) {
        return Err(Error::Unavailable);
    }
    if detail.task.seq < task.seq && progress.wait_for(task.seq) {
        return Ok(Settled::Lagging);
    }
    if detail.task.seq > task.seq && detail.task.status != task.status {
        // Already moved on: that change's own seq notifies.
        return Ok(Settled::Handled);
    }
    let reply = detail
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant);
    let status_changed = previous
        .as_ref()
        .is_none_or(|previous| previous.status != task.status);
    shared.cache.store_detail(&detail);
    let local_thumbs = shared.cache.local_thumbs(&detail);
    let mut superseded = false;
    let mut notify = status_changed;
    shared.update(|state| {
        if state
            .tasks
            .get(&task.ts)
            .is_some_and(|newer| newer.seq > task.seq)
        {
            superseded = true;
            return;
        }
        remember(state, detail.clone());
        if state.selection.as_deref() == Some(&task.ts)
            && let Some(current) = state.details.get(&task.ts)
        {
            state.detail = Some(Ok(current.clone()));
        }
        for (key, thumb) in local_thumbs {
            state.thumbs.insert(key, Some(thumb));
        }
        if let Some(reply) = reply {
            let answered = match state.replies.get(&task.ts) {
                Some(seen) => *seen != reply.ts,
                // Not checked since this sign-in: skip a title-only rename on an
                // already-loaded task; otherwise treat an unseen reply as new.
                None => previous
                    .as_ref()
                    .is_none_or(|previous| previous.title == task.title),
            };
            notify |= answered;
            state.replies.insert(task.ts.clone(), reply.ts.clone());
        }
        if !notify {
            return;
        }
        if state.selection.as_deref() != Some(&task.ts) || !shared.viewed() {
            state.unread.insert(task.ts.clone());
        }
    });
    if superseded {
        return Ok(Settled::Handled);
    }
    let failed = task.status == Status::Failed;
    let r = reply.map(|m| m.ts.as_str());
    shared
        .telemetry
        .lock()
        .unwrap()
        .on_settle(client.member, &task.ts, r, failed);
    if notify {
        let body = reply
            .map(|message| message.text.chars().take(180).collect::<String>())
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| crate::desktop::i18n::tr(task.status.label()).into());
        tracing::info!(
            target: "hex::slippy",
            ts = %task.ts,
            seq = task.seq,
            status = task.status.label(),
            "posting Slippy notification"
        );
        crate::slippy::notify::post(&task.ts, task.seq, "Slippy", &body);
    }
    progress.lagging = None;
    Ok(Settled::Handled)
}
