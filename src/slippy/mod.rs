mod bundle;
mod cache;
#[cfg(target_os = "macos")]
mod chrome_bridge;
mod client;
#[allow(dead_code, reason = "prepared for the visual capture session worker")]
pub(crate) mod evidence;
pub(crate) mod headless;
mod image;
pub(crate) mod meetings;
pub(crate) mod notify;
mod stream;
mod sync;
mod telemetry;
mod thread_match;
#[allow(dead_code, reason = "prepared for the visual capture session worker")]
pub(crate) mod visual_pack;

#[cfg(test)]
mod tests;

#[cfg(target_os = "macos")]
#[allow(unused_imports, reason = "tab-pinned visual probes")]
pub(crate) use chrome_bridge::{
    BridgeReply, InspectPoint, inspect_at, inspect_points, run_native_host,
};
#[cfg(all(target_os = "macos", not(test)))]
pub(crate) use chrome_bridge::{start_shared, stop_shared};
pub use client::{
    ActiveTaskStatusItem, AttachmentMeta, Detail, Message, Origin, Role, Status, Task,
};
pub(crate) use client::{Error, valid_ts};
pub(crate) use stream::LiveStream;
pub(crate) use sync::{
    FileKey, Snapshot, active, handle, reconcile, set_hud_open, sign_out, snapshot, watch_hud,
};
#[allow(unused_imports, reason = "prepared visual submissions")]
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
    handle()?.submit_payload(move || {
        let payload = bundle::read(&path)?;
        Ok(SubmitPayload {
            origin: Origin::Annotate,
            text: payload.text,
            files: vec![payload.attachment],
            destination: SubmitDestination::Recent(payload.thread_key),
            idempotency_key: None,
            encode_ms: Some(payload.encode_ms),
        })
    })
}
