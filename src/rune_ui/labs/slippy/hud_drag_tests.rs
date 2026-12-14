//! Moving the open chat by its grip, and how a move meets resizing,
//! cancelling, closing and a smaller display.

use super::*;
use rune::Cursor;

fn grip_at(rt: &Runtime<SlippyHud>) -> (f32, f32) {
    rt.find("drag-handle")
        .expect("the open chat shows its grip")
}

/// Presses at `at`, moves by `(dx, dy)` over two frames and releases,
/// checking the chat and its capture panel follow the pointer each frame
/// and the cursor grabs.
fn move_stack(rt: &mut Runtime<SlippyHud>, (x, y): (f32, f32), dx: f32, dy: f32) {
    rt.frame(0.);
    rt.frame(0.);
    let chat = rect(rt, "slippy-hud-thread");
    let bar = rect(rt, "recording");
    rt.pointer_move(x, y);
    rt.frame(0.);
    assert_eq!(rt.cursor(), Cursor::Grab);
    rt.pointer_down(x, y);
    rt.frame(0.);
    for f in [0.5, 1.] {
        rt.pointer_move(x + dx * f, y + dy * f);
        rt.frame(0.);
        assert!(rt.state.dragging_panel());
        assert_eq!(rt.cursor(), Cursor::Grabbing);
        for (key, [l, t, w, h]) in [("slippy-hud-thread", chat), ("recording", bar)] {
            assert_eq!(
                rect(rt, key),
                [l + dx * f, t + dy * f, w, h],
                "{key} at {f}"
            );
        }
    }
    rt.pointer_up(x + dx, y + dy);
    rt.frame(0.);
    assert!(!rt.state.dragging_panel());
    assert_eq!(rt.cursor(), Cursor::Grab);
}

/// Moves the stack by its grip, wherever the grip is now.
fn move_by_grip(rt: &mut Runtime<SlippyHud>, dx: f32, dy: f32) {
    rt.frame(0.);
    rt.frame(0.);
    let at = grip_at(rt);
    move_stack(rt, at, dx, dy);
}

/// The stage's left, top, right and bottom edges in window points.
fn stage_room(hud: &SlippyHud) -> [f32; 4] {
    let (m, i) = (MODAL.margin, &hud.insets);
    [
        i.left + m,
        i.top + m,
        SIZE.0 - i.right - m,
        SIZE.1 - i.bottom - m,
    ]
}

#[test]
fn the_grip_sits_in_the_top_left_inset_across_from_close() {
    let rt = runtime("mac-slippy-chat-show", true);
    let [x, y, w, _] = rect(&rt, "slippy-hud-thread");
    let grip = rect(&rt, "drag-handle");
    let close = rect(&rt, "close-chip");
    assert_eq!(grip, [x + 8., y + 8., 28., 28.]);
    assert_eq!([close[1], close[2], close[3]], [grip[1], grip[2], grip[3]]);
    assert_eq!(close[0] + close[2], x + w - 8.);
    let tree = rt.accessibility_json().to_string();
    assert!(tree.contains("\"Move\""), "{tree}");
}

#[test]
fn dragging_the_grip_moves_the_chat_and_its_capture_panel_and_frees_the_ink_beneath() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    rt.update(|hud, _| {
        let frame = [0., 0., f64::from(SIZE.0), f64::from(SIZE.1)];
        hud.capture.display = Some(hud_insets::DisplayMetrics {
            id: 1,
            frame,
            visible: frame,
        });
    });
    assert_eq!(rt.state.panel_pos(), None);
    let [x, y, w, _] = rect(&rt, "slippy-hud-thread");
    let old = [x + w - 20., y + 40.];
    assert!(!rt.state.capture.drawable(old));
    move_by_grip(&mut rt, -400., -60.);
    let chat = rect(&rt, "slippy-hud-thread");
    let bar = rect(&rt, "recording");
    assert_eq!([chat[0], chat[1]], [x - 400., y - 60.]);
    let [left, top, ..] = stage_room(&rt.state);
    assert_eq!(rt.state.panel_pos(), Some([x - 400. - left, y - 60. - top]));
    // Ink avoids the moved panel and reaches the space it left.
    rt.frame(0.);
    assert_eq!(rt.state.capture.chat.get(), Some(chat));
    assert_eq!(rt.state.capture.ribbon.get(), Some(bar));
    assert!(rt.state.capture.drawable(old));
    assert!(!rt.state.capture.drawable([chat[0] + 20., chat[1] + 40.]));
    assert!(!rt.state.capture.drawable([bar[0] + 20., bar[1] + 10.]));
    // Far past any edge, the whole stack stays on the stage.
    let [left, top, right, bottom] = stage_room(&rt.state);
    for (dx, dy) in [(-3000., -3000.), (3000., 3000.)] {
        let (px, py) = grip_at(&rt);
        rt.pointer_down(px, py);
        rt.frame(0.);
        rt.pointer_move(px + dx, py + dy);
        rt.frame(0.);
        rt.pointer_up(px + dx, py + dy);
        rt.frame(0.);
        let [cx, cy, cw, _] = rect(&rt, "slippy-hud-thread");
        let [_, by, _, bh] = rect(&rt, "recording");
        if dx < 0. {
            assert_eq!([cx, cy], [left, top]);
        } else {
            assert_eq!([cx + cw, by + bh], [right, bottom]);
        }
    }
}

