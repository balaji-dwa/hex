mod bundle;
mod cache;
#[cfg(target_os = "macos")]
mod chrome_bridge;
mod client;
pub(crate) mod evidence;
pub(crate) mod headless;
mod image;
pub(crate) mod meetings;
pub(crate) mod notify;
#[cfg(target_os = "macos")]
pub(crate) mod skydive_frames;
pub(crate) mod skydive_lab;
#[cfg(target_os = "macos")]
pub(crate) mod skydive_voice;
mod stream;
mod sync;
mod telemetry;
mod thread_match;
pub(crate) mod visual_pack;

#[cfg(test)]
mod tests;

#[cfg(target_os = "macos")]
pub(crate) use chrome_bridge::{
    BridgeReply, InspectPoint, inspect_at, inspect_points, run_native_host,
};
#[cfg(all(target_os = "macos", not(test)))]
pub(crate) use chrome_bridge::{start_shared, stop_shared};
pub use client::{
    ActiveTaskStatusItem, AttachmentMeta, Detail, Message, Origin, Role, Status, Task,
};
pub(crate) use client::{Error, Patch, valid_ts};
pub(crate) use stream::LiveStream;
pub(crate) use sync::{
    DEFAULT_TS, FileKey, Snapshot, Target, active, handle, reconcile, set_hud_open, sign_out,
    snapshot, watch_hud,
};
pub(crate) use {
    bundle::{VISUAL_PNG_NAMES, VISUAL_WEBP_NAMES},
    client::{Attachment, idempotency_key},
    sync::{AccountEpoch, SubmitDestination, SubmitPayload},
};

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

/// Sends an edited screenshot (or a recording's contact sheet) and its
/// spoken words, waiting for Slippy's answer. Call it off the main thread.
pub(crate) fn send_image(origin: Origin, png: Vec<u8>, words: String) -> Result<Task, Error> {
    handle()?
        .image(origin, png, words)?
        .recv()
        .unwrap_or(Err(Error::Unavailable))
}

pub(crate) fn send_annotation_bundle(
    path: PathBuf,
) -> Result<Receiver<Result<Task, Error>>, Error> {
    let handle = handle()?;
    let draft = if handle.snapshot().threads_capable {
        let id = idempotency_key()?;
        handle.new_draft(id.clone());
        Some(id)
    } else {
        None
    };
    handle.submit_payload(move || {
        let payload = bundle::read(&path)?;
        Ok(SubmitPayload {
            origin: Origin::Annotate,
            text: payload.text,
            files: vec![payload.attachment],
            destination: draft
                .map(SubmitDestination::NewDraft)
                .unwrap_or(SubmitDestination::Recent(payload.thread_key)),
            idempotency_key: None,
            encode_ms: Some(payload.encode_ms),
        })
    })
}

/// Capture startup must never wait on keychain, proxy discovery or the network.
pub(crate) fn prewarm_connection() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARMING: AtomicBool = AtomicBool::new(false);
    let Ok(handle) = handle() else { return };
    if handle.visual_epoch().is_none() || WARMING.swap(true, Ordering::AcqRel) {
        return;
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            WARMING.store(false, Ordering::Release);
        }
    }
    let reset = Reset;
    let shared = handle.shared;
    let _ = std::thread::Builder::new()
        .name("hex-slippy-warm".into())
        .spawn(move || {
            let _reset = reset;
            shared
                .auth
                .prewarm_if_idle(&shared.member, &shared.cancelled);
        });
}
