//! Where the user left the open chat and how big they made it, in
//! `slippy-hud-layout.json` in Hex's data folder, owner-only and replaced
//! whole. Window geometry isn't a setting, so it stays out of
//! `settings.json` and `hex settings`. A missing or damaged file loads as
//! the default layout; the view clamps whatever loads to the display.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

const FILE: &str = "slippy-hud-layout.json";

/// The moved panel's top-left inside the stage, and the chosen width and
/// thread height. `None` keeps the default for that part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct SavedLayout {
    pub(super) x: Option<f32>,
    pub(super) y: Option<f32>,
    pub(super) w: Option<f32>,
    pub(super) h: Option<f32>,
}

impl SavedLayout {
    pub(super) fn pos(self) -> Option<[f32; 2]> {
        Some([self.x?, self.y?])
    }

    /// Drops any value that is not a finite, non-negative number, and a
    /// position missing either coordinate.
    fn sanitized(self) -> Self {
        let keep = |v: Option<f32>| v.filter(|v| v.is_finite() && *v >= 0.0);
        let (x, y) = match (keep(self.x), keep(self.y)) {
            (Some(x), Some(y)) => (Some(x), Some(y)),
            _ => (None, None),
        };
        Self {
            x,
            y,
            w: keep(self.w),
            h: keep(self.h),
        }
    }
}

pub(super) fn load() -> SavedLayout {
    crate::app_paths::support_dir().map_or_else(|_| SavedLayout::default(), |dir| load_at(&dir))
}

pub(super) fn save(layout: SavedLayout) {
    let Ok(dir) = crate::app_paths::support_dir() else {
        return;
    };
    if let Err(error) = save_at(&dir, layout) {
        tracing::warn!(%error, "could not save the Slippy chat's position");
    }
}

fn load_at(dir: &Path) -> SavedLayout {
    fs::read_to_string(dir.join(FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<SavedLayout>(&text).ok())
        .unwrap_or_default()
        .sanitized()
}

fn save_at(dir: &Path, layout: SavedLayout) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let temporary = dir.join(format!(".{FILE}.tmp"));
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&temporary)?;
    serde_json::to_writer(&mut file, &layout.sanitized())?;
    writeln!(file)?;
    drop(file);
    fs::rename(temporary, dir.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hex-slippy-layout-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_layout_round_trips_owner_only() {
        let dir = temp("round-trip");
        assert_eq!(load_at(&dir), SavedLayout::default());
        let moved = SavedLayout {
            x: Some(120.5),
            y: Some(40.0),
            w: Some(468.0),
            h: None,
        };
        save_at(&dir, SavedLayout::default()).unwrap();
        save_at(&dir, moved).unwrap();
        assert_eq!(load_at(&dir), moved);
        assert_eq!(load_at(&dir).pos(), Some([120.5, 40.0]));
        assert!(!dir.join(format!(".{FILE}.tmp")).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(FILE)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_damaged_layout_loads_as_the_default() {
        let dir = temp("damaged");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        for text in ["", "not json", "42", r#"{"x": "left"}"#] {
            fs::write(&file, text).unwrap();
            assert_eq!(load_at(&dir), SavedLayout::default(), "{text}");
        }
        // Negative, overflowing and half-given values drop on their own.
        fs::write(
            &file,
            r#"{"x": -4, "y": 10, "w": 1e39, "h": 300, "extra": true}"#,
        )
        .unwrap();
        assert_eq!(
            load_at(&dir),
            SavedLayout {
                h: Some(300.0),
                ..SavedLayout::default()
            }
        );
        fs::write(&file, r#"{"x": 12, "w": -1}"#).unwrap();
        assert_eq!(load_at(&dir), SavedLayout::default());
        // A non-finite value never reaches the disk either.
        let bad = SavedLayout {
            x: Some(f32::NAN),
            y: Some(5.0),
            w: Some(f32::INFINITY),
            h: Some(200.0),
        };
        save_at(&dir, bad).unwrap();
        assert_eq!(
            load_at(&dir),
            SavedLayout {
                h: Some(200.0),
                ..SavedLayout::default()
            }
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
