//! The finished-annotation capsule's Slippy button: its label, and the send
//! it starts. Kept apart from the capsule's OpenCode sends, so it never
//! enters Undo or an `Always…` rule.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, OnceLock};

use super::{SENT, result};
use crate::rune_ui::capture_capsule::flow::{Done, Pres};
use crate::slippy::{self, Error, Task};

const IDLE: &str = "Slippy";
const SENDING: &str = "Sending…";
const FAILED: &str = "Couldn't send";

/// The latest capsule send, keyed by its annotation bundle.
static SEND: Mutex<Option<(PathBuf, Send)>> = Mutex::new(None);
/// Non-zero sequence number while the live capture capsule is visible and
/// offering an unsent Slippy action for `⌥S`.
static OFFER_SEQ: AtomicU64 = AtomicU64::new(0);
/// Queues `Input::SendSlippy` onto the live capture capsule overlay.
static TRIGGER: OnceLock<Arc<dyn Fn() + std::marker::Send + Sync>> = OnceLock::new();

enum Send {
    Pending(Receiver<Result<Task, Error>>),
    Finished(Result<(), Error>),
}

/// Shows the Slippy button on a finished capsule for `bundle` when Slippy is
/// signed in; hides it otherwise.
pub(crate) fn decorate(pres: &mut Pres, bundle: Option<&PathBuf>) {
    let Pres::Done(done) = pres else {
        return;
    };
    let state = SEND.lock().unwrap_or_else(|error| error.into_inner());
    let progress = state
        .as_ref()
        .filter(|(sent, _)| Some(sent) == bundle)
        .map(|(_, send)| send);
    apply(
        done,
        super::offered(),
        bundle.map(PathBuf::as_path),
        progress,
    );
}

fn apply(done: &mut Done, active: bool, bundle: Option<&Path>, progress: Option<&Send>) {
    done.slippy =
        (active && bundle.is_some() && done.open.is_none() && done.always_popover.is_none())
            .then(|| label(progress));
}

fn label(progress: Option<&Send>) -> &'static str {
    match progress {
        None => IDLE,
        Some(Send::Pending(_)) => SENDING,
        Some(Send::Finished(Ok(()))) => SENT,
        Some(Send::Finished(Err(_))) => FAILED,
    }
}

/// Sends `bundle`'s image and words to Slippy on its worker thread. Runs on
/// the main thread: reading and shrinking the bundle happen on the worker.
pub(crate) fn send(bundle: PathBuf) {
    let mut state = SEND.lock().unwrap_or_else(|error| error.into_inner());
    if state
        .as_ref()
        .is_some_and(|(sent, send)| *sent == bundle && !matches!(send, Send::Finished(Err(_))))
    {
        return;
    }
    let send = match slippy::send_annotation_bundle(bundle.clone()) {
        Ok(receiver) => {
            tracing::info!(target: "hex::slippy", "Slippy capsule send queued");
            OFFER_SEQ.store(0, Ordering::Release);
            Send::Pending(receiver)
        }
        Err(error) => {
            tracing::warn!(target: "hex::slippy", error = ?error, "Slippy capsule send rejected");
            Send::Finished(Err(error))
        }
    };
    *state = Some((bundle, send));
}

/// Registers the live capture capsule callback triggered by `⌥S`.
pub(crate) fn attach(trigger: impl Fn() + std::marker::Send + Sync + 'static) {
    let _ = TRIGGER.set(Arc::new(trigger));
}

pub(super) fn offer_seq() -> u64 {
    OFFER_SEQ.load(Ordering::Acquire)
}

/// Publishes whether the live capture capsule is currently visible and
/// offering an unsent Slippy action.
pub(crate) fn sync_offer(pres: &Pres, bundle: Option<&PathBuf>) {
    let state = SEND.lock().unwrap_or_else(|error| error.into_inner());
    let offered = can_send(
        pres,
        super::offered(),
        bundle.map(PathBuf::as_path),
        state.as_ref(),
    );
    if offered {
        if OFFER_SEQ.load(Ordering::Acquire) == 0 {
            let seq = super::shortcut::next_offer_seq();
            let _ = OFFER_SEQ.compare_exchange(0, seq, Ordering::AcqRel, Ordering::Acquire);
        }
    } else {
        OFFER_SEQ.store(0, Ordering::Release);
    }
}

fn can_send(
    pres: &Pres,
    active: bool,
    bundle: Option<&Path>,
    state: Option<&(PathBuf, Send)>,
) -> bool {
    let Pres::Done(done) = pres else {
        return false;
    };
    let Some(bundle) = bundle else {
        return false;
    };
    if !active || done.slippy.is_none() || done.open.is_some() || done.always_popover.is_some() {
        return false;
    }
    !state.is_some_and(|(sent, send)| {
        sent.as_path() == bundle && !matches!(send, Send::Finished(Err(_)))
    })
}

/// Triggers Send to Slippy on the live capture capsule if it is currently
/// offering one. Safe to call from the event-tap thread.
pub(super) fn trigger_send() -> bool {
    if !super::offered() || OFFER_SEQ.swap(0, Ordering::AcqRel) == 0 {
        return false;
    }
    let Some(trigger) = TRIGGER.get() else {
        return false;
    };
    trigger();
    true
}

/// Whether a send is in flight; a finished one updates its label.
pub(crate) fn pending() -> bool {
    let mut state = SEND.lock().unwrap_or_else(|error| error.into_inner());
    let Some((_, send)) = state.as_mut() else {
        return false;
    };
    if let Send::Pending(receiver) = send {
        match result(receiver) {
            Some(answer) => {
                if let Err(error) = &answer {
                    tracing::warn!(target: "hex::slippy", error = ?error, "Slippy capsule send failed");
                }
                *send = Send::Finished(answer.map(|_| ()));
            }
            None => return true,
        }
    }
    false
}

#[cfg(test)]
pub(super) fn test_apply(done: &mut Done, active: bool, bundle: Option<&Path>) {
    apply(done, active, bundle, None);
}

#[cfg(test)]
pub(super) fn test_label(pending: bool, finished: Option<bool>) -> &'static str {
    let (_sender, receiver) = std::sync::mpsc::channel();
    let send = match (pending, finished) {
        (true, _) => Some(Send::Pending(receiver)),
        (false, Some(true)) => Some(Send::Finished(Ok(()))),
        (false, Some(false)) => Some(Send::Finished(Err(Error::Unavailable))),
        (false, None) => None,
    };
    label(send.as_ref())
}

#[cfg(test)]
pub(super) fn test_can_send(
    pres: &Pres,
    active: bool,
    bundle: Option<&Path>,
    sent: Option<(&Path, bool, Option<bool>)>,
) -> bool {
    let (_sender, receiver) = std::sync::mpsc::channel();
    let state = sent.and_then(|(path, pending, finished)| {
        let send = match (pending, finished) {
            (true, _) => Some(Send::Pending(receiver)),
            (false, Some(true)) => Some(Send::Finished(Ok(()))),
            (false, Some(false)) => Some(Send::Finished(Err(Error::Unavailable))),
            (false, None) => None,
        }?;
        Some((path.to_path_buf(), send))
    });
    can_send(pres, active, bundle, state.as_ref())
}
