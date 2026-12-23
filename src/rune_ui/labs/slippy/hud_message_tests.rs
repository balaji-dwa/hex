use std::time::{Duration, Instant};

use rune::text::TextSystem;
use rune::{Cursor, Env, Key, KeyEvent, Mods, Runtime};

use super::super::hud::{COMPOSER, SlippyHud, fixture};
use super::super::hud_view;
use super::{COPY_CONFIRM_DURATION, parse_message_links};
use crate::rune_ui::offscreen;
use crate::slippy::{AttachmentMeta, Message, Role, Target};

const SIZE: (f32, f32) = (980.0, 760.0);

fn hud_runtime(hud: SlippyHud, dark: bool) -> Runtime<SlippyHud> {
    let text = TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES);
    let mut rt = offscreen::runtime(
        hud,
        |hud, cx| hud_view::view(hud, cx, |hud| hud),
        SIZE,
        Env {
            system_dark: dark,
            scale: 2.0,
        },
        text,
    );
    rt.on_key = Some(SlippyHud::key);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

fn rect(rt: &Runtime<SlippyHud>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect
}

fn hud_with_messages(items: Vec<(Role, &str, Vec<AttachmentMeta>)>) -> SlippyHud {
    let mut hud = fixture(false);
    if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
        detail.messages = items
            .into_iter()
            .enumerate()
            .map(|(i, (role, text, files))| Message {
                seq: None,
                ts: format!("1800000010.{i:06}"),
                role,
                text: text.into(),
                files,
            })
            .collect();
    }
    hud
}

#[test]
fn parses_bare_markdown_and_slack_links_and_rejects_unsafe_or_invalid_urls() {
    let raw = concat!(
        "See [Launch brief](https://example.com/brief?id=42&tab=notes), ",
        "<https://example.com/deck?a=1&amp;b=2|Q4 &lt;deck&gt; &amp;amp; notes>, ",
        "<https://example.com/raw>, ",
        "https://en.wikipedia.org/wiki/Rust_(programming_language). ",
        "Query https://example.com/search?filter[]=a, ",
        "(Also http://localhost:8080/status?ok=1!) ",
        "Email mailto:team@example.com; ",
        "ignore javascript:alert(1) and file:///etc/passwd and [bad](ftp://example.com) ",
        "and [broken](https://example.com/%ZZ) ",
        "and foohttps://example.com/nope and 🚀 https://example.com/emoji."
    );
    let parsed = parse_message_links(raw);

    let extracted: Vec<(&str, &str, bool)> = parsed
        .links
        .iter()
        .map(|l| (&parsed.text[l.range.clone()], l.url.as_str(), l.aliased))
        .collect();

    assert_eq!(
        extracted,
        vec![
            (
                "Launch brief",
                "https://example.com/brief?id=42&tab=notes",
                true
            ),
            (
                "Q4 <deck> &amp; notes",
                "https://example.com/deck?a=1&b=2",
                true
            ),
            ("https://example.com/raw", "https://example.com/raw", false),
            (
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                false
            ),
            (
                "https://example.com/search?filter[]=a",
                "https://example.com/search?filter%5B%5D=a",
                true
            ),
            (
                "http://localhost:8080/status?ok=1",
                "http://localhost:8080/status?ok=1",
                false
            ),
            ("mailto:team@example.com", "mailto:team@example.com", false),
            (
                "https://example.com/emoji",
                "https://example.com/emoji",
                false
            ),
        ]
    );
    for link in &parsed.links {
        assert!(
            rune::Tx::default().open_url_redacted(&link.url).is_ok(),
            "parsed link must pass Rune opener validation: {}",
            link.url
        );
    }
    assert!(parsed.text.contains("javascript:alert(1)"));
    assert!(parsed.text.contains("file:///etc/passwd"));
    assert!(parsed.text.contains("[bad](ftp://example.com)"));
    assert!(parsed.text.contains("[broken](https://example.com/%ZZ)"));
    assert!(parsed.text.contains("foohttps://example.com/nope"));
}