#[test]
fn only_the_grip_moves_the_panel() {
    let mut rt = runtime("mac-slippy-chat-show", false);
    let chat = rect(&rt, "slippy-hud-thread");
    let [bx, by, _, bh] = rect(&rt, "recording");
    let [x, y, w, _] = chat;
    for (what, (px, py)) in [
        ("card", (x + w / 2., y + 10.)),
        ("card side", (x + 20., y + 60.)),
        ("recording bar", (bx + 6., by + bh / 2.)),
    ] {
        rt.pointer_move(px, py);
        rt.frame(0.);
        assert_eq!(rt.cursor(), Cursor::Default, "{what}");
        rt.pointer_down(px, py);
        rt.frame(0.);
        rt.pointer_move(px - 150., py + 40.);
        rt.frame(0.);
        rt.pointer_up(px - 150., py + 40.);
        rt.frame(0.);
        assert_eq!(rt.state.panel_pos(), None, "{what}");
        assert!(!rt.state.dragging_panel(), "{what}");
        assert_eq!(rect(&rt, "slippy-hud-thread"), chat, "{what}");
    }
    assert_eq!(rt.state.capture.phase, InputPhase::Walk(InkState::Off));
}

#[test]
fn double_clicking_the_grip_puts_the_panel_back() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    let home = rect(&rt, "slippy-hud-thread");
    // A single click leaves a centred panel centred.
    click(&mut rt, "drag-handle");
    assert_eq!(rt.state.panel_pos(), None);
    move_by_grip(&mut rt, -250., 80.);
    assert!(rt.state.panel_pos().is_some());
    let (gx, gy) = grip_at(&rt);
    for _ in 0..2 {
        rt.pointer_down(gx, gy);
        rt.frame(0.);
        rt.pointer_up(gx, gy);
        rt.frame(0.);
    }
    assert_eq!(rt.state.panel_pos(), None);
    rt.frame(0.);
    assert_eq!(rect(&rt, "slippy-hud-thread"), home);
}

#[test]
fn controls_keep_their_presses_and_never_move_the_panel() {
    let still = |rt: &Runtime<SlippyHud>, what: &str| {
        assert_eq!(rt.state.panel_pos(), None, "{what}");
        assert!(!rt.state.dragging_panel(), "{what}");
    };
    let mut rt = runtime("mac-slippy-chat-show", true);
    // Typing and selecting in the composer.
    click(&mut rt, COMPOSER);
    rt.key(KeyEvent {
        key: Key::Text("Hello".into()),
        mods: rune::Mods::default(),
    });
    rt.frame(0.);
    assert_eq!(rt.state.draft().unwrap().text, "Hello");
    let (fx, fy) = rt.find(COMPOSER).unwrap();
    rt.pointer_down(fx, fy);
    rt.pointer_move(fx - 60., fy - 30.);
    rt.frame(0.);
    rt.pointer_up(fx - 60., fy - 30.);
    rt.frame(0.);
    still(&rt, "composer drag");
    // Dragging off a control keeps the panel where it is too.
    for key in ["capture-send", "capture-cancel", "close"] {
        let (bx, by) = rt.find(key).unwrap();
        rt.pointer_down(bx, by);
        rt.pointer_move(bx - 80., by - 40.);
        rt.frame(0.);
        rt.cancel_pointer();
        rt.frame(0.);
        still(&rt, key);
    }
    click(&mut rt, "capture-send");
    still(&rt, "capture-send");
    assert!(rt.state.capture.sending_inline());
    let mut rt = runtime("mac-slippy-chat-show", true);
    click(&mut rt, "capture-cancel");
    still(&rt, "capture-cancel");
    assert_eq!(rt.state.capture.phase, InputPhase::Idle);
    click(&mut rt, "capture-record");
    still(&rt, "capture-record");
    assert!(rt.state.capture.phase.live());
    for key in ["resize-w", "resize-s", "resize-nw", "resize-n"] {
        drag(&mut rt, key, -30., 20.);
        still(&rt, key);
    }
    click(&mut rt, "close");
    still(&rt, "close");
    assert_eq!(rt.state.mode, HudMode::Hidden);
}

