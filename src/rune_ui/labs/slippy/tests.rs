//! Slippy in the window and the capture capsule shows only for a signed-in
//! team member with Labs › Team sign-in on, and does no work otherwise.

use std::path::Path;

use super::{capsule, history_action, member, visible};
use crate::app_settings::AppSettings;
use crate::history::HistoryEntry;
use crate::rune_ui::capture_capsule::flow::{Done, Lead};
use crate::rune_ui::{Pane, Service, Ui};
use crate::team_auth::AuthState;

fn ui(lab: bool, state: AuthState) -> Ui {
    let mut settings = AppSettings::default();
    settings.labs.team_auth = lab;
    let mut ui = Ui::with(settings, Service::Fixture(Vec::new()));
    ui.lab_store.team_auth.state = state;
    ui
}

fn signed_in(email: &str) -> AuthState {
    AuthState::SignedIn {
        email: email.into(),
        member_sub: "member-sub".into(),
        expires_at_ms: None,
    }
}

fn entry(text: &str) -> HistoryEntry {
    serde_json::from_value(serde_json::json!({
        "id": 7,
        "timestamp_ms": 0,
        "kind": "dictation",
        "raw_text": text,
        "final_text": text,
    }))
    .unwrap()
}

fn paint() -> crate::rune_ui::controls::Paint {
    crate::rune_ui::controls::Paint::new(false, 2.0)
}

#[test]
fn the_pane_and_history_action_need_the_lab_and_a_signed_in_member() {
    let off = [
        ui(false, AuthState::SignedOut),
        ui(false, signed_in("nick@dwa1.com")),
        ui(
            false,
            AuthState::NeedsReauth {
                last_email: Some("nick@dwa1.com".into()),
                reason: String::new(),
            },
        ),
        ui(true, AuthState::SignedOut),
        ui(
            true,
            AuthState::NeedsReauth {
                last_email: Some("nick@example.com".into()),
                reason: String::new(),
            },
        ),
        ui(true, signed_in("nick@example.com")),
        ui(true, signed_in("@dwa1.com")),
    ];
    for ui in &off {
        assert_eq!(member(ui), None);
        assert!(!visible(ui));
        assert!(!Pane::Slippy.shown(ui));
        assert!(!crate::rune_ui::labs::main_panes(ui).contains(&Pane::Slippy));
        assert!(history_action(ui, paint(), &entry("hello")).is_none());
        assert!(!super::unread(ui));
    }

    let on = ui(true, signed_in("Nick@DWA1.com"));
    assert_eq!(member(&on), Some("member-sub"));
    assert!(Pane::Slippy.shown(&on));
    assert!(crate::rune_ui::labs::main_panes(&on).contains(&Pane::Slippy));
    assert!(history_action(&on, paint(), &entry("hello")).is_some());
    // Nothing to send: no button.
    assert!(history_action(&on, paint(), &entry("  ")).is_none());
}

#[test]
fn expired_dwa_session_keeps_slippy_pane_visible_with_reauth_prompt() {
    use crate::team_auth::AuthError;

    let mut ui = ui(
        true,
        AuthState::NeedsReauth {
            last_email: Some("elias@dwa1.com".into()),
            reason: AuthError::Refresh.message().into(),
        },
    );
    ui.pane = Pane::Slippy;
    assert_eq!(member(&ui), None);
    assert!(visible(&ui));
    assert!(super::needs_sign_in(&ui));
    assert!(Pane::Slippy.shown(&ui));
    assert!(crate::rune_ui::labs::main_panes(&ui).contains(&Pane::Slippy));
    assert!(!super::unread(&ui));
    assert!(history_action(&ui, paint(), &entry("hello")).is_none());

    // Opening a Slippy task link while expired opens Pane::Slippy and keeps the link queued.
    super::open_link(&mut ui, FRESH.into(), &mut rune::Tx::default());
    assert_eq!(ui.lab_store.slippy.link.as_deref(), Some(FRESH));
    assert_eq!(ui.pane, Pane::Slippy);

    let mut layer = Vec::new();
    let (actions, body) = super::view(&ui, paint(), &mut layer);
    assert!(actions.is_empty());
    let mut rt = crate::rune_ui::offscreen::runtime(
        ui,
        crate::rune_ui::view,
        (980.0, 700.0),
        rune::Env {
            system_dark: true,
            scale: 2.0,
        },
        rune::text::TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES),
    );
    drop(body);
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.find("slippy-sign-in").is_some());
    let tree = rt.accessibility_json().to_string();
    assert!(tree.contains(AuthError::Refresh.message()), "{tree}");
    assert!(tree.contains("Sign in with Google"), "{tree}");
    // Sidebar VoiceOver description names session expiry, never "Unread".
    assert!(!tree.contains("\"description\":\"Unread\""), "{tree}");

    // Starting re-auth keeps the Slippy pane visible while the browser flow runs.
    rt.update(|ui, _| {
        ui.lab_store.team_auth.begin_reauth_for_test();
    });
    rt.settle_all();
    rt.frame(0.0);
    assert!(visible(&rt.state));
    assert!(super::needs_sign_in(&rt.state));
    assert!(rt.find("slippy-sign-in-cancel").is_some());
    assert!(rt.find("slippy-sign-in").is_none());

    // SignedOut unconditionally hides Slippy even if a reauth email was previously cached.
    rt.update(|ui, _| {
        ui.lab_store.team_auth.state = AuthState::SignedOut;
    });
    assert!(!visible(&rt.state));
    assert!(!super::needs_sign_in(&rt.state));
}

