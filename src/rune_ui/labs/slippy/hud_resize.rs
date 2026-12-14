//! The single-conversation panel's size, for this session only. Its right
//! edge sits on the screen's right margin and it is centred vertically, so
//! its left edge and corners resize it, and a top or bottom edge moves
//! twice as far as the pointer would on its own (both edges move).
use std::cell::Cell;

use rune::{Cursor, Drag, El, Phase, Tx, el};

use super::super::hud_view::HudState;
use super::{SlippyHud, hud_insets};
use crate::rune_ui::controls::MODAL;

const PANEL_W: f32 = 368.0;
pub(in crate::rune_ui::labs::slippy) const SCROLL_MAX_H: f32 = 440.0;
const MIN_W: f32 = 320.0;
const MAX_W: f32 = 680.0;
const MIN_H: f32 = 240.0;
const MAX_H: f32 = 720.0;
/// The composer, the capture panel under the card and their gaps.
const CHROME_H: f32 = 132.0;
/// Room left of the widest panel so the screen never fills with it.
const SIDE_ROOM: f32 = 48.0;
const EDGE: f32 = 8.0;
const STRIP: f32 = 6.0;
const CORNER: f32 = 14.0;
/// Keeps the top strip clear of the ✕ in the top-right corner.
const CLOSE_CLEARANCE: f32 = 44.0;

#[derive(Default)]
pub(in crate::rune_ui::labs::slippy) struct PanelSize {
    w: Option<f32>,
    h: Option<f32>,
    start: Option<Start>,
    /// The conversation viewport's height last frame, where a height drag starts.
    pub viewport: Cell<Option<f32>>,
}

#[derive(Clone, Copy)]
struct Start {
    saved: (Option<f32>, Option<f32>),
    w: f32,
    h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::rune_ui::labs::slippy) enum Edge {
    W,
    Nw,
    Sw,
    N,
    S,
}

impl Edge {
    const ALL: [Edge; 5] = [Edge::N, Edge::S, Edge::W, Edge::Nw, Edge::Sw];

    fn key(self) -> &'static str {
        match self {
            Edge::W => "resize-w",
            Edge::Nw => "resize-nw",
            Edge::Sw => "resize-sw",
            Edge::N => "resize-n",
            Edge::S => "resize-s",
        }
    }

    fn cursor(self) -> Cursor {
        match self {
            Edge::W => Cursor::ResizeEw,
            Edge::Nw => Cursor::ResizeNwse,
            Edge::Sw => Cursor::ResizeNesw,
            Edge::N | Edge::S => Cursor::ResizeNs,
        }
    }

    /// Width change per point of pointer travel right, and height change
    /// per point down.
    fn gain(self) -> (f32, f32) {
        match self {
            Edge::W => (-1.0, 0.0),
            Edge::Nw => (-1.0, -2.0),
            Edge::Sw => (-1.0, 2.0),
            Edge::N => (0.0, -2.0),
            Edge::S => (0.0, 2.0),
        }
    }

    fn place(self, el: El) -> El {
        let (z, c) = (Some(0.0), Some(CORNER));
        match self {
            Edge::W => el.pin(z, c, None, c).w(EDGE),
            Edge::Nw => el.pin(z, z, None, None).size(CORNER, CORNER),
            Edge::Sw => el.pin(z, None, None, z).size(CORNER, CORNER),
            Edge::N => el.pin(c, z, Some(CLOSE_CLEARANCE), None).h(STRIP),
            Edge::S => el.pin(c, None, c, z).h(STRIP),
        }
    }
}

impl SlippyHud {
    pub(in crate::rune_ui::labs::slippy) fn panel_width(&self) -> f32 {
        self.size.w.unwrap_or(PANEL_W)
    }

    /// The conversation's fixed height once someone has dragged it.
    pub(in crate::rune_ui::labs::slippy) fn scroll_height(&self) -> Option<f32> {
        self.size.h
    }

    pub(in crate::rune_ui::labs::slippy) fn bubble_max_w(&self) -> f32 {
        (self.panel_width() - 92.0).max(220.0)
    }

    fn size_bounds(&self) -> (f32, f32) {
        let display = self.capture.display.or_else(|| {
            self.display_id
                .filter(|_| !self.fixture)
                .and_then(hud_insets::display_by_id)
        });
        let Some(display) = display else {
            return (MAX_W, MAX_H);
        };
        let [.., w, h] = display.frame.map(|v| v as f32);
        let i = &self.insets;
        let room_w = w - i.left - i.right - 2.0 * MODAL.margin - SIDE_ROOM;
        let room_h = h - i.top - i.bottom - 2.0 * MODAL.margin - CHROME_H;
        (room_w.clamp(MIN_W, MAX_W), room_h.clamp(MIN_H, MAX_H))
    }

    pub(in crate::rune_ui::labs::slippy) fn resize(&mut self, edge: Edge, drag: &Drag) {
        if drag.phase == Phase::Down {
            let h = self.size.h.or(self.size.viewport.get());
            self.size.start = Some(Start {
                saved: (self.size.w, self.size.h),
                w: self.panel_width(),
                h: h.unwrap_or(SCROLL_MAX_H),
            });
        }
        let Some(start) = self.size.start else { return };
        if drag.phase == Phase::Up {
            self.size.start = None;
            if drag.cancelled() {
                (self.size.w, self.size.h) = start.saved;
                return;
            }
        }
        let (gw, gh) = edge.gain();
        let (max_w, max_h) = self.size_bounds();
        if gw != 0.0 {
            self.size.w = Some((start.w + gw * drag.dx).clamp(MIN_W, max_w));
        }
        if gh != 0.0 {
            // A short thread never jumps to the minimum on the first move.
            let min_h = MIN_H.min(start.h);
            self.size.h = Some((start.h + gh * drag.dy).clamp(min_h, max_h.max(min_h)));
        }
    }
}

/// Invisible strips on the panel's free edges. Only the cursor shows them.
pub(in crate::rune_ui::labs::slippy) fn handles<S: 'static>(
    state: HudState<S>,
) -> impl Iterator<Item = El> {
    Edge::ALL.into_iter().map(move |edge| {
        edge.place(el().key(edge.key()))
            .cursor(edge.cursor())
            .a11y_hidden()
            .on_drag(move |model: &mut S, drag: &mut Drag, tx: &mut Tx| {
                state(model).resize(edge, drag);
                tx.instant();
            })
    })
}
