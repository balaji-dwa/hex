//! HTTP transport helpers and shared client cache for the live meeting session.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::types::{
    EventsResponseWire, FeedbackRequestWire, PrepRequestWire, PrepSheet, TurnRequestWire,
    TurnResponseWire,
};
use super::{LiveSessionMeta, LiveSyncState, update_state};
use crate::slippy::telemetry::{Emitter, duration_ms, live_beacon};
use crate::team_auth::Client;

pub(super) struct SharedClientCache<F> {
    get_client: F,
    cached: Mutex<Option<(Arc<Client>, String)>>,
}

impl<F: Fn() -> Option<Client>> SharedClientCache<F> {
    pub(super) fn new(get_client: F) -> Self {
        Self {
            get_client,
            cached: Mutex::new(None),
        }
    }

    pub(super) fn resolve(&self, cancelled: &AtomicBool) -> Option<(Arc<Client>, String)> {
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        let mut guard = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((client, member)) = guard.as_ref() {
            return Some((Arc::clone(client), member.clone()));
        }
        let client = Arc::new((self.get_client)()?);
        let member = resolve_member(&client, cancelled)?;
        *guard = Some((Arc::clone(&client), member.clone()));
        Some((client, member))
    }

    pub(super) fn reset(&self) {
        *self.cached.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub(super) fn resolve_member(client: &Client, cancelled: &AtomicBool) -> Option<String> {
    if let Some(sub) = client.stored_member_sub() {
        return Some(sub);
    }
    if client.is_loopback()
        && let Ok(crate::team_auth::RefreshOutcome::Complete(
            crate::team_auth::AuthState::SignedIn { member_sub, .. },
        )) = client.refresh_if_needed(cancelled)
    {
        return Some(member_sub);
    }
    None
}

pub(super) struct PrepResult {
    pub(super) prep: PrepSheet,
    pub(super) member: String,
    pub(super) queue_wait_ms: f64,
    pub(super) ack_ms: f64,
    pub(super) payload_bytes: u64,
}

pub(super) struct TurnOutcome {
    pub(super) member: String,
    pub(super) ack_ms: f64,
    pub(super) payload_bytes: u64,
}

pub(super) fn apply_prep<F: Fn() -> Option<Client>>(
    meta: &LiveSessionMeta,
    force_refresh: bool,
    enqueued_at: Instant,
    cancelled: &AtomicBool,
    telemetry: &Emitter,
    clients: &SharedClientCache<F>,
) -> Option<PrepSheet> {
    if let Some(res) = fetch_prep(meta, force_refresh, enqueued_at, cancelled, clients) {
        let copy = res.prep.clone();
        update_state(&meta.recording_id, |snap| {
            snap.prep = Some(res.prep);
            snap.prep_loading = false;
        });
        let first_render_ms = duration_ms(enqueued_at.elapsed());
        telemetry.emit(
            res.member,
            live_beacon(
                &meta.recording_id,
                Some(res.queue_wait_ms),
                Some(res.ack_ms),
                Some(first_render_ms),
                Some(res.payload_bytes),
            ),
        );
        Some(copy)
    } else {
        update_state(&meta.recording_id, |snap| {
            snap.prep_loading = false;
        });
        None
    }
}

pub(super) fn post_end(recording_id: &str) {
    let Ok(client) = Client::configured() else {
        return;
    };
    let cancelled = AtomicBool::new(false);
    let Some(member) = resolve_member(&client, &cancelled) else {
        return;
    };
    let path = format!("/meetings/live/{recording_id}/end");
    let _ = client.send_authorized(&member, &path, Some(b"{}"), &cancelled);
}

fn fetch_prep<F: Fn() -> Option<Client>>(
    meta: &LiveSessionMeta,
    force_refresh: bool,
    enqueued_at: Instant,
    cancelled: &AtomicBool,
    clients: &SharedClientCache<F>,
) -> Option<PrepResult> {
    let queue_wait_ms = duration_ms(enqueued_at.elapsed());
    let (client, member) = clients.resolve(cancelled)?;
    let body = serde_json::to_vec(&PrepRequestWire {
        recording_id: meta.recording_id.clone(),
        title: if meta.title.trim().is_empty() {
            "Live meeting".into()
        } else {
            meta.title.trim().to_owned()
        },
        attendees: meta.attendees.clone(),
        uid_hash: meta.uid_hash.clone(),
        call_hash: meta.call_hash.clone(),
        occurrence_start_ms: meta.occurrence_start_ms,
        force_refresh,
    })
    .ok()?;
    let payload_bytes = body.len() as u64;
    let Ok(mut response) =
        client.send_authorized(&member, "/meetings/live/prep", Some(&body), cancelled)
    else {
        clients.reset();
        return None;
    };
    if !response.status().is_success() {
        return None;
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
        .ok()?;
    let ack_ms = duration_ms(enqueued_at.elapsed());
    let prep = serde_json::from_slice::<PrepSheet>(&bytes).ok()?;
    Some(PrepResult {
        prep,
        member,
        queue_wait_ms,
        ack_ms,
        payload_bytes,
    })
}

pub(super) fn send_turn<F: Fn() -> Option<Client>>(
    sync: &LiveSyncState,
    payload: TurnRequestWire,
    enqueued_at: Option<Instant>,
    cancelled: &AtomicBool,
    clients: &SharedClientCache<F>,
    telemetry: &Emitter,
) -> Option<TurnOutcome> {
    let Some((client, member)) = clients.resolve(cancelled) else {
        update_state(&sync.recording_id, |snap| {
            snap.error = Some("Sign in under Labs › Team sign-in to enable live help.".into());
        });
        return None;
    };
    let body = serde_json::to_vec(&payload).ok()?;
    let payload_bytes = body.len() as u64;
    let path = format!("/meetings/live/{}/turn", sync.recording_id);
    let mut response = match client.send_authorized(&member, &path, Some(&body), cancelled) {
        Ok(resp) => resp,
        Err(_) => {
            clients.reset();
            update_state(&sync.recording_id, |snap| {
                snap.error = Some("Couldn't reach the live meeting backend.".into());
            });
            return None;
        }
    };
    if !response.status().is_success() {
        update_state(&sync.recording_id, |snap| {
            snap.error = Some(format!(
                "Backend returned HTTP {}",
                response.status().as_u16()
            ));
        });
        return None;
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
        .ok()?;
    let ack_ms = enqueued_at.map_or(0.0, |started| duration_ms(started.elapsed()));
    let parsed = serde_json::from_slice::<TurnResponseWire>(&bytes).ok()?;
    sync.apply_wire_events(
        parsed.events,
        parsed.active_tasks,
        None,
        &member,
        telemetry,
        cancelled,
    );
    Some(TurnOutcome {
        member,
        ack_ms,
        payload_bytes,
    })
}

pub(super) fn poll_events<F: Fn() -> Option<Client>>(
    sync: &LiveSyncState,
    cancelled: &AtomicBool,
    clients: &SharedClientCache<F>,
    telemetry: &Emitter,
) {
    let Some((client, member)) = clients.resolve(cancelled) else {
        return;
    };
    let path = format!(
        "/meetings/live/{}/events?after={}",
        sync.recording_id,
        sync.cursor()
    );
    let Ok(mut response) = client.send_authorized(&member, &path, None, cancelled) else {
        clients.reset();
        return;
    };
    if !response.status().is_success() {
        return;
    }
    let Ok(bytes) = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
    else {
        return;
    };
    let Ok(parsed) = serde_json::from_slice::<EventsResponseWire>(&bytes) else {
        return;
    };
    sync.apply_wire_events(
        parsed.events,
        parsed.active_tasks,
        Some(parsed.next_seq),
        &member,
        telemetry,
        cancelled,
    );
}

pub(super) fn post_feedback<F: Fn() -> Option<Client>>(
    recording_id: &str,
    event_seq: u64,
    helpful: bool,
    cancelled: &AtomicBool,
    clients: &SharedClientCache<F>,
) {
    let Some((client, member)) = clients.resolve(cancelled) else {
        return;
    };
    let Ok(body) = serde_json::to_vec(&FeedbackRequestWire { event_seq, helpful }) else {
        return;
    };
    let path = format!("/meetings/live/{recording_id}/feedback");
    if client
        .send_authorized(&member, &path, Some(&body), cancelled)
        .is_err()
    {
        clients.reset();
    }
}
