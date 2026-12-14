//! Display-scoped stills for a single Slippy take.
use super::{SCContentFilter, SCShareableContent, SCStreamConfiguration, capture_sck_frame};
use crate::model::RgbaFrame;
use crate::visual::{
    FrameSource,
    encode::{MAX_EDGE, fit},
    ring::SLOT_BYTES,
};
use anyhow::{Context, Result, ensure};
use core_graphics::display::CGDisplay;

pub struct SckFrameSource {
    display: CGDisplay,
    filter: SCContentFilter,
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
        let content = SCShareableContent::get()
            .ok()
            .context("screen content unavailable")?;
        let display = content
            .displays()
            .into_iter()
            .find(|d| d.display_id() == display_id)
            .context("capture display unavailable")?;
        let cg = CGDisplay::new(display_id);
        ensure!(cg.is_active(), "capture display inactive");
        let size = dimensions(&cg);
        ensure!(size.0 > 0 && size.1 > 0, "invalid display geometry");

        // The hit test looks through every Hex window, including windows
        // opened after this filter was built. Never add window exceptions.
        let own_pid = std::process::id() as i32;
        let apps = content.applications();
        let excluded = apps
            .iter()
            .filter(|app| {
                app.process_id() == own_pid
                    || private_bundle(&app.bundle_identifier())
                    || app.bundle_identifier() == "com.apple.notificationcenterui"
            })
            .collect::<Vec<_>>();
        ensure!(
            excluded.iter().any(|app| app.process_id() == own_pid),
            "Hex application unavailable"
        );
        let filter = SCContentFilter::create()
            .with_display(&display)
            .with_excluding_applications(&excluded, &[])
            .build()
            .ok()
            .context("capture filter unavailable")?;
        let config = SCStreamConfiguration::new()
            .with_width(size.0)
            .with_height(size.1)
            .with_shows_cursor(false);
        Ok(Self {
            display: cg,
            filter,
            config,
            size,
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
        capture_sck_frame(&self.filter, &self.config, t_ms)
            .filter(|f| (f.width, f.height) == self.size)
    }
}
