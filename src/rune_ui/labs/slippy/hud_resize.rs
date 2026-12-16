//! Until the user moves it, the chat stays right-aligned and vertically
//! centred, so a vertical resize changes its height by twice the pointer
//! travel. Once moved, it sits where it was dropped and a resize keeps the
//! opposite edge still. Only the grip in the top-left corner moves it, and
//! where it was left and its size outlive closing and restarting Hex.
use std::cell::Cell;

use rune::{Cursor, Cx, Drag, El, Phase, Tx, el};

use super::super::{hud_tasks_view::scroll_key, hud_view::HudState};
use super::{HudMode, SlippyHud};
use crate::rune_ui::controls::MODAL;

#[path = "hud_layout.rs"]
mod layout;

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
/// Keeps the top and left strips clear of the ✕ in the top-right corner
/// and the grip in the top-left.
const CLOSE_CLEARANCE: f32 = 44.0;

#[derive(Default)]
pub(in crate::rune_ui::labs::slippy) struct PanelSize {
    w: Option<f32>,
    h: Option<f32>,
    start: Option<Start>,
    bounds: Cell<Option<(f32, f32)>>,
    viewport: Cell<Option<f32>>,
    /// The top-left the user dragged the panel to, inside the stage.
    pos: Option<[f32; 2]>,
    moving: Option<Move>,
    /// The stage's size and window origin, and the panel's last window rect.
    room: Cell<Option<(f32, f32)>>,
    origin: Cell<[f32; 2]>,
    panel: Cell<Option<[f32; 4]>>,
}

impl PanelSize {
    /// The layout saved when Hex last ran, kept to the sizes a panel can take.
    pub(in crate::rune_ui::labs::slippy) fn restored() -> Self {
        let saved = layout::load();
        Self {
            w: saved.w.map(|w| w.clamp(MIN_W, MAX_W)),
            h: saved.h.map(|h| h.min(MAX_H)),
            pos: saved.pos(),
            ..Self::default()
        }
    }

    fn saved(&self) -> layout::SavedLayout {
        layout::SavedLayout {
            x: self.pos.map(|[x, _]| x),
            y: self.pos.map(|[_, y]| y),
            w: self.w,
            h: self.h,
        }
    }
}

#[derive(Clone, Copy)]
struct Start {
    saved: (Option<f32>, Option<f32>),
    pos: Option<[f32; 2]>,
    w: f32,
    h: f32,
}

#[derive(Clone, Copy)]
struct Move {
    saved: Option<[f32; 2]>,
    from: [f32; 2],
    moved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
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
    /// per point down. A centred panel grows at both ends.
    fn gain(self, centred: bool) -> (f32, f32) {
        let v = if centred { 2.0 } else { 1.0 };
        match self {
            Edge::W => (-1.0, 0.0),
            Edge::Nw => (-1.0, -v),
            Edge::Sw => (-1.0, v),
            Edge::N => (0.0, -v),
            Edge::S => (0.0, v),
        }
    }

    fn place(self, el: El) -> El {
        let (z, c) = (Some(0.0), Some(CORNER));
        match self {
            Edge::W => el.pin(z, Some(CLOSE_CLEARANCE), None, c).w(EDGE),
            Edge::Nw => el.pin(z, z, None, None).size(CORNER, CORNER),
            Edge::Sw => el.pin(z, None, None, z).size(CORNER, CORNER),
            Edge::N => el
                .pin(Some(CLOSE_CLEARANCE), z, Some(CLOSE_CLEARANCE), None)
                .h(STRIP),
            Edge::S => el.pin(c, None, c, z).h(STRIP),
        }
    }
}

