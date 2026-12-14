//! RAM-only visual evidence. All times are milliseconds on one capture clock.
//! View identities are assigned by the host after verification, never inferred
//! from pixel similarity. A return to an earlier app starts a new view.
pub mod align;
pub mod encode;
pub mod motion;
pub mod render;
pub mod ring;

use crate::model::RgbaFrame;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewId(pub u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pin(pub u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Hold,
    Walk,
}

/// Constructed on the capture worker, once per display/exclusion generation.
pub trait FrameSource {
    fn frame(&mut self, t_ms: u64) -> Option<RgbaFrame>;
}
