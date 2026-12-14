use super::{State, StreamWatcher};

pub(super) fn has_active_tasks(state: &State) -> bool {
    state
        .tasks
        .values()
        .any(|task| task.status.active() || !task.active_tasks.is_empty())
        || state
            .detail
            .as_ref()
            .and_then(|res| res.as_ref().ok())
            .is_some_and(|detail| {
                !detail.active_tasks.is_empty() || !detail.task.active_tasks.is_empty()
            })
        || state
            .live_stream
            .as_ref()
            .is_some_and(|live| !live.active_tasks.is_empty())
}

pub(super) fn selected_has_active_tasks(state: &State, watcher: &StreamWatcher) -> bool {
    let Some(ts) = state.selection.as_deref() else {
        return false;
    };
    if state.tasks.get(ts).is_some_and(|task| task.status.active()) && watcher.connected(ts) {
        return false;
    }
    state
        .tasks
        .get(ts)
        .is_some_and(|task| !task.active_tasks.is_empty())
        || state.details.get(ts).is_some_and(|detail| {
            !detail.active_tasks.is_empty() || !detail.task.active_tasks.is_empty()
        })
        || state
            .live_stream
            .as_ref()
            .is_some_and(|live| live.ts == ts && !live.active_tasks.is_empty())
}