impl SlippyHud {
    // Clamp the rendered size without losing the user's choice on a larger screen.
    pub(in crate::rune_ui::labs::slippy) fn measure_panel<S>(&self, cx: &Cx<S>) {
        let (w, h) = cx.window_size();
        let i = &self.insets;
        let room_w = w - i.left - i.right - 2.0 * MODAL.margin;
        let room_h = h - i.top - i.bottom - 2.0 * MODAL.margin;
        let max_w = (room_w - SIDE_ROOM)
            .clamp(MIN_W, MAX_W)
            .min(room_w.max(0.0));
        let max_h = (room_h - CHROME_H).clamp(0.0, MAX_H);
        self.size.bounds.set(Some((max_w, max_h)));
        self.size.room.set(Some((room_w.max(0.0), room_h.max(0.0))));
        self.size
            .origin
            .set([i.left + MODAL.margin, i.top + MODAL.margin]);
        if self.mode == HudMode::Interactive {
            let key = scroll_key(self);
            self.size.viewport.set(cx.layout_size(&key).map(|[_, h]| h));
            let panel = cx
                .window_layout("slippy-hud-column")
                .or_else(|| cx.window_layout("slippy-hud-thread"));
            self.size.panel.set(panel);
        }
    }

    /// Where the moved chat sits inside the stage, kept wholly on it as the
    /// panel grows or the display shrinks. `None` while it rests centred.
    pub(in crate::rune_ui::labs::slippy) fn panel_pos(&self) -> Option<[f32; 2]> {
        (self.mode == HudMode::Interactive)
            .then_some(self.size.pos)
            .flatten()
            .map(|pos| self.clamp_pos(pos))
    }

    pub(in crate::rune_ui::labs::slippy) fn dragging_panel(&self) -> bool {
        self.size.moving.is_some_and(|m| m.moved)
    }

    fn clamp_pos(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let Some((room_w, room_h)) = self.size.room.get() else {
            return [x, y];
        };
        let h = self.size.panel.get().map_or(0.0, |[.., h]| h);
        [
            x.clamp(0.0, (room_w - self.panel_width()).max(0.0)),
            y.clamp(0.0, (room_h - h).max(0.0)),
        ]
    }

    /// The panel's top-left inside the stage, wherever it rests now.
    pub(super) fn card_left(&self) -> f32 {
        self.size.origin.get()[0]
            + self.panel_pos().map_or_else(
                || {
                    self.size
                        .room
                        .get()
                        .map_or(0., |(w, _)| w - self.panel_width())
                },
                |pos| pos[0],
            )
    }
    pub(super) fn fixture_left(&mut self) {
        self.size.pos = Some([0., 128.]);
    }
    fn current_pos(&self) -> Option<[f32; 2]> {
        let [ox, oy] = self.size.origin.get();
        self.panel_pos()
            .or_else(|| self.size.panel.get().map(|[x, y, ..]| [x - ox, y - oy]))
    }

    /// Writes the layout down once a move or resize lands. Fixtures never
    /// touch the user's data folder.
    fn persist(&self) {
        if !self.fixture {
            layout::save(self.size.saved());
        }
    }

    /// Follows the pointer 1:1. A press that never moves leaves a centred
    /// panel centred, a cancelled drag puts it back, and a double-click
    /// returns it to its centred spot.
    fn move_panel(&mut self, drag: &Drag) {
        if drag.phase == Phase::Down {
            self.size.moving = self.current_pos().map(|from| Move {
                saved: self.size.pos,
                from,
                moved: false,
            });
            return;
        }
        let Some(mut m) = self.size.moving else {
            return;
        };
        if drag.phase == Phase::Up {
            self.size.moving = None;
            if drag.cancelled() {
                self.size.pos = m.saved;
                return;
            }
            if drag.clicks == 2 && !m.moved {
                if self.size.pos.take().is_some() {
                    self.persist();
                }
                return;
            }
        }
        if drag.dx == 0.0 && drag.dy == 0.0 && !m.moved {
            return;
        }
        m.moved = true;
        if drag.phase != Phase::Up {
            self.size.moving = Some(m);
        }
        let [x, y] = m.from;
        self.size.pos = Some(self.clamp_pos([x + drag.dx, y + drag.dy]));
        if drag.phase == Phase::Up && self.size.pos != m.saved {
            self.persist();
        }
    }