#[test]
fn the_grip_and_the_resize_edges_never_share_a_point() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    let [gx, gy, gw, gh] = rect(&rt, "drag-handle");
    for key in ["resize-n", "resize-w"] {
        let [x, y, w, h] = rect(&rt, key);
        let apart = x >= gx + gw || y >= gy + gh || x + w <= gx || y + h <= gy;
        assert!(apart, "{key} [{x} {y} {w} {h}] overlaps the grip");
    }
    // The resize corner keeps its outermost points; the grip wins where
    // they meet.
    let [nx, ny, nw, nh] = rect(&rt, "resize-nw");
    assert!(nx < gx && ny < gy && nx + nw > gx && ny + nh > gy);
    rt.pointer_move(nx + 2., ny + 2.);
    rt.frame(0.);
    assert_eq!(rt.cursor(), Cursor::ResizeNwse);
    let width = rt.state.panel_width();
    move_stack(&mut rt, (gx + 5., gy + 5.), -60., 30.);
    assert_eq!(rt.state.panel_width(), width);
    assert_eq!(rt.state.scroll_height(), None);
}

#[test]
fn a_moved_panel_resizes_from_the_dragged_edge_only() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    move_by_grip(&mut rt, -300., 30.);
    let [x0, y0, w0, h0] = rect(&rt, "slippy-hud-thread");
    drag(&mut rt, "resize-nw", -40., -30.);
    let [x1, y1, w1, h1] = rect(&rt, "slippy-hud-thread");
    assert_eq!(w1, w0 + 40.);
    assert_eq!(x1 + w1, x0 + w0);
    assert!((h1 - (h0 + 30.)).abs() < 1., "{h0} -> {h1}");
    assert!(
        (y1 + h1 - (y0 + h0)).abs() < 1.,
        "bottom {} -> {}",
        y0 + h0,
        y1 + h1
    );
    drag(&mut rt, "resize-s", 0., 40.);
    let [x2, y2, w2, h2] = rect(&rt, "slippy-hud-thread");
    assert_eq!([x2, y2, w2], [x1, y1, w1]);
    assert!((h2 - (h1 + 40.)).abs() < 1., "{h1} -> {h2}");
    let [bx, by, bw, _] = rect(&rt, "recording");
    assert_eq!((bx, bw), (x2, w2));
    assert_eq!(by, y2 + h2 + 8.);
    // The grip rides along in the moved, resized panel's corner.
    assert_eq!(rect(&rt, "drag-handle")[..2], [x2 + 8., y2 + 8.]);
}

#[test]
fn cancelling_a_drag_puts_the_panel_back() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    let [x, y, ..] = rect(&rt, "slippy-hud-thread");
    let cancel = |rt: &mut Runtime<SlippyHud>, escape: bool| {
        let at = grip_at(rt);
        rt.pointer_down(at.0, at.1);
        rt.frame(0.);
        rt.pointer_move(at.0 - 200., at.1 + 50.);
        rt.frame(0.);
        assert!(rt.state.dragging_panel());
        if escape {
            rt.key(KeyEvent {
                key: Key::Escape,
                mods: rune::Mods::default(),
            });
        } else {
            rt.cancel_pointer();
        }
        rt.frame(0.);
        rt.pointer_up(at.0 - 200., at.1 + 50.);
        rt.frame(0.);
    };
    cancel(&mut rt, true);
    assert_eq!(rt.state.panel_pos(), None);
    assert_eq!(rect(&rt, "slippy-hud-thread")[..2], [x, y]);
    assert_eq!(rt.state.mode, HudMode::Interactive);
    move_by_grip(&mut rt, -100., 0.);
    let moved = rt.state.panel_pos();
    cancel(&mut rt, false);
    assert_eq!(rt.state.panel_pos(), moved);
    assert_eq!(rect(&rt, "slippy-hud-thread")[..2], [x - 100., y]);
}

#[test]
fn a_moved_panel_survives_closing_and_stays_on_a_smaller_display() {
    let mut rt = runtime("mac-slippy-chat-show", true);
    move_by_grip(&mut rt, -150., 100.);
    let moved = rt.state.panel_pos();
    assert!(moved.is_some());
    click(&mut rt, "capture-cancel");
    rt.update(|hud, tx| hud.close(tx));
    assert_eq!(rt.state.panel_pos(), None);
    rt.update(|hud, tx| hud.open(tx));
    rt.settle_all();
    rt.frame(0.);
    assert_eq!(rt.state.panel_pos(), moved);
    let [left, top, ..] = stage_room(&rt.state);
    let [px, py] = moved.unwrap();
    assert_eq!(rect(&rt, "slippy-hud-thread")[..2], [left + px, top + py]);
    rt.set_viewport((560., 480.), 2.);
    rt.settle_all();
    rt.frame(0.);
    rt.frame(0.);
    let [cx, cy, cw, ch] = rect(&rt, "slippy-hud-thread");
    assert!(cx >= left && cy >= top, "{cx} {cy}");
    assert!(cx + cw <= 560. - MODAL.margin && cy + ch <= 480. - MODAL.margin);
}