#[test]
fn malformed_repeated_delimiters_parse_in_linear_time() {
    let inputs = [
        "[".repeat(25_000),
        "<".repeat(25_000),
        format!("https://example.com/{}", ")".repeat(25_000)),
        format!("{}]({}", "[".repeat(10_000), "(".repeat(10_000)),
    ];
    let started = Instant::now();
    for raw in &inputs {
        let parsed = parse_message_links(raw);
        assert_eq!(parsed.text.len(), raw.len());
    }
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "malformed inputs took {:?}",
        started.elapsed()
    );
}

#[test]
fn copy_icon_sits_below_each_text_message_supports_keyboard_and_resets_cleanly() {
    let image = AttachmentMeta {
        id: "f1".into(),
        name: "shot.png".into(),
        mime_type: "image/png".into(),
    };
    let hud = hud_with_messages(vec![
        (
            Role::User,
            "Check [the brief](https://example.com/b)",
            vec![],
        ),
        (Role::Assistant, "Here is the answer.", vec![]),
        (Role::Assistant, "   ", vec![image]),
    ]);
    let mut rt = hud_runtime(hud, true);

    // Text messages have focusable copy icons strictly below their bubbles even before hover.
    for ts in ["1800000010.000000", "1800000010.000001"] {
        let key = format!("copy-message-{ts}");
        let bubble = rect(&rt, &format!("message-{ts}"));
        let copy = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key.as_str()))
            .expect("copy button element");
        assert!(copy.focusable, "{key} must be reachable by Tab");
        assert!(
            copy.rect[1] >= bubble[1] + bubble[3],
            "copy button {:?} should sit below bubble {bubble:?}",
            copy.rect
        );
    }
    assert!(rt.find("copy-message-1800000010.000002").is_none());
    let tree_before_hover = rt.accessibility_json().to_string();
    assert!(
        tree_before_hover.contains("copy-message-1800000010.000000"),
        "copy action must be exposed in accessibility tree at rest"
    );

    // Hovering and clicking message 0 copies raw text verbatim.
    let copy0 = "copy-message-1800000010.000000";
    let (cx, cy) = rt.find(copy0).unwrap();
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);

    let copied = rt.take_copy_request().expect("copy request");
    assert_eq!(
        copied.content().text(),
        "Check [the brief](https://example.com/b)"
    );
    assert!(rt.state.is_copied("1800000010.000000"));
    assert!(rt.accessibility_json().to_string().contains("Copied"));

    // Keyboard activation (Space presses a focused button in Rune) on message 1 replaces
    // message 0's copied state immediately.
    let copy1 = "copy-message-1800000010.000001";
    rt.update(|_, tx| tx.focus(copy1, true));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some(copy1));
    rt.key(KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    });
    rt.frame(0.0);
    let copied1 = rt.take_copy_request().expect("second copy request");
    assert_eq!(copied1.content().text(), "Here is the answer.");
    assert!(!rt.state.is_copied("1800000010.000000"));
    assert!(rt.state.is_copied("1800000010.000001"));

    // Switching conversations clears the copied state.
    let other_ts = rt.state.snapshot.tasks[1].ts.clone();
    rt.update(|hud, tx| hud.choose(Target::server(&other_ts), tx));
    rt.frame(0.0);
    assert!(!rt.state.is_copied("1800000010.000001"));

    // Expiration clears copied state cleanly after COPY_CONFIRM_DURATION.
    rt.update(|hud, tx| {
        hud.copy_message("1800000010.000001".into(), "Here is the answer.".into(), tx);
    });
    assert!(rt.state.is_copied("1800000010.000001"));
    let later = Instant::now() + COPY_CONFIRM_DURATION + Duration::from_millis(50);
    rt.update(|hud, tx| {
        assert!(hud.expire_copied_at(later, tx));
    });
    assert!(!rt.state.is_copied("1800000010.000001"));

    // Closing the HUD clears any active copied state too.
    rt.update(|hud, tx| {
        hud.copy_message("1800000010.000001".into(), "Here is the answer.".into(), tx);
        hud.close(tx);
    });
    assert!(!rt.state.is_copied("1800000010.000001"));
}

