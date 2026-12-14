//! Chrome Native Messaging transport for Annotate on macOS.

mod install;
#[allow(
    dead_code,
    reason = "preserve the Chrome bridge protocol and test harness"
)]
mod server;
mod wire;

use server::ChromeBridgeServer;
pub(crate) use wire::{BridgeReply, InspectPoint};

use color_eyre::Result;
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use wire::{FrameRead, FrameReader, RequestFrame, ResponseFrame};

const HOST_NAME: &str = "com.anomaly.hex.chrome_bridge";

static SHARED_SERVER: Mutex<Option<ChromeBridgeServer>> = Mutex::new(None);

/// Auto-registers the Chrome Native Messaging host manifest (and optional
/// External Extension descriptor) and binds the shared local bridge socket.
#[cfg(not(test))]
pub(crate) fn start_shared() {
    let report = install::ensure_installed();
    if !report.host_manifests.is_empty() {
        tracing::info!(
            target: "hex::slippy",
            hosts = report.host_manifests.len(),
            external = report.external_extensions.len(),
            "Chrome bridge manifests ensured"
        );
    }
    let mut slot = SHARED_SERVER
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if slot.is_some() {
        return;
    }
    match ChromeBridgeServer::bind(None) {
        Ok(server) => *slot = Some(server),
        Err(error) => tracing::debug!(
            target: "hex::slippy",
            error = %error,
            "Chrome bridge socket unavailable"
        ),
    }
}

#[cfg(not(test))]
pub(crate) fn stop_shared() {
    let mut slot = SHARED_SERVER
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *slot = None;
}

pub(crate) fn inspect_points(points: Vec<InspectPoint>, timeout: Duration) -> Option<BridgeReply> {
    inspect_at(None, points, timeout)
}

pub(crate) fn inspect_at(
    tab_id: Option<i32>,
    points: Vec<InspectPoint>,
    timeout: Duration,
) -> Option<BridgeReply> {
    let slot = SHARED_SERVER.try_lock().ok()?;
    let server = slot.as_ref()?;
    server.inspect_at(tab_id, points, timeout)
}

fn socket_path(socket_override: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = socket_override {
        return Ok(path.to_owned());
    }
    if let Some(path) = std::env::var_os("HEX_CHROME_BRIDGE_SOCKET") {
        return Ok(path.into());
    }
    Ok(crate::app_paths::support_dir()?
        .join("chrome-bridge")
        .join("host.sock"))
}

fn socket_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn private_owner(metadata: &Metadata) -> bool {
    // SAFETY: getuid has no preconditions.
    metadata.uid() == unsafe { libc::getuid() } && metadata.mode() & 0o077 == 0
}

fn check_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || !private_owner(&metadata) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "Chrome bridge requires an owner-only socket directory",
        ));
    }
    Ok(())
}

fn check_socket(path: &Path) -> io::Result<Metadata> {
    check_directory(socket_parent(path))?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_socket() || !private_owner(&metadata) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "Chrome bridge requires an owner-only Unix socket",
        ));
    }
    Ok(metadata)
}

fn check_peer(stream: &UnixStream) -> io::Result<()> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: The stream owns this descriptor and both output pointers are valid.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: getuid has no preconditions.
    if uid != unsafe { libc::getuid() } {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "Chrome bridge requires a same-user peer",
        ));
    }
    Ok(())
}

#[allow(
    dead_code,
    reason = "native host installers can generate the manifest here"
)]
pub(crate) fn native_host_manifest_json(hex_binary: &Path, extension_id: &str) -> String {
    serde_json::json!({
        "name": HOST_NAME,
        "description": "Hex Chrome bridge",
        "path": hex_binary.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{extension_id}/")],
    })
    .to_string()
}

pub(crate) fn run_native_host(socket_override: Option<&Path>) -> Result<()> {
    let path = socket_path(socket_override)?;
    let socket = connect(&path)?;
    // File reads keep no hidden stdin buffer between poll calls.
    let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let output = io::stdout().lock();
    Ok(relay(socket, input, output)?)
}

fn connect(path: &Path) -> io::Result<UnixStream> {
    check_socket(path)?;
    let socket = UnixStream::connect(path)?;
    check_peer(&socket)?;
    Ok(socket)
}

fn read_event(fd: &impl AsRawFd) -> libc::pollfd {
    libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }
}

fn poll(inputs: &mut [libc::pollfd], timeout_ms: i32) -> io::Result<bool> {
    loop {
        // SAFETY: The slice provides the stated number of initialized descriptors.
        let ready = unsafe { libc::poll(inputs.as_mut_ptr(), inputs.len() as _, timeout_ms) };
        if ready >= 0 {
            return Ok(ready > 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn relay(
    mut socket: UnixStream,
    mut input: impl Read + AsRawFd,
    mut output: impl Write,
) -> io::Result<()> {
    let mut poll_fds = [read_event(&socket), read_event(&input)];
    let mut requests = FrameReader::default();
    let mut replies = FrameReader::default();
    loop {
        poll(&mut poll_fds, -1)?;
        if poll_fds[0].revents != 0
            && forward::<RequestFrame>(&mut requests, &mut socket, &mut output)?
        {
            return Ok(());
        }
        if poll_fds[1].revents != 0
            && forward::<ResponseFrame>(&mut replies, &mut input, &mut socket)?
        {
            return Ok(());
        }
    }
}

/// True when an endpoint closes. Forward only complete, valid frames.
fn forward<T: serde::de::DeserializeOwned>(
    reader: &mut FrameReader,
    input: &mut impl Read,
    output: &mut impl Write,
) -> io::Result<bool> {
    let result = match reader.advance(input) {
        Ok(FrameRead::Pending) => return Ok(false),
        Ok(FrameRead::End) => return Ok(true),
        Ok(FrameRead::Frame(body)) => {
            wire::decode::<T>(&body)?;
            wire::write_frame(output, &body)
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => Ok(false),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
            ) =>
        {
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;
