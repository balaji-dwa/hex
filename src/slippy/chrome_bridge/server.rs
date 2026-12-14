use super::wire::{
    self, BridgeReply, BridgeRequest, BridgeStatus, FrameReader, InspectPoint, RequestFrame,
    ResponseFrame,
};
use super::{
    check_directory, check_peer, check_socket, poll, read_event, socket_parent, socket_path,
};
use color_eyre::Result;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, TryLockError};
use std::time::{Duration, Instant};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REQUEST_ID: u64 = (1 << 53) - 1;

/// One Native Messaging port serves the listener at a time. A new request
/// claims the connection only while it sends a frame and reads its reply.
pub(crate) struct ChromeBridgeServer {
    connection: Mutex<Connection>,
    connected: AtomicBool,
    listener: UnixListener,
    _socket: SocketFile,
    _lock: File,
}

#[derive(Default)]
struct Connection {
    stream: Option<UnixStream>,
    last_id: u64,
}

impl ChromeBridgeServer {
    /// Slippy owns this listener while its sync worker is active.
    pub(crate) fn bind(socket_override: Option<&Path>) -> Result<Self> {
        let path = socket_path(socket_override)?;
        let parent = socket_parent(&path);
        if fs::symlink_metadata(parent).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
            crate::app_paths::create_private_dir(parent)?;
        }
        check_directory(parent)?;

        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(lock_path)?;
        lock.try_lock()?;
        remove_stale_socket(&path)?;

