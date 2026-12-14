//! Display-scoped stills for a single Slippy take.
use super::{SCContentFilter, SCShareableContent, SCStreamConfiguration, capture_sck_frame};
use crate::model::RgbaFrame;
use crate::visual::{
    FrameSource,
    encode::{MAX_EDGE, fit},
    ring::SLOT_BYTES,
};
use anyhow::{Result, anyhow, ensure};
use core_graphics::{
    display::CGDisplay,
    window::{create_window_list, kCGNullWindowID, kCGWindowListOptionOnScreenOnly},
};
use objc2::rc::autoreleasepool;

pub struct SckFrameSource {
    display: CGDisplay,
    config: SCStreamConfiguration,
    cached: Option<CachedFilter>,
    size: (u32, u32),
}

// The display is fixed for the lifetime of the source. Compare only window
// IDs on the hot path, without retrieving titles or enumerating SCK objects.
struct CachedFilter {
    filter: SCContentFilter,
    visible: Vec<u32>,
    ordinary_pids: Vec<i32>,
}

impl CachedFilter {
    fn reusable(&self, visible: &[u32]) -> bool {
        if self.visible == visible {
            return true;
        }
        // A new owner may be a password manager. Rebuild for unknown owners,
        // Hex, and every other filtered app (including window-only fallback).
        let windows = crate::windows::raw_windows();
        let ordinary = |id: &u32| {
            windows
                .iter()
                .find(|w| w.id == *id)
                .is_some_and(|w| self.ordinary_pids.contains(&w.pid))
        };
        visible
            .iter()
            .filter(|id| self.visible.binary_search(id).is_err())
            .all(ordinary)
    }
}

impl SckFrameSource {
    /// Sample dimensions for mapping display points and secure-field masks.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn bounds(&self) -> [f64; 4] {
        let b = self.display.bounds();
        [b.origin.x, b.origin.y, b.size.width, b.size.height]
    }

    pub fn new(display_id: u32) -> Result<Self> {
        autoreleasepool(|_| {
            let cg = CGDisplay::new(display_id);
            ensure!(cg.is_active(), "capture display inactive");
            let size = dimensions(&cg);
            ensure!(size.0 > 0 && size.1 > 0, "invalid display geometry");

            let config = SCStreamConfiguration::new()
                .with_width(size.0)
                .with_height(size.1)
                .with_shows_cursor(false);
            Ok(Self {
                display: cg,
                cached: None,
                config,
                size,
            })
        })
    }

    fn filter(&self, visible: Vec<u32>) -> Result<CachedFilter> {
        let display_id = self.display.id;
        let unavailable = |reason: &'static str| {
            tracing::warn!(target: "hex::slippy", reason, "ScreenCaptureKit unavailable");
            anyhow!(reason)
        };
        let content =
            SCShareableContent::get().map_err(|_| unavailable("screen content unavailable"))?;
        let display = content
            .displays()
            .into_iter()
            .find(|d| d.display_id() == display_id)
            .ok_or_else(|| unavailable("capture display unavailable"))?;
        let own_pid = std::process::id() as i32;
        let exclude = |pid, bundle: &str| {
            pid == own_pid || private_bundle(bundle) || bundle == "com.apple.notificationcenterui"
        };
        let apps = content.applications();
        let excluded = apps
            .iter()
            .filter(|app| exclude(app.process_id(), &app.bundle_identifier()))
            .collect::<Vec<_>>();
        let builder = SCContentFilter::create().with_display(&display);
        let builder = if excluded.iter().any(|app| app.process_id() == own_pid) {
            builder.with_excluding_applications(&excluded, &[])
        } else {
            // Accessory processes may appear only as window owners. SCK's app
            // and window filters are alternatives, so carry every exclusion over.
            let windows = content.windows();
            let excluded = windows
                .iter()
                .filter(|window| {
                    window
                        .owning_application()
                        .is_some_and(|app| exclude(app.process_id(), &app.bundle_identifier()))
                })
                .collect::<Vec<_>>();
            builder.with_excluding_windows(&excluded)
        };
        let filter = builder
            .build()
            .map_err(|_| unavailable("capture filter unavailable"))?;
        let ordinary_pids = apps
            .iter()
            .filter(|app| !exclude(app.process_id(), &app.bundle_identifier()))
            .map(|app| app.process_id())
            .collect();
        Ok(CachedFilter {
            filter,
            visible,
            ordinary_pids,
        })
    }
}

