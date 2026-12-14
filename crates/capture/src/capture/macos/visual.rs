//! One generation lives on a single worker. Rebuild on display configuration
//! or overlay identity changes. No recording or helper lifecycle is involved.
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

    pub fn new(display_id: u32, overlays: &[u32]) -> Result<Self> {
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

        // SCK's app exclusions and window exclusions are mutually exclusive.
        // Exclude overlay owners, except their known non-overlay windows, so
        // newly appearing Notification Center windows are also filtered out.
        let windows = content.windows();
        let mut owners = Vec::new();
        for id in overlays {
            let app = windows
                .iter()
                .find(|w| w.window_id() == *id)
                .and_then(|w| w.owning_application())
                .context("overlay not registered")?;
            owners.push(app.process_id());
        }
        let apps = content.applications();
        let excluded = apps
            .iter()
            .filter(|app| {
                owners.contains(&app.process_id())
                    || private_bundle(&app.bundle_identifier())
                    || app.bundle_identifier() == "com.apple.notificationcenterui"
            })
            .collect::<Vec<_>>();
        ensure!(
            owners
                .iter()
                .all(|pid| excluded.iter().any(|a| a.process_id() == *pid)),
            "overlay owner unavailable"
        );
        let exceptions = windows
            .iter()
            .filter(|w| {
                !overlays.contains(&w.window_id())
                    && w.owning_application().is_some_and(|a| {
                        owners.contains(&a.process_id())
                            && a.bundle_identifier() != "com.apple.notificationcenterui"
                    })
            })
            .collect::<Vec<_>>();
        let filter = SCContentFilter::create()
            .with_display(&display)
            .with_excluding_applications(&excluded, &exceptions)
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