        let listener = UnixListener::bind(&path)?;
        let socket = SocketFile::new(path)?;
        fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            connection: Mutex::new(Connection::default()),
            connected: AtomicBool::new(false),
            listener,
            _socket: socket,
            _lock: lock,
        })
    }

    pub(crate) fn is_connected(&self) -> bool {
        match self.connection.try_lock() {
            Ok(mut connection) => self.refresh_connection(&mut connection).unwrap_or(false),
            Err(TryLockError::WouldBlock) => self.connected.load(Ordering::Relaxed),
            Err(TryLockError::Poisoned(_)) => false,
        }
    }

    pub(crate) fn read_selection(&self, tab_id: Option<i32>) -> BridgeReply {
        self.request(BridgeRequest::ReadSelection { tab_id }, REQUEST_TIMEOUT)
    }

    pub(crate) fn replace_selection(
        &self,
        tab_id: i32,
        receipt: String,
        text: String,
    ) -> BridgeReply {
        self.request(
            BridgeRequest::ReplaceSelection {
                tab_id,
                receipt,
                text,
            },
            REQUEST_TIMEOUT,
        )
    }

    pub(crate) fn click(&self, tab_id: Option<i32>, selector: String) -> BridgeReply {
        self.request(BridgeRequest::Click { tab_id, selector }, REQUEST_TIMEOUT)
    }

    pub(crate) fn scroll(
        &self,
        tab_id: Option<i32>,
        selector: Option<String>,
        dy: i32,
    ) -> BridgeReply {
        self.request(
            BridgeRequest::Scroll {
                tab_id,
                selector,
                dy,
            },
            REQUEST_TIMEOUT,
        )
    }

    pub(crate) fn list_tabs(&self) -> BridgeReply {
        self.request(BridgeRequest::ListTabs, REQUEST_TIMEOUT)
    }

    pub(crate) fn probe(&self, tab_id: Option<i32>) -> BridgeReply {
        self.request(BridgeRequest::Probe { tab_id }, REQUEST_TIMEOUT)
    }

    pub(crate) fn inspect_points(
        &self,
        tab_id: Option<i32>,
        points: Vec<InspectPoint>,
        timeout: Duration,
    ) -> BridgeReply {
        self.request(BridgeRequest::InspectPoints { tab_id, points }, timeout)
    }

    /// Never infer pin order from legacy elements. A legacy batch only establishes
    /// page identity. Resolve individual points within the original deadline.
    pub(super) fn inspect_at(
        &self,
        tab_id: Option<i32>,
        points: Vec<InspectPoint>,
        timeout: Duration,
    ) -> Option<BridgeReply> {
        let deadline = Instant::now().checked_add(timeout)?;
        let ids: Vec<_> = points.iter().filter_map(|p| p.point_id).collect();
        if ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id)) {
            return None;
        }
        let mut reply = self.inspect_points(tab_id, points.clone(), timeout);
        if reply.status != BridgeStatus::Verified || (tab_id.is_some() && reply.tab_id != tab_id) {
            return None;
        }
        if ids.is_empty() {
            return Some(reply);
        }
        if reply
            .caps
            .as_ref()
            .is_some_and(|caps| caps.iter().any(|c| c == "hits"))
        {
            let hits = reply.hits.as_ref()?;
            return (hits.len() == ids.len()
                && ids.iter().all(|id| hits.iter().any(|h| h.point_id == *id)))
            .then_some(reply);
        }
        let tab = reply.tab_id?;
        let url = reply.url.as_deref()?;
        let mut hits = Vec::new();
        for point in points.iter().filter(|p| p.point_id.is_some()) {
            let elements = if points.len() == 1 {
                reply.elements.clone()?
            } else {
                let remaining = deadline.checked_duration_since(Instant::now())?;
                let single = self.inspect_points(Some(tab), vec![point.clone()], remaining);
                if single.status != BridgeStatus::Verified
                    || single.tab_id != Some(tab)
                    || single.url.as_deref() != Some(url)
                    || single.site_rev != reply.site_rev
                    || single.document_nonce != reply.document_nonce
                    || single.viewport_seq != reply.viewport_seq
                {
                    return None;
                }
                single.elements?
            };
            if elements.len() > 1 {
                return None;
            }
            hits.push(wire::InspectedHit {
                point_id: point.point_id?,
                hit: elements.into_iter().next(),
            });
        }
        reply.hits = Some(hits);
        Some(reply)
    }

    fn request(&self, request: BridgeRequest, timeout: Duration) -> BridgeReply {
        let Ok(mut connection) = self.connection.try_lock() else {
            return unavailable("Chrome bridge is busy");
        };
        if !self.refresh_connection(&mut connection).unwrap_or(false) {
            return unavailable("Chrome bridge is disconnected");
        }

        let id = connection.last_id + 1;
        if id > MAX_REQUEST_ID {
            return unavailable("Chrome bridge reached its request limit");
        }
        let Ok(body) = wire::encode(&RequestFrame { id, request }) else {
            return unavailable("Chrome bridge request exceeds the frame limit");
        };
        connection.last_id = id;
        let stream = connection.stream.as_mut().expect("connected stream");
        let mut stream = TimedStream {
            stream,
            deadline: Instant::now() + timeout,
        };
        let response = wire::write_frame(&mut stream, &body)
            .and_then(|()| FrameReader::default().receive::<ResponseFrame>(&mut stream));
        if let Ok(Some(frame)) = response
            && frame.id == id
        {
            return frame.reply;
        }

        // A request may have taken effect before the response was lost.
        connection.stream = None;
        self.connected.store(false, Ordering::Relaxed);
        BridgeReply::status(
            BridgeStatus::Unverifiable,
            Some("Chrome bridge did not confirm the request"),
        )
    }

    fn refresh_connection(&self, connection: &mut Connection) -> io::Result<bool> {
        if let Some(stream) = &connection.stream
            && matches!(poll(&mut [read_event(stream)], 0), Ok(false))
        {
            return Ok(true);
        }
        connection.stream = None;
        self.connected.store(false, Ordering::Relaxed);

        match self.listener.accept() {
            Ok((stream, _)) => {
                check_peer(&stream)?;
                stream.set_nonblocking(false)?;
                connection.stream = Some(stream);
                self.connected.store(true, Ordering::Relaxed);
                Ok(true)
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(false),
            Err(error) => Err(error),
        }
    }
}

fn unavailable(reason: &str) -> BridgeReply {
    BridgeReply::status(BridgeStatus::Unavailable, Some(reason))
}

fn remove_stale_socket(path: &Path) -> io::Result<()> {
    match check_socket(path) {
        Ok(_) => match UnixStream::connect(path) {
            Err(error) if error.kind() == ErrorKind::ConnectionRefused => fs::remove_file(path),
            Err(error) => Err(error),
            Ok(_) => Err(io::Error::new(
                ErrorKind::AddrInUse,
                "Chrome bridge socket is already listening",
            )),
        },
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

struct SocketFile {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl SocketFile {
    fn new(path: PathBuf) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(&path)?;
        Ok(Self {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        if let Ok(metadata) = fs::symlink_metadata(&self.path)
            && metadata.dev() == self.device
            && metadata.ino() == self.inode
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct TimedStream<'a> {
    stream: &'a mut UnixStream,
    deadline: Instant,
}

impl TimedStream<'_> {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| io::Error::from(ErrorKind::TimedOut))
    }
}

impl Read for TimedStream<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(bytes)
    }
}

impl Write for TimedStream<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
