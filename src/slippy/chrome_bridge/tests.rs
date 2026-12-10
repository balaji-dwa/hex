use super::wire::{self, BridgeReply, BridgeRequest, BridgeStatus, MAX_FRAME};
use super::*;
use std::io::Cursor;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("hcb-{:x}-{n:x}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn socket(&self) -> PathBuf {
        self.0.join("host.sock")
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct NativeHost(Child);

impl Drop for NativeHost {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn ping(id: u64, echo: &str) -> RequestFrame {
    RequestFrame {
        id,
        request: BridgeRequest::Ping {
            echo: echo.to_owned(),
        },
    }
}

#[test]
fn split_header_and_coalesced_utf8_frames() {
    let mut bytes = Vec::new();
    for (id, echo) in [(1, "🦊"), (2, "café")] {
        wire::write_frame(&mut bytes, &wire::encode(&ping(id, echo)).unwrap()).unwrap();
    }
    let mut reader = FrameReader::default();
    let (first, rest) = bytes.split_at(2);
    assert!(matches!(
        reader.advance(&mut Cursor::new(first)).unwrap(),
        FrameRead::Pending
    ));
    let mut rest = Cursor::new(rest);
    for (id, expected) in [(1, "🦊"), (2, "café")] {
        let frame: RequestFrame = reader.receive(&mut rest).unwrap().unwrap();
        assert_eq!(frame.id, id);
        let BridgeRequest::Ping { echo } = frame.request else {
            panic!("expected ping");
        };
        assert_eq!(echo, expected);
    }
    assert!(reader.receive::<RequestFrame>(rest).unwrap().is_none());
}

#[test]
fn oversized_and_invalid_frames_are_rejected() {
    for size in [0, MAX_FRAME as u32 + 1] {
        let error = FrameReader::default()
            .receive::<RequestFrame>(Cursor::new(size.to_ne_bytes()))
            .err()
            .unwrap();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
    }
    let error = FrameReader::default()
        .receive::<RequestFrame>(Cursor::new([4, 0]))
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
    let error = wire::decode::<RequestFrame>(b"{\"id\":1,\"op\":\"ping\",\"echo\":\"\xff\"}")
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "invalid Chrome bridge message");
}

#[test]
fn refuses_non_socket_symlink_and_loose_permissions() {
    let dir = TestDirectory::new();
    let path = dir.socket();
    fs::write(&path, b"").unwrap();
    assert_eq!(
        check_socket(&path).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    fs::remove_file(&path).unwrap();

    let _listener = UnixListener::bind(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o606)).unwrap();
    assert_eq!(
        check_socket(&path).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(check_socket(&path).is_ok());

    let alias = dir.0.join("alias");
    symlink(&path, &alias).unwrap();
    assert_eq!(
        check_socket(&alias).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o711)).unwrap();
    assert_eq!(
        check_socket(&path).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
}

#[test]
fn manifest_registers_the_binary_for_one_extension() {
    let path = Path::new("/Applications/Hex Test.app/Contents/MacOS/hex");
    let extension = "abcdefghijklmnopabcdefghijklmnop";
    let manifest: serde_json::Value =
        serde_json::from_str(&native_host_manifest_json(path, extension)).unwrap();
    assert_eq!(
        manifest,
        serde_json::json!({
            "name": "com.anomaly.hex.chrome_bridge",
            "description": "Hex Chrome bridge",
            "path": "/Applications/Hex Test.app/Contents/MacOS/hex",
            "type": "stdio",
            "allowed_origins": ["chrome-extension://abcdefghijklmnopabcdefghijklmnop/"],
        })
    );
}

#[test]
fn server_and_native_host_round_trip_without_starting_hex() {
    let dir = TestDirectory::new();
    let path = dir.socket();
    let server = ChromeBridgeServer::bind(Some(&path)).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert!(!server.is_connected());
    assert!(ChromeBridgeServer::bind(Some(&path)).is_err());

    // Cargo also builds its un-hashed binary for the integration test targets.
    let binary = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("hex");
    let mut host = NativeHost(
        crate::desktop::background_process::command(binary)
            .arg("chrome-host")
            .arg("--socket")
            .arg(&path)
            .env(
                "HEX_APPLICATION_SUPPORT_DIR",
                dir.0.join("application-data"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let host = &mut host.0;
    let mut input = host.stdin.take().unwrap();
    let mut output = host.stdout.take().unwrap();
    // The debug executable can take several seconds to launch under parallel tests.
    let deadline = Instant::now() + Duration::from_secs(15);
    while !server.is_connected() {
        if let Some(status) = host.try_wait().unwrap() {
            panic!("native host exited before connecting: {status}");
        }
        assert!(Instant::now() < deadline, "native host did not connect");
        thread::sleep(Duration::from_millis(10));
    }

    let extension = thread::spawn(move || {
        let mut frames = FrameReader::default();
        let request: RequestFrame = frames.receive(&mut output).unwrap().unwrap();
        assert_eq!(request.id, 1);
        assert!(matches!(
            request.request,
            BridgeRequest::ReadSelection { tab_id: Some(42) }
        ));
        let mut response = BridgeReply::status(BridgeStatus::Verified, None);
        response.tab_id = Some(42);
        response.selection = Some("sélection 🦊".to_owned());
        response.receipt = Some("single-use".to_owned());
        reply(&mut input, request.id, response);

        let request: RequestFrame = frames.receive(&mut output).unwrap().unwrap();
        assert_eq!(request.id, 2);
        let BridgeRequest::ReplaceSelection {
            tab_id,
            receipt,
            text,
        } = request.request
        else {
            panic!("expected replacement");
        };
        assert_eq!(tab_id, 42);
        assert_eq!(receipt, "single-use");
        assert_eq!(text, "modifié ✓");
        reply(
            &mut input,
            request.id,
            BridgeReply::status(BridgeStatus::Verified, None),
        );

        // Keep the Chrome side of stdin open while the listener drops.
        assert!(
            frames
                .receive::<RequestFrame>(&mut output)
                .unwrap()
                .is_none()
        );
        input
    });

    let selection = server.read_selection(Some(42));
    assert_eq!(selection.status, BridgeStatus::Verified);
    assert_eq!(selection.selection.as_deref(), Some("sélection 🦊"));
    let replacement = server.replace_selection(42, selection.receipt.unwrap(), "modifié ✓".into());
    assert_eq!(replacement.status, BridgeStatus::Verified);
    drop(server);
    assert!(!path.exists());
    let input = extension.join().unwrap();
    assert!(host.wait().unwrap().success());
    drop(input);
    assert!(!dir.0.join("application-data").exists());
}

#[test]
fn lost_confirmation_is_unverifiable_and_disconnects_the_peer() {
    let dir = TestDirectory::new();
    let server = ChromeBridgeServer::bind(Some(&dir.socket())).unwrap();
    let mut peer = connect(&dir.socket()).unwrap();
    let extension = thread::spawn(move || {
        let request: RequestFrame = FrameReader::default().receive(&mut peer).unwrap().unwrap();
        reply(
            &mut peer,
            request.id + 1,
            BridgeReply::status(BridgeStatus::Verified, None),
        );
    });
    assert_eq!(
        server
            .replace_selection(42, "receipt".into(), "new text".into())
            .status,
        BridgeStatus::Unverifiable
    );
    assert!(!server.is_connected());
    extension.join().unwrap();
}

fn reply(output: impl Write, id: u64, reply: BridgeReply) {
    wire::write_frame(output, &wire::encode(&ResponseFrame { id, reply }).unwrap()).unwrap();
}
