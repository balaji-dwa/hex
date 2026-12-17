use super::super::hud::Control;
use super::*;

/// The round ↑, ✕ and mic the composer and a recording's panel share.
const ROUND: f32 = 26.0;

fn frost(p: Paint, dark: bool, light_fill: f32) -> (Color, Color) {
    if dark {
        (p.text().alpha(0.06), p.text().alpha(0.10))
    } else {
        (
            Color::WHITE.alpha(light_fill),
            p.k.c.border_base.alpha(0.50),
        )
    }
}

pub(in crate::rune_ui::labs::slippy) fn round_send<S: 'static>(
    p: Paint,
    dark: bool,
    key: &str,
    label: &str,
    enabled: bool,
    shortcut: Option<&'static str>,
    press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let (fill, fg) = if enabled {
        (slate(), Color::WHITE)
    } else {
        (p.text().alpha(if dark { 0.08 } else { 0.06 }), p.faint())
    };
    let mut button = el()
        .key(key)
        .role("button")
        .label(label)
        .h(ROUND)
        .min_w(ROUND)
        .radius(ROUND / 2.0)
        .center()
        .fill(fill);
    button = if let Some(keys) = shortcut.filter(|_| enabled) {
        button
            .px(6.0)
            .child(text(keys).font(p.tabular(p.meta())).color(fg).a11y_hidden())
    } else {
        button
            .w(ROUND)
            .child(rune::icon(&ARROW_UP, 14.0).color(fg).a11y_hidden())
    };
    if enabled {
        button
            .hover(slate_hover())
            .cursor(rune::Cursor::Pointer)
            .on_press(press)
    } else {
        button.disabled(true)
    }
}

pub(in crate::rune_ui::labs::slippy) fn round_cancel<S: 'static>(
    p: Paint,
    dark: bool,
    key: &str,
    label: &str,
    shortcut: Option<&'static str>,
    press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let button = el()
        .key(key)
        .role("button")
        .label(label)
        .h(ROUND)
        .min_w(ROUND)
        .radius(ROUND / 2.0)
        .center()
        .hover(p.text().alpha(if dark { 0.10 } else { 0.07 }))
        .cursor(rune::Cursor::Pointer)
        .on_press(press);
    if let Some(keys) = shortcut {
        button
            .px(6.0)
            .fill(p.text().alpha(0.08))
            .border(p.hair, p.text().alpha(0.16))
            .child(
                text(keys)
                    .font(p.tabular(p.meta()))
                    .color(p.text())
                    .a11y_hidden(),
            )
    } else {
        button.w(ROUND).child(
            rune::icon(&CLOSE_SMALL, 16.0)
                .color(p.muted())
                .a11y_hidden(),
        )
    }
}

/// Starts another walkthrough once the last one is discarded or sent.
fn round_record<S: 'static>(
    p: Paint,
    dark: bool,
    enabled: bool,
    shortcut: Option<&'static str>,
    state: HudState<S>,
) -> El {
    let mut button = el()
        .key("capture-record")
        .role("button")
        .label(tr("Record screen"))
        .h(ROUND)
        .min_w(ROUND)
        .radius(ROUND / 2.0)
        .center();
    button = if let Some(keys) = shortcut.filter(|_| enabled) {
        button
            .px(6.0)
            .fill(p.text().alpha(0.08))
            .border(p.hair, p.text().alpha(0.16))
            .child(
                text(keys)
                    .font(p.tabular(p.meta()))
                    .color(p.text())
                    .a11y_hidden(),
            )
    } else {
        button.w(ROUND).child(
            rune::icon(&crate::rune_ui::icons::MIC, 15.0)
                .color(if enabled { p.muted() } else { p.faint() })
                .a11y_hidden(),
        )
    };
    if enabled {
        button
            .hover(p.text().alpha(if dark { 0.10 } else { 0.07 }))
            .cursor(rune::Cursor::Pointer)
            .on_press(move |model: &mut S, tx: &mut Tx| state(model).control(Control::Record, tx))
    } else {
        button.disabled(true)
    }
}

pub(super) fn composer_tray<S: 'static>(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    state: HudState<S>,
    show_background: bool,
) -> El {
    let empty = TextEdit::default();
    let field = text_input(hud.draft().unwrap_or(&empty), p.row_title())
        .key(COMPOSER)
        .w_full()
        .min_w(0.0)
        .wrap_anywhere()
        .color(p.text())
        .placeholder(tr("Message Slippy…"), p.faint())
        .caret(p.text(), p.k.selection())
        .label(tr("Message Slippy"))
        .on_edit(move |model| state(model).draft_mut())
        .on_input_key(move |model, event: &KeyEvent, tx| {
            let hud = state(model);
            if event.key == Key::Enter && event.mods == rune::Mods::default() {
                if !hud.sending() && !tx.key_repeat() {
                    hud.send(tx);
                }
                return true;
            }
            hud.key(event, tx)
        });
    let input = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .py(2.0)
        .child(rune::auto_grow(field, 1, 3));
    let send_label = if hud.sending() {
        tr("Sending to Slippy…")
    } else {
        tr("Send to Slippy")
    };
    let show_keys = hud.cmd_held && hud.mode == HudMode::Interactive;
    let send = round_send(
        p,
        dark,
        "slippy-hud-send",
        send_label,
        hud.can_send(),
        show_keys.then_some("⌘↵"),
        move |model: &mut S, tx: &mut Tx| state(model).send(tx),
    );
    let (box_fill, box_border) = frost(p, dark, 0.72);
    let input_row = row()
        .key("input-row")
        .w_full()
        .shrink()
        .min_w(0.0)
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
        .children(
            hud.can_record()
                .then(|| round_record(p, dark, !hud.sending(), show_keys.then_some("⌘D"), state)),
        )
        .child(send);

    let bg_activity = show_background.then(|| hud.current_bg_activity()).flatten();
    col()
        .key("slippy-hud-composer-tray")
        .px(12.0)
        .py(10.0)
        .gap(CAPSULE.row_inset)
        .children(
            bg_activity.map(|(item, idx, total)| bg_activity_strip(&item, idx, total, p, dark)),
        )
        .children(hud.staged_visible().then(|| {
            let (chip_fill, chip_border) = if dark {
                (p.text().alpha(0.08), p.text().alpha(0.10))
            } else {
                frost(p, dark, 0.68)
            };
            row().key("capture-tools").child(
                row()
                    .key("visual-context")
                    .center_y()
                    .gap(CAPSULE.chip_inset)
                    .pl(10.0)
                    .radius(p.k.radius.lg)
                    .continuous_corners()
                    .fill(chip_fill)
                    .border(p.hair, chip_border)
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
                .wrap_anywhere()
                .min_w(0.0)
        }))
}
