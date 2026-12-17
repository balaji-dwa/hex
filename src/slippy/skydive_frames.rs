//! Lightweight 15 FPS loopback frame streamer for Skydive Lab.
//!
//! Fetches raw JPEG/PNG bytes from `GET /api/skydive-lab/frame` using `ETag` /
//! `304 Not Modified` so unchanged frames cost 0 bytes and new Chrome screencast
//! frames decode off the UI thread directly into RGBA pixels.

use std::io::Read as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FRAME_POLL_INTERVAL: Duration = Duration::from_millis(65);
const ERROR_BACKOFF: Duration = Duration::from_millis(400);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_FRAME_BYTES: u64 = 8 * 1024 * 1024;

pub(crate) struct DecodedFrame {
    pub(crate) seq: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
}

pub(crate) struct FrameStream {
    latest: Arc<Mutex<Option<DecodedFrame>>>,
    stop: Arc<AtomicBool>,
}

impl FrameStream {
    pub(crate) fn start(origin: String, wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        let latest = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let latest_bg = Arc::clone(&latest);
        let stop_bg = Arc::clone(&stop);
        let _ = std::thread::Builder::new()
            .name("skydive-frames".into())
            .spawn(move || run_frame_loop(origin, latest_bg, stop_bg, wake));
        Self { latest, stop }
    }

    pub(crate) fn take_newer(&self, seen_seq: u64) -> Option<DecodedFrame> {
        let mut guard = self.latest.lock().ok()?;
        let newer = guard.as_ref().is_some_and(|frame| frame.seq > seen_seq);
        if newer { guard.take() } else { None }
    }
}

impl Drop for FrameStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn run_frame_loop(
    origin: String,
    latest: Arc<Mutex<Option<DecodedFrame>>>,
    stop: Arc<AtomicBool>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let agent = crate::net::loopback_agent(|config| {
        config
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
    });
    let url = format!("{origin}/api/skydive-lab/frame");
    let mut last_etag: Option<String> = None;
    let mut seq = 0_u64;

    while !stop.load(Ordering::Acquire) {
        let mut req = agent.get(&url);
        if let Some(etag) = last_etag.as_deref() {
            req = req.header("If-None-Match", etag);
        }
        match req.call() {
            Ok(response) => {
                let status = response.status().as_u16();
                if status == 304 || status == 204 {
                    std::thread::sleep(FRAME_POLL_INTERVAL);
                    continue;
                }
                if status != 200 {
                    std::thread::sleep(ERROR_BACKOFF);
                    continue;
                }
                let etag = response
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let content_type = response
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("image/jpeg")
                    .to_ascii_lowercase();
                let mut bytes = Vec::new();
                if response
                    .into_body()
                    .into_reader()
                    .take(MAX_FRAME_BYTES)
                    .read_to_end(&mut bytes)
                    .is_err()
                    || bytes.is_empty()
                {
                    std::thread::sleep(ERROR_BACKOFF);
                    continue;
                }
                if let Some((width, height, rgba)) = decode_frame_rgba(&bytes, &content_type) {
                    seq = seq.wrapping_add(1);
                    if let Ok(mut guard) = latest.lock() {
                        *guard = Some(DecodedFrame {
                            seq,
                            width,
                            height,
                            rgba,
                        });
                    }
                    last_etag = etag;
                    if let Some(wake) = &wake {
                        wake();
                    }
                }
                std::thread::sleep(FRAME_POLL_INTERVAL);
            }
            Err(_) => {
                last_etag = None;
                std::thread::sleep(ERROR_BACKOFF);
            }
        }
    }
}

pub(crate) fn decode_frame_rgba(bytes: &[u8], content_type: &str) -> Option<(u32, u32, Vec<u8>)> {
    if content_type.contains("jpeg") || content_type.contains("jpg") {
        let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).ok()?;
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        return Some((w, h, rgba.into_raw()));
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &[r, g, b] in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &[g, a] in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[g, g, g, a]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };
    Some((info.width, info.height, rgba))
}