pub fn private_bundle(bundle: &str) -> bool {
    let bundle = bundle.to_ascii_lowercase();
    bundle.starts_with("com.agilebits.")
        || bundle.starts_with("com.1password.")
        || bundle.starts_with("com.bitwarden.")
        || bundle == "com.apple.keychainaccess"
        || bundle == "com.apple.passwords"
}

fn dimensions(display: &CGDisplay) -> (u32, u32) {
    let Some(mode) = display.display_mode() else {
        return (0, 0);
    };
    sample_size(mode.pixel_width() as u32, mode.pixel_height() as u32)
}

fn sample_size(w: u32, h: u32) -> (u32, u32) {
    let (w, h) = fit(w, h, MAX_EDGE, SLOT_BYTES);
    (w & !1, h & !1)
}

// Keep the coordinate system used for masks and marks even when SCK rounds
// a dimension. Nearest-neighbor sampling never blends unmasked pixels.
fn normalize(frame: RgbaFrame, (w, h): (u32, u32)) -> Option<RgbaFrame> {
    let (sw, sh) = (frame.width, frame.height);
    if sw.min(sh) == 0 || frame.rgba.is_empty() || sw.abs_diff(w) > 2 || sh.abs_diff(h) > 2 {
        return None;
    }
    if (sw, sh) == (w, h) {
        return Some(frame);
    }
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let row = ((2 * y + 1) * sh / (2 * h)) * sw;
        for x in 0..w {
            let i = ((row + (2 * x + 1) * sw / (2 * w)) * 4) as usize;
            rgba.extend_from_slice(&frame.rgba[i..i + 4]);
        }
    }
    Some(RgbaFrame::new(frame.t_ms, w, h, rgba))
}

impl FrameSource for SckFrameSource {
    fn frame(&mut self, t_ms: u64) -> Option<RgbaFrame> {
        let frame = autoreleasepool(|_| {
            if !self.display.is_active() || dimensions(&self.display) != self.size {
                return None;
            }
            let ids = create_window_list(kCGWindowListOptionOnScreenOnly, kCGNullWindowID)?;
            let mut visible: Vec<_> = ids.iter().map(|id| *id).collect();
            visible.sort_unstable();
            if let Some(cached) = &mut self.cached
                && cached.reusable(&visible)
            {
                cached.visible = visible;
            } else {
                self.cached = Some(self.filter(visible).ok()?);
            }
            let filter = &self.cached.as_ref()?.filter;
            normalize(capture_sck_frame(filter, &self.config, t_ms)?, self.size)
        });
        if frame.is_none() {
            self.cached = None;
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn even_dimensions_and_small_sck_rounding_keep_the_mask_grid() {
        for (w, h) in [(3024, 1964), (2560, 1664)] {
            let (x, y) = sample_size(w, h);
            assert_eq!((x % 2, y % 2), (0, 0));
            assert!(x * y * 4 <= SLOT_BYTES as u32 && x <= MAX_EDGE);
        }
        let frame = |w, h| RgbaFrame::new(37, w, h, vec![255; (w * h * 4) as usize]);
        for (w, h) in [(10, 8), (9, 10), (12, 7)] {
            let f = normalize(frame(w, h), (10, 8)).unwrap();
            assert_eq!((f.t_ms, f.width, f.height, f.rgba.len()), (37, 10, 8, 320));
        }
        assert!(normalize(frame(0, 8), (10, 8)).is_none());
        assert!(normalize(frame(10, 12), (10, 8)).is_none());
    }
}
