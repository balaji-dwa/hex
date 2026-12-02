use rune::{El, Icon, Tx, row, text};

use super::open;
use crate::desktop::i18n::tr;
use crate::rune_ui::Ui;
use crate::rune_ui::controls::Paint;
use crate::rune_ui::sidebar::{NAV_ROW_GAP, NAV_ROW_HEIGHT};

pub(in crate::rune_ui) static LABS_ICON: Icon = Icon {
    name: "hex-labs",
    view: 16.0,
    body: r#"<path d="M6.25 2.5h3.5M6.75 2.5v4L3.2 12.3a.8.8 0 0 0 .7 1.2h8.2a.8.8 0 0 0 .7-1.2L9.25 6.5v-4M4.8 10h6.4" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// A sidebar item that isn't a pane (Labs). Its slot
/// takes presses in the gaps around it too; assistive technology sees the
/// item alone, selected while `on`. A focusable item joins the navigation
/// list's arrows.
fn nav_row(
    p: Paint,
    key: &'static str,
    icon: &'static Icon,
    label: &'static str,
    on: bool,
    focusable: bool,
    press: impl Fn(&mut Ui, &mut Tx) + 'static,
) -> El {
    let c = &p.k.c;
    let press = std::rc::Rc::new(press);
    let in_slot = press.clone();
    let mut item = row()
        .key(key)
        .role("listitem")
        .label(label)
        .focus_selected(on)
        .h(NAV_ROW_HEIGHT)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(p.k.radius.sm)
        .hover(c.hover)
        .press(c.pressed)
        .on_press_tx(move |ui: &mut Ui, tx: &mut Tx| press(ui, tx))
        .child(
            rune::icon(icon, 16.0)
                .key("icon")
                .color(if on { c.icon_base } else { c.icon_muted })
                .a11y_hidden(),
        )
        .child(
            text(label)
                .key("label")
                .font(p.k.ty.ui)
                .color(if on { c.text_base } else { c.text_muted })
                .a11y_hidden(),
        );
    if focusable {
        item = item.focusable(true);
    }
    if on {
        item = item.fill(c.layer_02);
    }
    row()
        .key(format!("{key}-slot"))
        .role("none")
        .pt(NAV_ROW_GAP / 2.0)
        .pb(NAV_ROW_GAP / 2.0)
        .on_press_tx(move |ui: &mut Ui, tx: &mut Tx| in_slot(ui, tx))
        .child(item.grow(1.0))
}

/// The Labs item: opens the Labs page.
pub(in crate::rune_ui) fn nav(ui: &Ui, p: Paint) -> El {
    let on = ui.labs_open;
    nav_row(
        p,
        "nav-labs",
        &LABS_ICON,
        tr("Labs"),
        on,
        true,
        |ui: &mut Ui, tx: &mut Tx| {
            if !ui.labs_open {
                open(ui, tx);
            }
        },
    )
}
