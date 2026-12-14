//! Display-scoped stills for a single Slippy take.
use super::{SCContentFilter, SCShareableContent, SCStreamConfiguration, capture_sck_frame};
use crate::model::RgbaFrame;
use crate::visual::{
    FrameSource,
    encode::{MAX_EDGE, fit},
    ring::SLOT_BYTES,
};
use anyhow::{Result, anyhow, ensure};
use core_graphics::display::CGDisplay;

pub struct SckFrameSource {
    display: CGDisplay,
    config: SCStreamConfiguration,
    size: (u32, u32),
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
            config,
            size,
        })
    }

    // A walkthrough can stay armed indefinitely. Refresh the exclusion list
    // for each still so a newly opened password manager or Hex window is
    // excluded even when only window-based filtering is available.
    fn filter(&self) -> Result<SCContentFilter> {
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
        builder
            .build()
            .map_err(|_| unavailable("capture filter unavailable"))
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
    fit(
        mode.pixel_width() as u32,
        mode.pixel_height() as u32,
        MAX_EDGE,
        SLOT_BYTES,
    )
}

impl FrameSource for SckFrameSource {
    fn frame(&mut self, t_ms: u64) -> Option<RgbaFrame> {
        if !self.display.is_active() || dimensions(&self.display) != self.size {
            return None;
        }
        capture_sck_frame(&self.filter().ok()?, &self.config, t_ms)
            .filter(|f| (f.width, f.height) == self.size)
    }
}