#[test]
fn reauth_chord_opens_slippy_on_clean_option_fn_and_ignores_other_keys() {
    use super::hud::{TapDisposition, TapEvent};
    use super::hud_gesture::ReauthChord;
    use crate::audio::CaptureInstant;

    let at = CaptureInstant::now();
    let flags = |option_down, fn_down, shift_down, other_mods| TapEvent::Flags {
        at,
        option_down,
        fn_down,
        shift_down,
        other_mods,
    };
    let key = |code, down, option_down, fn_down| TapEvent::Key {
        at,
        code,
        down,
        repeat: false,
        option_down,
        fn_down,
        shift_down: false,
        other_mods: false,
    };

    let mut chord = ReauthChord::default();
    // Clean Option+Fn tap swallows Globe and opens only on release.
    assert_eq!(
        chord.event(flags(true, false, false, false)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(flags(true, true, false, false)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(key(179, true, true, true)),
        (TapDisposition::Swallow, false)
    );
    assert_eq!(
        chord.event(key(179, false, true, false)),
        (TapDisposition::Swallow, false)
    );
    assert_eq!(
        chord.event(flags(true, false, false, false)),
        (TapDisposition::Pass, true)
    );
    // Pressing Fn again while Option stays held does not double-fire.
    assert_eq!(
        chord.event(flags(true, true, false, false)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(flags(true, false, false, false)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(flags(false, false, false, false)),
        (TapDisposition::Pass, false)
    );

    // Holding Fn alone for 2s (dictation) then brushing Option does not arm re-auth.
    let later = at + std::time::Duration::from_secs(2);
    assert_eq!(
        chord.event(flags(false, true, false, false)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(TapEvent::Flags {
            at: later,
            option_down: true,
            fn_down: true,
            shift_down: false,
            other_mods: false,
        }),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(TapEvent::Flags {
            at: later,
            option_down: false,
            fn_down: true,
            shift_down: false,
            other_mods: false,
        }),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(TapEvent::Flags {
            at: later,
            option_down: false,
            fn_down: false,
            shift_down: false,
            other_mods: false,
        }),
        (TapDisposition::Pass, false)
    );

    // Option+Fn+Left (MacBook Option+Home) disarms and never opens Slippy.
    assert_eq!(
        chord.event(flags(true, true, false, false)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(key(123, true, true, true)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(flags(true, false, false, false)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(flags(false, false, false, false)),
        (TapDisposition::Pass, false)
    );

    // Option+Fn+Shift or other modifiers never open Slippy.
    assert_eq!(
        chord.event(flags(true, true, true, false)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(flags(false, false, false, false)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(flags(true, true, false, false)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(flags(true, true, false, true)),
        (TapDisposition::Pass, false)
    );
    assert_eq!(
        chord.event(flags(false, false, false, false)),
        (TapDisposition::Pass, false)
    );
}

#[test]
fn a_signed_out_window_starts_no_worker() {
    let mut ui = ui(true, AuthState::SignedOut);
    assert!(!super::poll(&mut ui, &mut rune::Tx::default()));
    assert!(!crate::slippy::active());
    assert!(!super::offered());
    assert!(ui.lab_store.slippy.snapshot.tasks.is_empty());
}

#[test]
fn slippy_links_name_one_task() {
    let parse = |link: &str| super::parse_link(&url::Url::parse(link).unwrap());
    assert_eq!(
        parse("hex://slippy/1700000000.000001").as_deref(),
        Ok("1700000000.000001")
    );
    for link in [
        "hex://slippy/",
        "hex://slippy/../labs",
        "hex://slippy/1700000000.000001?x=1",
        "hex://slippy/1700000000.000001#top",
        "hex://user@slippy/1700000000.000001",
        "hex://slippy/1700000000.000001/extra",
    ] {
        assert!(parse(link).is_err(), "{link}");
    }
}

#[test]
fn the_capsule_offers_slippy_only_while_signed_in() {
    let bundle = Path::new("/tmp/take.hexannotation");
    let mut done = Done::plain(Lead::Check, "Annotation");
    capsule::test_apply(&mut done, false, Some(bundle));
    assert_eq!(done.slippy, None);
    capsule::test_apply(&mut done, true, None);
    assert_eq!(done.slippy, None);
    capsule::test_apply(&mut done, true, Some(bundle));
    assert_eq!(done.slippy, Some("Slippy"));
    // Never over the OpenCode list or the Always… rule popover.
    done.open = Some((rune::TextEdit::default(), empty_list()));
    capsule::test_apply(&mut done, true, Some(bundle));
    assert_eq!(done.slippy, None);

    assert_eq!(capsule::test_label(false, None), "Slippy");
    assert_eq!(capsule::test_label(true, None), "Sending…");
    assert_eq!(capsule::test_label(false, Some(true)), super::SENT);
    assert_eq!(capsule::test_label(false, Some(false)), "Couldn't send");

    // The real hook reads the account: with none, no button.
    let mut pres =
        crate::rune_ui::capture_capsule::flow::Pres::Done(Done::plain(Lead::Check, "Annotation"));
    capsule::decorate(&mut pres, Some(&bundle.to_path_buf()));
    let crate::rune_ui::capture_capsule::flow::Pres::Done(done) = pres else {
        unreachable!()
    };
    assert_eq!(done.slippy, None);
    assert!(!capsule::pending());
}

fn empty_list() -> crate::rune_ui::capture_capsule::flow::List {
    crate::rune_ui::capture_capsule::flow::List {
        rows: Vec::new(),
        title: "",
        min_rows: 0,
        selected: 0,
        target: None,
        footer: crate::rune_ui::capture_capsule::flow::Footer::Suggesting,
        always: None,
        queued: false,
        suggested: 0,
        arrows: false,
    }
}

const READ: &str = "991795815730.000001";
const FRESH: &str = "991795815730.000002";

fn task(ts: &str, status: &str) -> crate::slippy::Task {
    serde_json::from_value(serde_json::json!({
        "ts": ts,
        "origin": "annotate",
        "title": format!("Task {ts}"),
        "status": status,
        "seq": 1,
        "createdAt": 1_700_000_000_000_u64,
        "updatedAt": 1_700_000_000_000_u64,
    }))
    .unwrap()
}

fn thumbnail_png() -> Vec<u8> {
    image_png(320, 200)
}

fn image_png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let pixels: Vec<u8> = (0..width * height)
        .flat_map(|index| {
            let (x, y) = (index % width, index / width);
            [(x * 255 / width) as u8, (y * 255 / height) as u8, 160]
        })
        .collect();
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&pixels)
        .unwrap();
    bytes
}

/// The Slippy pane over a read and an unread finished task, the read one
/// open with an image and a text attachment, its image decoded.
fn slippy_runtime() -> rune::Runtime<Ui> {
    let mut ui = ui(true, signed_in("nick@dwa1.com"));
    ui.pane = Pane::Slippy;
    let data = &mut ui.lab_store.slippy;
    data.snapshot.tasks = vec![task(READ, "done"), task(FRESH, "done")];
    data.snapshot.unread.insert(FRESH.into());
    data.snapshot.selection = Some(READ.into());
    data.snapshot.detail = Some(Ok(serde_json::from_value(serde_json::json!({
        "task": task_json(READ),
        "messages": [{
            "ts": READ,
            "role": "user",
            "text": "Fix this",
            "files": [
                {"id": "F1", "name": "annotation.png", "mimeType": "image/png"},
                {"id": "F2", "name": "notes.txt", "mimeType": "text/plain"},
            ],
        }],
    }))
    .unwrap()));
    data.snapshot.thumbs.insert(
        (READ.into(), "F1".into()),
        Some(std::sync::Arc::from(thumbnail_png())),
    );
    assert!(data.sync_images(Some(std::sync::Arc::new(|| {}))));
    data.decoded[&(READ.to_owned(), "F1".to_owned())]
        .wait()
        .unwrap();
    let env = rune::Env {
        system_dark: false,
        scale: 2.0,
    };
    let text =
        rune::text::TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES);
    let mut rt =
        crate::rune_ui::offscreen::runtime(ui, crate::rune_ui::view, (980.0, 760.0), env, text);
    rt.on_key = Some(crate::rune_ui::on_key);
    settle(&mut rt);
    rt
}

fn task_json(ts: &str) -> serde_json::Value {
    serde_json::json!({
        "ts": ts, "origin": "annotate", "title": format!("Task {ts}"), "status": "done",
        "seq": 1, "createdAt": 1_700_000_000_000_u64, "updatedAt": 1_700_000_000_000_u64,
    })
}

fn settle(rt: &mut rune::Runtime<Ui>) {
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
}

fn tap(rt: &mut rune::Runtime<Ui>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("no element {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn under(rt: &rune::Runtime<Ui>, root: &str) -> Vec<rune::ElementInfo> {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting && e.path.contains(root) && !e.path.contains("/faces/size"))
        .collect()
}

fn shown(rt: &rune::Runtime<Ui>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

#[test]
fn finished_tasks_drop_done_and_unread_text_and_center_row_content() {
    let p = paint();
    for status in [
        crate::slippy::Status::Queued,
        crate::slippy::Status::Running,
        crate::slippy::Status::Waiting,
        crate::slippy::Status::Failed,
    ] {
        for unread in [false, true] {
            let (label, ink) = super::pane::row_status(p, status, unread);
            assert_eq!(label, status.label());
            assert!(ink.is_some());
        }
    }
    let done = crate::slippy::Status::Done;
    assert_eq!(super::pane::row_status(p, done, false), ("", None));
    assert_eq!(
        super::pane::row_status(p, done, true),
        ("", Some(p.accent()))
    );

    let rt = slippy_runtime();
    let read_key = format!("slippy-task-{READ}");
    let fresh_key = format!("slippy-task-{FRESH}");
    let read = under(&rt, &read_key);
    let fresh = under(&rt, &fresh_key);
    let texts = |elements: &[rune::ElementInfo]| -> Vec<String> {
        elements.iter().filter_map(|e| e.text.clone()).collect()
    };
    fn find_suffix<'a>(elements: &'a [rune::ElementInfo], suffix: &str) -> &'a rune::ElementInfo {
        elements
            .iter()
            .find(|e| e.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("no element ending with {suffix}"))
    }
    let center_y = |e: &rune::ElementInfo| e.target[1] + e.target[3] / 2.0;

    // Read finished row: no status text, no dot, title & time centered in the row.
    assert!(
        !texts(&read)
            .iter()
            .any(|text| text == "Done" || text == "Unread"),
        "{:?}",
        texts(&read)
    );
    assert!(!read.iter().any(|e| e.path.ends_with("/dot")));
    let read_box = find_suffix(&read, &read_key);
    let read_title = find_suffix(&read, "/title");
    let read_time = find_suffix(&read, "/time");
    assert!(
        (center_y(read_title) - center_y(read_box)).abs() <= 1.0,
        "read title not centered: title={} box={}",
        center_y(read_title),
        center_y(read_box)
    );
    assert!(
        (center_y(read_time) - center_y(read_box)).abs() <= 1.0,
        "read time not centered: time={} box={}",
        center_y(read_time),
        center_y(read_box)
    );

    // Unread finished row: neither "Done" nor "Unread" text, only the dot,
    // and title, time, and dot all centered in the row box.
    assert!(
        !texts(&fresh)
            .iter()
            .any(|text| text == "Done" || text == "Unread"),
        "{:?}",
        texts(&fresh)
    );
    let fresh_box = find_suffix(&fresh, &fresh_key);
    let fresh_title = find_suffix(&fresh, "/title");
    let fresh_time = find_suffix(&fresh, "/time");
    let fresh_dot = find_suffix(&fresh, "/dot");
    for (name, el) in [
        ("title", fresh_title),
        ("time", fresh_time),
        ("dot", fresh_dot),
    ] {
        assert!(
            (center_y(el) - center_y(fresh_box)).abs() <= 1.0,
            "fresh {name} not centered: {name}={} box={}",
            center_y(el),
            center_y(fresh_box)
        );
    }

    // The open, finished thread's header carries only its title.
    assert!(
        !texts(&under(&rt, "detail-header"))
            .iter()
            .any(|text| text == "Done")
    );
}

#[test]
fn an_image_attachment_is_a_thumbnail_that_opens_a_preview() {
    let mut rt = slippy_runtime();
    let key = (READ.to_owned(), "F1".to_owned());
    assert!(shown(&rt, "slippy-image-F1"));
    // Not an image: its name.
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("notes.txt"))
    );
    assert!(!shown(&rt, "slippy-preview"));

    tap(&mut rt, "slippy-image-F1");
    assert_eq!(rt.state.lab_store.slippy.preview.as_ref(), Some(&key));
    assert!(shown(&rt, "slippy-preview"));
    assert!(shown(&rt, "slippy-preview-image"));
    rt.key(rune::KeyEvent {
        key: rune::Key::Escape,
        mods: rune::Mods::default(),
    });
    settle(&mut rt);
    assert_eq!(rt.state.lab_store.slippy.preview, None, "Escape closes it");
    assert!(!shown(&rt, "slippy-preview"));

    tap(&mut rt, "slippy-image-F1");
    tap(&mut rt, "slippy-preview-close");
    assert_eq!(rt.state.lab_store.slippy.preview, None, "Close closes it");

    tap(&mut rt, "slippy-image-F1");
    rt.pointer_down(4.0, 4.0);
    rt.pointer_up(4.0, 4.0);
    settle(&mut rt);
    assert_eq!(
        rt.state.lab_store.slippy.preview, None,
        "a press outside closes it"
    );

    // The worker let the image go (sign-out, another account): no preview.
    tap(&mut rt, "slippy-image-F1");
    rt.state.lab_store.slippy.snapshot.thumbs.clear();
    assert!(rt.state.lab_store.slippy.sync_images(None));
    assert_eq!(rt.state.lab_store.slippy.preview, None);
    assert!(rt.state.lab_store.slippy.decoded.is_empty());
}

fn size_of(rt: &rune::Runtime<Ui>, key: &str) -> (f32, f32) {
    let element = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no element {key}"));
    (element.target[2], element.target[3])
}

#[test]
fn the_preview_decodes_the_full_image_only_while_open() {
    let mut rt = slippy_runtime();
    let key = (READ.to_owned(), "F1".to_owned());
    // The thread decodes only the thumbnail.
    assert!(rt.state.lab_store.slippy.full.is_none());

    tap(&mut rt, "slippy-image-F1");
    assert_eq!(rt.state.lab_store.slippy.preview.as_ref(), Some(&key));
    // Until the full image arrives, the thumbnail fills the preview.
    assert!(shown(&rt, "slippy-preview-image"));
    assert!(rt.state.lab_store.slippy.full.is_none());

    // The worker loaded it: decoded once, drawn at its own size.
    let data = &mut rt.state.lab_store.slippy;
    data.snapshot.preview_image = Some((key.clone(), std::sync::Arc::from(image_png(800, 500))));
    assert!(data.sync_images(Some(std::sync::Arc::new(|| {}))));
    data.full.as_ref().unwrap().1.wait().unwrap();
    assert!(!data.sync_images(None), "decoded once");
    rt.invalidate();
    settle(&mut rt);
    assert_eq!(size_of(&rt, "slippy-preview-image"), (400.0, 250.0));

    // Closed: the full-size decode goes with it.
    rt.key(rune::KeyEvent {
        key: rune::Key::Escape,
        mods: rune::Mods::default(),
    });
    settle(&mut rt);
    assert_eq!(rt.state.lab_store.slippy.preview, None);
    assert!(rt.state.lab_store.slippy.full.is_none());
    // A full image for a preview no longer open is never decoded.
    assert!(!rt.state.lab_store.slippy.sync_images(None));
    assert!(rt.state.lab_store.slippy.full.is_none());
}

#[test]
fn option_s_triggers_slippy_for_the_finished_annotation_capsule() {
    use super::shortcut::{DEFAULT_S_KEY_CODE, Key, Taken, Target, is_option_s, select_target};
    use crate::app_settings::{
        COMMAND_KEY_MASK, CONTROL_KEY_MASK, FUNCTION_KEY_MASK, HotkeyBinding, HotkeyKey,
        HotkeyModifiers, LEFT_OPTION_MASK, OPTION_KEY_MASK, RIGHT_OPTION_MASK, RuntimeHotkeys,
        SHIFT_KEY_MASK,
    };
    use crate::rune_ui::capture_capsule::flow::{AlwaysConfig, Pres};

    let hotkeys = RuntimeHotkeys {
        capture: Some(HotkeyBinding::capture_default().runtime()),
        ..RuntimeHotkeys::default()
    };
    let press = |code, flags| Key {
        code,
        down: true,
        repeat: false,
        flags,
    };
    let repeat = |code, flags| Key {
        code,
        down: true,
        repeat: true,
        flags,
    };
    let release = |code, flags| Key {
        code,
        down: false,
        repeat: false,
        flags,
    };

    // Only Option+S matches (either side, tolerant of Caps Lock / SecondaryFn),
    // never Shift (`⌥⇧S`), Command (`⌘⌥S`), Control (`⌃⌥S`), bare `S`, or another key.
    assert!(is_option_s(
        DEFAULT_S_KEY_CODE,
        OPTION_KEY_MASK | LEFT_OPTION_MASK,
        DEFAULT_S_KEY_CODE,
        hotkeys
    ));
    assert!(is_option_s(
        DEFAULT_S_KEY_CODE,
        OPTION_KEY_MASK | RIGHT_OPTION_MASK | FUNCTION_KEY_MASK,
        DEFAULT_S_KEY_CODE,
        hotkeys
    ));
    for (code, flags) in [
        (DEFAULT_S_KEY_CODE, 0),
        (DEFAULT_S_KEY_CODE, SHIFT_KEY_MASK),
        (DEFAULT_S_KEY_CODE, OPTION_KEY_MASK | SHIFT_KEY_MASK),
        (DEFAULT_S_KEY_CODE, OPTION_KEY_MASK | COMMAND_KEY_MASK),
        (DEFAULT_S_KEY_CODE, OPTION_KEY_MASK | CONTROL_KEY_MASK),
        (
            DEFAULT_S_KEY_CODE,
            OPTION_KEY_MASK | SHIFT_KEY_MASK | COMMAND_KEY_MASK,
        ),
        (0, OPTION_KEY_MASK),
    ] {
        assert!(
            !is_option_s(code, flags, DEFAULT_S_KEY_CODE, hotkeys),
            "code={code} flags={flags:#x}"
        );
    }

    // If a user explicitly bound `⌥S` as a Hex hotkey, that binding keeps it.
    let mut custom = hotkeys;
    custom.paste_last = Some(
        HotkeyBinding {
            modifiers: HotkeyModifiers::option(),
            key: Some(HotkeyKey {
                code: DEFAULT_S_KEY_CODE,
                label: "S".into(),
            }),
        }
        .runtime(),
    );
    assert!(!is_option_s(
        DEFAULT_S_KEY_CODE,
        OPTION_KEY_MASK,
        DEFAULT_S_KEY_CODE,
        custom
    ));

    // Capsule eligibility: only finished, signed in, decorated, no list/popover, not yet sending/sent.
    let bundle = Path::new("/tmp/take.hexannotation");
    let other = Path::new("/tmp/other.hexannotation");
    let mut done = Done::plain(Lead::Check, "Annotation");
    capsule::test_apply(&mut done, true, Some(bundle));
    let pres = Pres::Done(done.clone());
    assert!(capsule::test_can_send(&pres, true, Some(bundle), None));
    assert!(!capsule::test_can_send(&pres, false, Some(bundle), None));
    assert!(!capsule::test_can_send(&pres, true, None, None));
    assert!(!capsule::test_can_send(
        &Pres::Hidden,
        true,
        Some(bundle),
        None
    ));
    assert!(!capsule::test_can_send(
        &Pres::Processing,
        true,
        Some(bundle),
        None
    ));
    assert!(!capsule::test_can_send(
        &pres,
        true,
        Some(bundle),
        Some((bundle, true, None))
    ));
    assert!(!capsule::test_can_send(
        &pres,
        true,
        Some(bundle),
        Some((bundle, false, Some(true)))
    ));
    // A failed send can retry, and a new bundle can send after an earlier one succeeded.
    assert!(capsule::test_can_send(
        &pres,
        true,
        Some(bundle),
        Some((bundle, false, Some(false)))
    ));
    assert!(capsule::test_can_send(
        &pres,
        true,
        Some(bundle),
        Some((other, false, Some(true)))
    ));

    // Never offered over the OpenCode list/search or the Always… rule popover.
    let mut with_list = done.clone();
    with_list.open = Some((rune::TextEdit::default(), empty_list()));
    assert!(!capsule::test_can_send(
        &Pres::Done(with_list),
        true,
        Some(bundle),
        None
    ));
    let mut with_popover = done;
    with_popover.always_popover = Some(AlwaysConfig::new(
        crate::capture_host::RuleMatch::App {
            name: "Arc".into(),
            bundle_id: "company.thebrowser.Browser".into(),
        },
        "ses_1".into(),
        "SEER".into(),
        None,
    ));
    assert!(!capsule::test_can_send(
        &Pres::Done(with_popover),
        true,
        Some(bundle),
        None
    ));

    // Tap state machine: triggers on `⌥S`, swallows repeats & release, never swallows when unoffered.
    let mut taken = Taken::default();
    assert_eq!(
        taken.decide(
            press(DEFAULT_S_KEY_CODE, OPTION_KEY_MASK),
            DEFAULT_S_KEY_CODE,
            hotkeys,
            false,
            None
        ),
        (false, None)
    );
    assert_eq!(
        taken.decide(
            press(DEFAULT_S_KEY_CODE, OPTION_KEY_MASK),
            DEFAULT_S_KEY_CODE,
            hotkeys,
            true,
            Some(Target::Capsule)
        ),
        (false, None),
        "suspended shortcuts never fire"
    );
    assert_eq!(
        taken.decide(
            press(DEFAULT_S_KEY_CODE, OPTION_KEY_MASK | SHIFT_KEY_MASK),
            DEFAULT_S_KEY_CODE,
            hotkeys,
            false,
            Some(Target::Capsule)
        ),
        (false, None),
        "⌥⇧S passes through to Annotate"
    );
    assert_eq!(
        taken.decide(
            press(DEFAULT_S_KEY_CODE, OPTION_KEY_MASK | LEFT_OPTION_MASK),
            DEFAULT_S_KEY_CODE,
            hotkeys,
            false,
            select_target(true, 1, 0)
        ),
        (true, Some(Target::Capsule))
    );
    // Holding the key swallows auto-repeats even after the offer clears, without refiring.
    assert_eq!(
        taken.decide(
            repeat(DEFAULT_S_KEY_CODE, OPTION_KEY_MASK | LEFT_OPTION_MASK),
            DEFAULT_S_KEY_CODE,
            hotkeys,
            false,
            None
        ),
        (true, None)
    );
    // Release is swallowed even if Option was released before S.
    assert_eq!(
        taken.decide(
            release(DEFAULT_S_KEY_CODE, 0),
            DEFAULT_S_KEY_CODE,
            hotkeys,
            false,
            None
        ),
        (true, None)
    );
    // Next plain S passes through untouched.
    assert_eq!(
        taken.decide(
            press(DEFAULT_S_KEY_CODE, 0),
            DEFAULT_S_KEY_CODE,
            hotkeys,
            false,
            Some(Target::Capsule)
        ),
        (false, None)
    );
    // If a release was ever dropped, a fresh non-repeat press clears the stale bit.
    assert_eq!(
        taken.decide(
            press(DEFAULT_S_KEY_CODE, OPTION_KEY_MASK),
            DEFAULT_S_KEY_CODE,
            hotkeys,
            false,
            Some(Target::Capsule)
        ),
        (true, Some(Target::Capsule))
    );
    assert_eq!(
        taken.decide(
            press(DEFAULT_S_KEY_CODE, 0),
            DEFAULT_S_KEY_CODE,
            hotkeys,
            false,
            None
        ),
        (false, None)
    );
}

#[test]
fn option_s_triggers_slippy_for_the_finished_dictation_pill() {
    use std::time::{Duration, Instant};

    use super::dictation_pill::Pill;
    use super::shortcut::{DEFAULT_S_KEY_CODE, Key, Taken, Target, select_target};
    use crate::app_settings::{OPTION_KEY_MASK, RuntimeHotkeys};

    let hotkeys = RuntimeHotkeys::default();
    let press_opt_s = Key {
        code: DEFAULT_S_KEY_CODE,
        down: true,
        repeat: false,
        flags: OPTION_KEY_MASK,
    };
    let release_s = Key {
        code: DEFAULT_S_KEY_CODE,
        down: false,
        repeat: false,
        flags: 0,
    };

    let mut pill = Pill::default();
    let mut tx = rune::Tx::default();
    let mut taken = Taken::default();
    let now = Instant::now();

    // Hidden pill: not offered, `⌥S` passes through untouched.
    assert!(!pill.is_offering());
    assert_eq!(select_target(true, 0, 0), None);
    assert_eq!(
        taken.decide(press_opt_s, DEFAULT_S_KEY_CODE, hotkeys, false, None),
        (false, None)
    );
    assert!(!pill.send_with(&mut tx, |_| unreachable!()));

    // Expired offer never activates.
    assert!(
        pill.offer("stale".into(), now, now + Duration::from_secs(5))
            .is_none()
    );
    assert!(!pill.is_offering());

    // Active offer: `⌥S` targets the dictation pill and sends its transcript once.
    assert!(pill.offer("Ship this note".into(), now, now).is_some());
    assert!(pill.is_offering());
    let target = select_target(true, 0, 1);
    assert_eq!(target, Some(Target::DictationPill));
    assert_eq!(
        taken.decide(press_opt_s, DEFAULT_S_KEY_CODE, hotkeys, false, target),
        (true, Some(Target::DictationPill))
    );
    let mut sent_words = Vec::new();
    let (_sender, receiver) = std::sync::mpsc::channel();
    assert!(pill.send_with(&mut tx, |words| {
        sent_words.push(words);
        Ok(receiver)
    }));
    assert_eq!(sent_words, ["Ship this note"]);
    assert_eq!(
        taken.decide(release_s, DEFAULT_S_KEY_CODE, hotkeys, false, None),
        (true, None)
    );

    // While sending: no longer offering, `⌥S` does not fire, and a new offer waits.
    assert!(!pill.is_offering());
    assert!(pill.offer("another".into(), now, now).is_none());
    assert!(!pill.send_with(&mut tx, |_| unreachable!()));
    assert_eq!(
        taken.decide(press_opt_s, DEFAULT_S_KEY_CODE, hotkeys, false, None),
        (false, None)
    );

    // Already sent (`Phase::Result(Ok)`): not offering, `⌥S` does not fire.
    pill.finished(Ok(task(FRESH, "done")), &mut tx);
    assert!(!pill.is_offering());
    assert!(!pill.send_with(&mut tx, |_| unreachable!()));
    assert_eq!(
        taken.decide(press_opt_s, DEFAULT_S_KEY_CODE, hotkeys, false, None),
        (false, None)
    );

    // Dismissed (`Phase::Hidden`): not offering.
    pill.hide();
    assert!(!pill.is_offering());

    // If both surfaces are somehow offering, the most recently offered surface wins,
    // and signing out disables both.
    assert_eq!(select_target(true, 1, 2), Some(Target::DictationPill));
    assert_eq!(select_target(true, 3, 2), Some(Target::Capsule));
    assert_eq!(select_target(false, 3, 2), None);
}
