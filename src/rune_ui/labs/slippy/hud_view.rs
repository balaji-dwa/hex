use super::hud::SlippyHud;
use super::hud_gesture::HudMode;
use crate::desktop::i18n::{event_age, event_age_at};
use crate::rune_ui::controls::{MODAL, Paint};
use rune::{Anim, Cx, El, Tx, col, el};
use rune_kit::{ControlSize, IconButton, IconButtonVariant};

pub(super) type HudState<S> = fn(&mut S) -> &mut SlippyHud;

pub(super) fn view<S: 'static>(hud: &SlippyHud, cx: &mut Cx<S>, state: HudState<S>) -> El {
    let dark = cx.system_dark();
    let p = Paint::new(dark, cx.env().scale);
    cx.foreground(p.text());
    hud.capture.ribbon.set(cx.window_layout("recording"));
    hud.capture.chat.set(cx.window_layout("slippy-hud-thread"));
    hud.measure_panel(cx);
    if hud.mode == HudMode::Capture {
        return super::capture_view::view(hud, p, dark, state);
    }
    let root = col()
        .key("slippy-hud")
        .w_full()
        .h_full()
        .pt(MODAL.margin + hud.insets.top)
        .pr(MODAL.margin + hud.insets.right)
        .pb(MODAL.margin + hud.insets.bottom)
        .pl(MODAL.margin + hud.insets.left)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT);
    if hud.mode == HudMode::Hidden {
        return root;
    }

    // The capture's panel sits under the chat card; only its marks, and
    // a Hold's shield, reach over the rest of the screen, beneath it.
    let panel = super::hud_tasks_view::view(hud, p, dark, root, state);
    if !super::capture_view::visible(&hud.capture) {
        return panel;
    }
    let screen = col().w_full().h_full();
    // A walkthrough tapped from the chat draws its ink over the card.
    if hud.mode == HudMode::Interactive && hud.capture.phase.live() {
        return screen
            .child(panel)
            .child(super::capture_view::marks_overlay(hud, p));
    }
    screen
        .child(super::capture_view::layer(hud, p, state))
        .child(panel)
}

pub(super) fn divider(p: Paint, dark: bool) -> El {
    el().w_full()
        .h(p.hair)
        .fill(p.text().alpha(if dark { 0.08 } else { 0.07 }))
        .a11y_hidden()
}

pub(super) fn age_for(hud: &SlippyHud, updated_at: u64) -> String {
    let raw = if hud.fixture {
        event_age_at(updated_at, FIXTURE_NOW)
    } else {
        event_age(updated_at)
    };
    raw.strip_suffix(" ago").unwrap_or(&raw).to_owned()
}

pub(super) fn task_key(ts: &str) -> String {
    format!("slippy-hud-chat-{ts}")
}

pub(super) fn action_icon<S: 'static>(
    p: Paint,
    key: &str,
    icon: &'static rune::Icon,
    label: &str,
    press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    IconButton::new(icon)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(label)
        .on_press(press)
        .build(p.k)
        .key(key)
}

pub(super) const FIXTURE_NOW: u64 = 1_800_000_000_000;