#[test]
fn links_open_on_click_expose_context_menu_use_opaque_ids_and_yield_to_drag() {
    let hud = hud_with_messages(vec![
        (Role::User, "Compare https://example.com/pricing", vec![]),
        (
            Role::Assistant,
            "Open [Launch brief](https://example.com/brief) now.",
            vec![],
        ),
    ]);
    let mut rt = hud_runtime(hud, true);
    rt.update(|_, tx| tx.focus(COMPOSER, false));
    rt.frame(0.0);

    let link = rt
        .elements()
        .into_iter()
        .find(|e| e.role == "link" && e.text.as_deref() == Some("Launch brief"))
        .expect("assistant markdown link");
    assert_eq!(link.help.as_deref(), Some("https://example.com/brief"));
    assert!(
        !link
            .key
            .as_deref()
            .unwrap_or_default()
            .contains("example.com"),
        "link id must stay opaque so URLs never enter Rune trace logs: {:?}",
        link.key
    );

    // Hover shows pointer cursor; click opens the URL without stealing composer focus.
    let lx = link.rect[0] + link.rect[2] * 0.5;
    let ly = link.rect[1] + link.rect[3] * 0.5;
    rt.pointer_move(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), Cursor::Pointer);

    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_url_requests(), vec!["https://example.com/brief"]);
    assert_eq!(rt.presented_focus_key(), Some(COMPOSER));

    // Right-clicking a link offers Rune's built-in Open Link / Copy Link menu.
    rt.secondary_down(lx, ly);
    rt.secondary_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.popup_menu().is_some(),
        "right-clicking link with href should open link context menu"
    );
    let _ = rt.resolve_popup(None);
    rt.frame(1.0 / 60.0);

    // User bubble bare URL is also clickable.
    let user_link = rt
        .elements()
        .into_iter()
        .find(|e| e.role == "link" && e.text.as_deref() == Some("https://example.com/pricing"))
        .expect("user bare link");
    let ux = user_link.rect[0] + user_link.rect[2] * 0.5;
    let uy = user_link.rect[1] + user_link.rect[3] * 0.5;
    rt.pointer_move(ux, uy);
    rt.pointer_down(ux, uy);
    rt.pointer_up(ux, uy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_url_requests(), vec!["https://example.com/pricing"]);

    // Dragging across a link highlights text instead of opening the URL.
    let start_x = link.rect[0] + 2.0;
    let end_x = link.rect[0] + link.rect[2] - 2.0;
    rt.pointer_move(start_x, ly);
    rt.pointer_down(start_x, ly);
    rt.frame(1.0 / 60.0);
    for step in 1..=4 {
        let x = start_x + (end_x - start_x) * (step as f32 / 4.0);
        rt.pointer_move(x, ly);
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_up(end_x, ly);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_url_requests().is_empty());
    assert!(
        rt.selected_text().is_some_and(|s| !s.is_empty()),
        "dragging across link should select text"
    );
}