    pub(in crate::rune_ui::labs::slippy) fn panel_width(&self) -> f32 {
        self.size.w.unwrap_or(PANEL_W).min(self.size_bounds().0)
    }

    pub(in crate::rune_ui::labs::slippy) fn scroll_height(&self) -> Option<f32> {
        self.size
            .h
            .or_else(|| super::rail::visible(self).then_some(272.))
            .map(|h| h.min(self.size_bounds().1))
    }

    pub(in crate::rune_ui::labs::slippy) fn bubble_max_w(&self) -> f32 {
        (self.panel_width() - 92.0).max(220.0)
    }

    fn size_bounds(&self) -> (f32, f32) {
        self.size.bounds.get().unwrap_or((MAX_W, MAX_H))
    }

    fn resize(&mut self, edge: Edge, drag: &Drag) {
        if drag.phase == Phase::Down {
            let h = self.size.viewport.get().or_else(|| self.scroll_height());
            self.size.start = Some(Start {
                saved: (self.size.w, self.size.h),
                pos: self.panel_pos(),
                w: self.panel_width(),
                h: h.unwrap_or(SCROLL_MAX_H),
            });
        }
        let Some(start) = self.size.start else { return };
        if drag.phase == Phase::Up {
            self.size.start = None;
            if drag.cancelled() || (drag.dx == 0.0 && drag.dy == 0.0) {
                (self.size.w, self.size.h) = start.saved;
                if start.pos.is_some() {
                    self.size.pos = start.pos;
                }
                return;
            }
        }
        let (gw, gh) = edge.gain(start.pos.is_none());
        let (max_w, max_h) = self.size_bounds();
        let (mut w, mut h) = (start.w, start.h);
        if gw != 0.0 {
            w = (start.w + gw * drag.dx).clamp(MIN_W.min(max_w), max_w);
            self.size.w = Some(w);
        }
        if gh != 0.0 {
            // A short thread never jumps to the minimum on the first move.
            let min_h = MIN_H.min(start.h).min(max_h);
            h = (start.h + gh * drag.dy).clamp(min_h, max_h);
            self.size.h = Some(h);
        }
        // A moved panel keeps its right edge, and the edge across from the
        // one dragged, where they were.
        if let Some([x, y]) = start.pos {
            let top = matches!(edge, Edge::N | Edge::Nw);
            let x = x + start.w - w;
            let y = if top { y + start.h - h } else { y };
            self.size.pos = Some([x.max(0.0), y.max(0.0)]);
        }
        if drag.phase == Phase::Up {
            self.persist();
        }
    }
}

/// Makes `grip` the one surface that moves the chat and the capture panel
/// under it. They move together.
pub(in crate::rune_ui::labs::slippy) fn grip<S: 'static>(
    hud: &SlippyHud,
    grip: El,
    state: HudState<S>,
) -> El {
    let cursor = if hud.dragging_panel() {
        Cursor::Grabbing
    } else {
        Cursor::Grab
    };
    grip.cursor(cursor)
        .on_drag(move |model: &mut S, drag: &mut Drag, tx: &mut Tx| {
            state(model).move_panel(drag);
            tx.instant();
        })
}

/// Puts the chat's stack on the stage: right-aligned and centred until the
/// user moves it, then where they left it.
pub(in crate::rune_ui::labs::slippy) fn place(hud: &SlippyHud, stage: El, panel: El) -> El {
    match hud.panel_pos() {
        Some([x, y]) => {
            let room_h = hud.size.room.get().map_or(f32::MAX, |(_, h)| h);
            stage.child(panel.absolute(x, y).max_h(room_h))
        }
        None => stage.justify_end().center_y().child(panel),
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
