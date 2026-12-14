use super::super::capture_view;
use super::super::hud::Control;
use super::super::hud_gesture::InputPhase;
use super::*;
use crate::rune_ui::controls::{CAPSULE, METRICS};

/// A walkthrough started from the chat records in this short glass panel
/// under the card: status on the left, then ↑ Send and ✕ Cancel.
pub(super) fn recording_panel<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    state: HudState<S>,
) -> El {
    let c = &hud.capture;
    let send = rune_kit::IconButton::new(&ARROW_UP)
        .variant(rune_kit::IconButtonVariant::Contrast)
        .control_size(rune_kit::ControlSize::Small)
        .label(tr("Send to Slippy"))
        .disabled(c.phase == InputPhase::Unlocking)
        .on_press(move |model: &mut S, tx: &mut Tx| state(model).control(Control::Send, tx))
        .build(p.k)
        .key("capture-send");
    let cancel = action_icon(
        p,
        "capture-cancel",
        &CLOSE_SMALL,
        tr("Cancel capture"),
        move |model: &mut S, tx| state(model).control(Control::Cancel, tx),
    );
    single_glass(p, dark, "recording", SINGLE_PANEL_W).child(
        row()
            .w_full()
            .h(CAPSULE.banner_h)
            .pl(METRICS.label_gap + CAPSULE.row_inset)
            .pr(CAPSULE.row_inset + CAPSULE.chip_inset)
            .gap(METRICS.label_gap)
            .center_y()
            .child(capture_view::dot())
            .child(capture_view::clock(p, c))
            .child(capture_view::meter(p, c.level))
            .child(
                row()
                    .grow(1.)
                    .shrink()
                    .min_w(0.)
                    .children(capture_view::status_note(p, c).map(|note| note.truncate())),
            )
            .child(
                row()
                    .gap(CAPSULE.chip_inset)
                    .center_y()
                    .child(send)
                    .child(cancel),
            ),
    )
}

pub(super) fn composer_tray<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    state: HudState<S>,
) -> El {
    let empty = TextEdit::default();
    let mut field = text_input(hud.draft().unwrap_or(&empty), p.row_title())
        .key(COMPOSER)
        .w_full()
        .color(p.text())
        .placeholder(tr("Message Slippy…"), p.faint())
        .caret(p.text(), p.k.selection())
        .label(tr("Message Slippy"))
        .disabled(hud.sending());
    if !hud.sending() {
        field = field
            .on_edit(move |model| state(model).draft_mut())
            .on_input_key(move |model, event: &KeyEvent, tx| {
                let hud = state(model);
                if event.key == Key::Enter && event.mods == rune::Mods::default() {
                    if !tx.key_repeat() {
                        hud.send(tx);
                    }
                    return true;
                }
                hud.key(event, tx)
            });
    }
    let input = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .py(2.0)
        .child(rune::auto_grow(field, 1, 3));

    let input_row = if hud.capture.enabled {
        let send = rune_kit::IconButton::new(&ARROW_UP)
            .variant(rune_kit::IconButtonVariant::Contrast)
            .control_size(rune_kit::ControlSize::Small)
            .label(tr("Send to Slippy"))
            .disabled(!hud.can_send())
            .on_press(move |model: &mut S, tx: &mut Tx| state(model).send(tx))
            .build(p.k)
            .key("slippy-hud-send");
        row()
            .key("input-row")
            .w_full()
            .shrink()
            .min_w(0.)
            .pl(METRICS.label_gap)
            .pr(CAPSULE.chip_inset)
            .py(CAPSULE.chip_inset)
            .gap(CAPSULE.chip_inset)
            .center_y()
            .radius(p.k.radius.xl)
            .fill(p.k.c.layer_01)
            .border(p.hair, p.k.c.border_base)
            .child(input)
            .child(send)
    } else {
        chat_input(hud, p, dark, state, input)
    };
    col()
        .key("slippy-hud-composer-tray")
        .px(8.0)
        .py(8.0)
        .gap(if hud.capture.enabled {
            METRICS.label_gap
        } else {
            CAPSULE.row_inset
        })
        .children(
            hud.current_bg_activity()
                .map(|(item, idx, total)| bg_activity_strip(&item, idx, total, p, dark)),
        )
        .children(hud.capture.staged.as_ref().map(|_| {
            row().key("capture-tools").child(
                row()
                    .key("visual-context")
                    .center_y()
                    .gap(CAPSULE.chip_inset)
                    .pl(METRICS.label_gap)
                    .radius(p.k.radius.lg)
                    .fill(p.k.c.layer_01)
                    .child(
                        text(tr("Visual context"))
                            .font(p.description())
                            .color(p.text()),
                    )
                    .child(
                        action_icon(
                            p,
                            "remove-context",
                            &CLOSE_SMALL,
                            tr("Remove visual context"),
                            move |model: &mut S, tx| state(model).control(Control::Remove, tx),
                        )
                        .disabled(hud.sending()),
                    ),
            )
        }))
        .child(input_row)
        .children(hud.error().map(|error| {
            text(tr(error.message()))
                .key("send-error")
                .px(4.0)
                .font(p.meta())
                .color(p.danger())
                .wrap()
        }))
}

// Preserve the chat-only HUD when the capture Lab is off.
fn chat_input<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    state: HudState<S>,
    input: El,
) -> El {
    let can_send = hud.can_send();
    let send_label = if hud.sending() {
        tr("Sending to Slippy…")
    } else {
        tr("Send")
    };
    let send_bg = if can_send {
        slate()
    } else {
        p.text().alpha(if dark { 0.08 } else { 0.06 })
    };
    let send_fg = if can_send { Color::WHITE } else { p.faint() };
    let mut send_btn = el()
        .key("slippy-hud-send")
        .role("button")
        .label(send_label)
        .size(24.0, 24.0)
        .radius(12.0)
        .center()
        .fill(send_bg)
        .child(rune::icon(&ARROW_UP, 14.0).color(send_fg).a11y_hidden());
    if can_send {
        send_btn = send_btn
            .hover(slate_hover())
            .cursor(rune::Cursor::Pointer)
            .on_press(move |model: &mut S, tx: &mut Tx| state(model).send(tx));
    } else {
        send_btn = send_btn.disabled(true);
    }

    let (box_fill, box_border) = if dark {
        (p.text().alpha(0.06), p.text().alpha(0.10))
    } else {
        (Color::WHITE.alpha(0.75), p.k.c.border_base.alpha(0.55))
    };

    row()
        .key("input-row")
        .w_full()
        .pl(12.0)
        .pr(6.0)
        .py(5.0)
        .gap(6.0)
        .items_end()
        .radius(p.k.radius.xl)
        .continuous_corners()
        .fill(box_fill)
        .border(p.hair, box_border)
        .child(input)
        .child(send_btn)
}