#[test]
fn highlighting_message_text_and_pressing_cmd_c_copies_only_selection() {
    let hud = hud_with_messages(vec![
        (Role::User, "Alpha beta gamma", vec![]),
        (Role::Assistant, "Delta epsilon zeta", vec![]),
    ]);
    let mut rt = hud_runtime(hud, true);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.update(|_, tx| tx.focus(COMPOSER, false));
    rt.frame(0.0);

    // Drag across the assistant bubble text and copy with Cmd+C.
    let bubble = rect(&rt, "message-1800000010.000001");
    let body = rt
        .elements()
        .into_iter()
        .find(|e| {
            e.key.as_deref() == Some("body")
                && e.rect[1] >= bubble[1]
                && e.rect[1] + e.rect[3] <= bubble[1] + bubble[3] + 1.0
        })
        .expect("assistant body text");

    let y = body.rect[1] + body.rect[3] * 0.5;
    let x0 = body.rect[0] + 1.0;
    let x1 = body.rect[0] + body.rect[2] * 0.65;
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x1, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x1, y);
    rt.frame(1.0 / 60.0);

    let selected = rt.selected_text().expect("highlighted assistant text");
    assert!(
        selected.starts_with("Delta") && selected.len() < "Delta epsilon zeta".len(),
        "expected partial highlight, got {selected:?}"
    );

    rt.key(KeyEvent {
        key: Key::Command('c'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some(selected.as_str())
    );
}

#[test]
fn render_interactive_message_states_for_visual_review() {
    let Ok(out_dir) = std::env::var("HEX_RENDER_MESSAGE_PREVIEW_DIR") else {
        return;
    };
    let Ok(gpu) = rune::render::Gpu::try_new(rune::render::Gpu::instance(), None) else {
        return;
    };
    let (w, h) = ((SIZE.0 * 2.0) as u32, (SIZE.1 * 2.0) as u32);
    for dark in [true, false] {
        let theme = if dark { "dark" } else { "light" };
        let hud = hud_with_messages(vec![
            (
                Role::User,
                "Check https://example.com/pricing and send the summary.",
                vec![],
            ),
            (
                Role::Assistant,
                "Here is the [Launch brief](https://example.com/brief) and <https://example.com/deck|Q4 deck>. Highlight any phrase or click copy below.",
                vec![],
            ),
        ]);
        let mut rt = hud_runtime(hud, dark);
        let bubble = rect(&rt, "message-1800000010.000001");
        let body = rt
            .elements()
            .into_iter()
            .find(|e| {
                e.key.as_deref() == Some("body")
                    && e.rect[1] >= bubble[1]
                    && e.rect[1] + e.rect[3] <= bubble[1] + bubble[3] + 1.0
            })
            .expect("assistant body");
        let y = body.rect[1] + body.rect[3] - 8.0;
        rt.pointer_move(body.rect[0] + 1.0, y);
        rt.pointer_down(body.rect[0] + 1.0, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(body.rect[0] + 130.0, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(body.rect[0] + 130.0, y);
        rt.frame(1.0 / 60.0);
        let (cx, cy) = rt.find("copy-message-1800000010.000001").unwrap();
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        let pixels = offscreen::draw(&gpu, &mut rt, w, h);
        let path =
            std::path::Path::new(&out_dir).join(format!("slippy-hover-highlight-{theme}.png"));
        let mut file = std::fs::File::create(&path).unwrap();
        let mut enc = png::Encoder::new(&mut file, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();

        let hud_copied = hud_with_messages(vec![
            (
                Role::User,
                "Check https://example.com/pricing and send the summary.",
                vec![],
            ),
            (
                Role::Assistant,
                "Here is the [Launch brief](https://example.com/brief) and <https://example.com/deck|Q4 deck>. Highlight any phrase or click copy below.",
                vec![],
            ),
        ]);
        let mut rt_copied = hud_runtime(hud_copied, dark);
        let (cx, cy) = rt_copied.find("copy-message-1800000010.000001").unwrap();
        rt_copied.pointer_move(cx, cy);
        rt_copied.pointer_down(cx, cy);
        rt_copied.pointer_up(cx, cy);
        rt_copied.frame(1.0 / 60.0);
        let pixels = offscreen::draw(&gpu, &mut rt_copied, w, h);
        let path = std::path::Path::new(&out_dir).join(format!("slippy-copied-{theme}.png"));
        let mut file = std::fs::File::create(&path).unwrap();
        let mut enc = png::Encoder::new(&mut file, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
}
