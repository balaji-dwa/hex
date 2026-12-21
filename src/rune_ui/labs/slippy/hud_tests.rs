use std::path::Path;
use std::time::{Duration, Instant};

use rune::render::Gpu;
use rune::text::TextSystem;
use rune::{Env, Key, KeyEvent, Mods, Runtime};

use super::{
    BG_ACTIVITY_ROTATE_INTERVAL, COMPOSER, HudMode, ScreenInsets, SlippyHud, fixture, hud_view,
};
use crate::rune_ui::labs::slippy::hud_tasks_view::bg_activity_text;
use crate::rune_ui::offscreen;
use crate::slippy::{ActiveTaskStatusItem, LiveStream, Status};

const SIZE: (f32, f32) = (980.0, 760.0);

fn runtime(peek: bool, dark: bool, size: (f32, f32)) -> Runtime<SlippyHud> {
    let text = TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES);
    let mut runtime = offscreen::runtime(
        fixture(peek),
        |hud, cx| hud_view::view(hud, cx, |hud| hud),
        size,
        Env {
            system_dark: dark,
            scale: 2.0,
        },
        text,
    );
    runtime.on_key = Some(SlippyHud::key);
    runtime.settle_all();
    runtime.frame(0.0);
    runtime
}

fn press(runtime: &mut Runtime<SlippyHud>, key: Key, mods: Mods) {
    runtime.key(KeyEvent { key, mods });
    runtime.frame(0.0);
}

#[test]
fn the_panels_leave_the_center_click_through_in_both_modes() {
    for size in [SIZE, (820.0, 560.0)] {
        for peek in [true, false] {
            let runtime = runtime(peek, true, size);
            let regions = runtime.hit_regions();
            assert_eq!(regions.len(), 1);
            assert!(
                regions.iter().all(|&[left, top, right, bottom]| {
                    let (cx, cy) = (size.0 / 2.0, size.1 / 2.0);
                    let contains_center = left <= cx && cx <= right && top <= cy && cy <= bottom;
                    left >= 0.0
                        && top >= 0.0
                        && right > left
                        && bottom > top
                        && right <= size.0
                        && bottom <= size.1
                        && !contains_center
                }),
                "{size:?}, peek={peek}, regions={regions:?}"
            );
        }
    }
}

#[test]
fn clicking_peek_focuses_composer_and_drafts_follow_the_request() {
    let mut runtime = runtime(true, true, SIZE);
    runtime.state.snapshot.threads_capable = true;
    let (x, y) = runtime.find("slippy-hud-thread").unwrap();
    runtime.pointer_down(x, y);
    runtime.pointer_up(x, y);
    runtime.frame(0.0);
    assert_eq!(runtime.state.mode, HudMode::Interactive);
    assert!(runtime.find(COMPOSER).is_some());
    press(
        &mut runtime,
        Key::Text("Reply draft".into()),
        Mods::default(),
    );
    press(
        &mut runtime,
        Key::Enter,
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    assert_eq!(runtime.state.draft().unwrap().text, "Reply draft\n");

    let cmd = Mods {
        cmd: true,
        ..Mods::default()
    };
    press(&mut runtime, Key::Command('n'), cmd);
    press(&mut runtime, Key::Text("New draft".into()), Mods::default());
    let target = runtime.state.snapshot.target.clone();
    press(&mut runtime, Key::Command('1'), cmd);
    assert_eq!(runtime.state.draft().unwrap().text, "Reply draft\n");
    runtime.update(|h, tx| h.choose(target, tx));
    assert_eq!(runtime.state.draft().unwrap().text, "New draft");
    press(&mut runtime, Key::Escape, Mods::default());
    assert!(!runtime.state.rail.open);
    press(&mut runtime, Key::Escape, Mods::default());
    assert_eq!(runtime.state.mode, HudMode::Hidden);
}

#[test]
fn dock_insets_keep_the_card_and_composer_inside_the_display() {
    let mut rt = runtime(false, true, SIZE);
    rt.update(|hud, _| {
        hud.insets = ScreenInsets {
            top: 33.,
            left: 72.,
            right: 0.,
            bottom: 78.,
        }
    });
    rt.settle_all();
    rt.frame(0.);
    assert!(
        rt.hit_regions()
            .iter()
            .all(|[x, y, _, bottom]| *x >= 72. && *y >= 33. && *bottom <= SIZE.1 - 78.)
    );
}

#[test]
fn single_conversation_tasks_hud_renders_one_right_panel_with_integrated_composer() {
    let hud = fixture(false);
    let mut rt = single(hud);

    // Exactly one right-anchored glass panel; left and center stay click-through.
    let regions = rt.hit_regions();
    assert_eq!(regions.len(), 1, "regions={regions:?}");
    let [left, _top, right, _bottom] = regions[0];
    assert!(
        left > SIZE.0 / 2.0,
        "panel should sit strictly on the right side: left={left}, right={right}"
    );
    assert!(rt.find("slippy-hud-thread").is_some());
    assert!(rt.find("slippy-hud-chats").is_none());
    assert!(rt.find("new").is_none());
    assert!(rt.find("close").is_some());
    assert!(rt.find(COMPOSER).is_some());

    // Cmd+N must stay on the single conversation on older servers.
    press(
        &mut rt,
        Key::Command('n'),
        Mods {
            cmd: true,
            ..Mods::default()
        },
    );
    assert_eq!(rt.state.snapshot.target, crate::slippy::Target::Default);
}

#[test]
fn single_conversation_tasks_peek_sits_on_the_right_and_opens_on_click() {
    let hud = fixture(true);
    let mut rt = single(hud);

    let regions = rt.hit_regions();
    assert_eq!(regions.len(), 1, "regions={regions:?}");
    assert!(regions[0][0] > SIZE.0 / 2.0);
    assert!(rt.find("slippy-hud-chats").is_none());

    let (x, y) = rt.find("slippy-hud-thread").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert!(rt.find(COMPOSER).is_some());
}

fn bg_task(
    id: &str,
    label: &str,
    phase: Option<&str>,
    status: &str,
    updated_at: i64,
) -> ActiveTaskStatusItem {
    ActiveTaskStatusItem {
        task_id: id.into(),
        label: label.into(),
        phase: phase.map(str::to_owned),
        status: status.into(),
        updated_at,
    }
}

#[test]
fn active_background_tasks_dedup_orders_running_first_and_prefers_live_stream() {
    let mut hud = fixture(false);
    let ts = hud.snapshot.selection.clone().unwrap();

    // Fallback to task.active_tasks when detail and live_stream are empty.
    hud.snapshot.tasks[0].active_tasks = vec![
        bg_task("bg-q", "Queued job", None, "queued", 10),
        bg_task("bg-r", "Running job", Some("Indexing"), "running", 20),
        bg_task("bg-r", "Running job", Some("Older"), "queued", 15),
    ];
    let resolved = hud.active_background_tasks();
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].task_id, "bg-r");
    assert_eq!(resolved[0].status, "running");
    assert_eq!(resolved[1].task_id, "bg-q");
    assert_eq!(resolved[1].status, "queued");

    // Detail overrides task fallback.
    if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
        detail.active_tasks = vec![bg_task("bg-d", "From detail", None, "running", 30)];
    }
    assert_eq!(hud.active_background_tasks()[0].task_id, "bg-d");

    // LiveStream overrides detail when streaming for the selected thread.
    hud.snapshot.live_stream = Some(LiveStream {
        ts,
        status: Status::Running,
        phase: "Working".into(),
        text: String::new(),
        active_tasks: vec![bg_task(
            "bg-live",
            "From stream",
            Some("Searching"),
            "running",
            40,
        )],
    });
    assert_eq!(hud.active_background_tasks()[0].task_id, "bg-live");
}

#[test]
fn bg_activity_rotates_by_task_id_without_jumping_when_another_task_finishes() {
    let mut hud = fixture(false);
    if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
        detail.active_tasks = vec![
            bg_task("bg-1", "Research comps", Some("Reading"), "running", 100),
            bg_task("bg-2", "Update CRM", Some("Syncing"), "running", 110),
            bg_task("bg-3", "Draft email", None, "queued", 120),
        ];
    }

    let t0 = Instant::now();
    let (changed, wake) = hud.sync_bg_activity_at(t0);
    assert!(changed);
    assert_eq!(wake, Some(BG_ACTIVITY_ROTATE_INTERVAL));
    assert_eq!(hud.current_bg_activity().unwrap().0.task_id, "bg-1");
    assert_eq!(hud.current_bg_activity().unwrap().1, 0);

    // Mid-interval check keeps bg-1 and schedules remaining time.
    let (changed, wake) = hud.sync_bg_activity_at(t0 + Duration::from_millis(1500));
    assert!(!changed);
    assert_eq!(wake, Some(Duration::from_millis(2000)));
    assert_eq!(hud.current_bg_activity().unwrap().0.task_id, "bg-1");

    // At 3.5s, advances to bg-2.
    let t1 = t0 + BG_ACTIVITY_ROTATE_INTERVAL;
    let (changed, wake) = hud.sync_bg_activity_at(t1);
    assert!(changed);
    assert_eq!(wake, Some(BG_ACTIVITY_ROTATE_INTERVAL));
    assert_eq!(hud.current_bg_activity().unwrap().0.task_id, "bg-2");
    assert_eq!(hud.current_bg_activity().unwrap().1, 1);

    // bg-1 finishes while bg-2 is showing -> stays pinned on bg-2 without jumping!
    if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
        detail.active_tasks.retain(|t| t.task_id != "bg-1");
    }
    let (changed, wake) = hud.sync_bg_activity_at(t1 + Duration::from_millis(1000));
    assert!(!changed);
    assert_eq!(wake, Some(Duration::from_millis(2500)));
    let (current, idx, total) = hud.current_bg_activity().unwrap();
    assert_eq!(current.task_id, "bg-2");
    assert_eq!((idx, total), (0, 2));

    // When all background tasks finish, state clears cleanly.
    if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
        detail.active_tasks.clear();
    }
    let (changed, wake) = hud.sync_bg_activity_at(t1 + Duration::from_millis(2000));
    assert!(changed);
    assert_eq!(wake, None);
    assert!(hud.current_bg_activity().is_none());
}

#[test]
fn bg_activity_text_formats_distinct_phase_and_label() {
    let distinct = bg_task("1", "Pull Q4 pipeline", Some("Searching CRM"), "running", 1);
    assert_eq!(
        bg_activity_text(&distinct),
        "Searching CRM · Pull Q4 pipeline"
    );

    let same = bg_task("2", "Searching CRM", Some("searching crm"), "running", 1);
    assert_eq!(bg_activity_text(&same), "Searching CRM");

    let no_phase = bg_task("3", "Sync contacts", None, "queued", 1);
    assert_eq!(bg_activity_text(&no_phase), "Sync contacts");
}

#[test]
fn pre_composer_bg_activity_strip_renders_when_done_and_hides_when_empty() {
    let mut hud = fixture(false);
    hud.snapshot.tasks[0].status = Status::Done;
    if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
        detail.task.status = Status::Done;
        detail.active_tasks.clear();
    }
    let mut rt = single(hud);

    // Hidden when active_tasks is empty.
    assert!(rt.find("slippy-hud-bg-activity").is_none());

    // Renders directly above input-row when active_tasks is non-empty, even with status == Done.
    rt.update(|hud, _| {
        if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
            detail.active_tasks = vec![
                bg_task(
                    "bg-1",
                    "Build deal memo",
                    Some("Analyzing notes"),
                    "running",
                    10,
                ),
                bg_task("bg-2", "Update CRM", None, "queued", 20),
            ];
        }
    });
    rt.settle_all();
    rt.frame(0.0);

    let bg_pos = rt
        .find("slippy-hud-bg-activity")
        .expect("bg activity strip should render");
    let input_pos = rt.find("input-row").expect("input row should render");
    assert!(
        bg_pos.1 < input_pos.1,
        "bg activity strip should sit above input-row: bg_y={}, input_y={}",
        bg_pos.1,
        input_pos.1
    );
    assert!(rt.find("slippy-hud-bg-activity-text").is_some());
    assert!(rt.find("slippy-hud-bg-activity-count").is_some());

    // Single task hides the N/M counter.
    rt.update(|hud, _| {
        if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
            detail.active_tasks.truncate(1);
        }
    });
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.find("slippy-hud-bg-activity").is_some());
    assert!(rt.find("slippy-hud-bg-activity-count").is_none());

    // Clearing active_tasks hides the strip again.
    rt.update(|hud, _| {
        if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
            detail.active_tasks.clear();
        }
    });
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.find("slippy-hud-bg-activity").is_none());
}

#[test]
fn peek_panel_shows_bg_activity_when_idle_and_hides_when_active_phase_present() {
    let mut hud = fixture(true);
    hud.snapshot.tasks[0].status = Status::Done;
    if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
        detail.task.status = Status::Done;
        detail.active_tasks = vec![
            bg_task("bg-1", "Draft memo", Some("Researching"), "running", 10),
            bg_task("bg-2", "Refresh sheet", None, "queued", 20),
        ];
    }
    let mut rt = single(hud);

    assert!(rt.find("slippy-hud-bg-activity").is_some());
    assert!(rt.find("slippy-hud-bg-activity-more").is_some());

    // When the conversation itself has an active phase, phase_label takes precedence.
    rt.update(|hud, _| {
        hud.snapshot.tasks[0].status = Status::Running;
    });
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.find("live-phase").is_some());
    assert!(rt.find("slippy-hud-bg-activity").is_none());
}

#[test]
fn slippy_hud_goldens() {
    let Ok(gpu) = Gpu::try_new(Gpu::instance(), None) else {
        assert!(
            std::env::var_os("HEX_REQUIRE_GPU").is_none(),
            "no GPU adapter"
        );
        return;
    };
    for dark in [true, false] {
        for scene in [
            "slippy-hud",
            "slippy-hud-peek",
            "slippy-hud-rail",
            "slippy-hud-rail-flipped",
            "slippy-hud-new",
        ] {
            let mut runtime = runtime(scene == "slippy-hud-peek", dark, SIZE);
            if scene.starts_with("slippy-hud-rail") || scene == "slippy-hud-new" {
                runtime.update(|hud, _| *hud = super::rail_fixture(scene));
                runtime.settle_all();
                runtime.frame(0.);
            }
            let theme = if dark { "dark" } else { "light" };
            let name = format!("{scene}-{theme}");
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/golden")
                .join(format!("rune-{name}.png"));
            let (w, h) = ((SIZE.0 * 2.0) as u32, (SIZE.1 * 2.0) as u32);
            let pixels = offscreen::draw(&gpu, &mut runtime, w, h);
            offscreen::compare_golden(&name, &path, w, h, &pixels).unwrap();
        }
    }
}

fn single(hud: SlippyHud) -> Runtime<SlippyHud> {
    let text = TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES);
    let mut rt = offscreen::runtime(
        hud,
        |hud, cx| hud_view::view(hud, cx, |hud| hud),
        SIZE,
        Env {
            system_dark: true,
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
        .unwrap_or_else(|| panic!("{key}"))
        .rect
}

#[test]
fn a_running_turn_shows_one_status_in_the_thread_and_no_strip_above_the_composer() {
    let mut hud = fixture(false);
    hud.snapshot.tasks[0].status = Status::Running;
    if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
        detail.task.status = Status::Running;
        detail.active_tasks = vec![bg_task(
            "bg-1",
            "Pull Q4 pipeline",
            Some("Searching CRM"),
            "running",
            10,
        )];
    }
    let mut rt = single(hud);
    assert!(rt.find("live-phase").is_some());
    assert!(rt.find("slippy-hud-bg-activity").is_none());
    // "Working…" alone gives way to what the background task is doing.
    let tree = rt.accessibility_json().to_string();
    assert!(tree.contains("Searching CRM · Pull Q4 pipeline"), "{tree}");
    assert!(!tree.contains("Working…"), "{tree}");

    // A live stream with its own phase keeps it, still once.
    rt.update(|hud, _| {
        hud.snapshot.live_stream = Some(LiveStream {
            ts: hud.snapshot.selection.clone().unwrap(),
            status: Status::Running,
            phase: "Reading the brief".into(),
            text: String::new(),
            active_tasks: Vec::new(),
        });
    });
    rt.settle_all();
    rt.frame(0.0);
    let tree = rt.accessibility_json().to_string();
    assert!(tree.contains("Reading the brief"), "{tree}");
    assert!(rt.find("slippy-hud-bg-activity").is_none());
}

#[test]
fn a_long_unbroken_token_wraps_inside_its_bubble_and_short_ones_stay_compact() {
    use crate::slippy::{Message, Role};
    let token = format!("https://example.com/{}", "a1b2c3d4e5".repeat(7));
    assert!(token.len() >= 90);
    let mut hud = fixture(false);
    if let Some(Ok(detail)) = hud.snapshot.detail.as_mut() {
        detail.messages = [(Role::Assistant, token.as_str()), (Role::User, "Hi")]
            .into_iter()
            .enumerate()
            .map(|(index, (role, text))| Message {
                seq: None,
                ts: format!("long.{index}"),
                role,
                text: text.into(),
                files: Vec::new(),
            })
            .collect();
    }
    let rt = single(hud);
    let [tx, ty, tw, th] = rect(&rt, "slippy-hud-thread");
    let [lx, ly, lw, lh] = rect(&rt, "message-long.0");
    assert!(
        lx > tx && ly > ty && lx + lw < tx + tw && ly + lh < ty + th,
        "bubble {:?} escapes thread {:?}",
        [lx, ly, lw, lh],
        [tx, ty, tw, th]
    );
    assert!(lw <= rt.state.bubble_max_w() + 0.5, "{lw}");
    assert!(
        lh > 40.0,
        "a 90-character token wraps onto several lines: {lh}"
    );
    let [.., hi_w, _] = rect(&rt, "message-long.1");
    assert!(hi_w < 120.0, "{hi_w}");
}

#[test]
fn sending_takes_precedence_over_stream_and_background_status_even_before_detail_loads() {
    let mut hud = fixture(false);
    hud.snapshot.live_stream = Some(LiveStream {
        ts: hud.snapshot.selection.clone().unwrap(),
        status: Status::Running,
        phase: String::new(),
        text: "Starting the brief".into(),
        active_tasks: vec![bg_task("bg-1", "Review notes", None, "running", 1)],
    });
    let mut rt = single(hud);
    assert!(rt.find("live-phase").is_some());
    assert!(rt.find("slippy-hud-bg-activity").is_none());
    assert!(rt.accessibility_json().to_string().contains("Review notes"));
    rt.update(|hud, _| {
        hud.pending.insert(
            hud.snapshot.target.clone(),
            super::Submission {
                text: "Next message".into(),
                visual: false,
                response: std::sync::mpsc::channel().1,
            },
        );
    });
    for loaded in [true, false] {
        if !loaded {
            rt.update(|hud, _| hud.snapshot.detail = None);
        }
        rt.settle_all();
        rt.frame(0.);
        assert!(rt.find("message-optimistic").is_some());
        assert!(rt.find("slippy-hud-bg-activity").is_none());
        assert!(rt.accessibility_json().to_string().contains("Sending…"));
    }
    rt.update(|hud, _| hud.pending.clear());
    rt.frame(0.);
    assert!(rt.find("live-phase").is_none());
    assert!(rt.find("slippy-hud-bg-activity").is_some());
}

#[test]
fn long_drafts_scroll_inside_the_three_line_composer() {
    let hud = fixture(false);
    let mut rt = single(hud);
    let (x, y) = rt.find(COMPOSER).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.);
    let draft = "gypq".repeat(80);
    press(&mut rt, Key::Text(draft.clone()), Mods::default());
    rt.settle_all();
    rt.frame(0.);
    let [_, top, _, h] = rect(&rt, "scroll");
    let [_, field_top, _, field_h] = rect(&rt, COMPOSER);
    assert_eq!(rt.state.draft().unwrap().text, draft);
    assert_eq!(h, 60.);
    assert!(field_h > h && field_top < top);
    assert!((field_top + field_h - top - h).abs() < 1.);
    let [left, _, width, _] = rect(&rt, COMPOSER);
    rt.pointer_down(left + 4., top + 10.);
    rt.pointer_move(left + width / 2., top + 30.);
    rt.pointer_up(left + width / 2., top + 30.);
    rt.frame(0.);
    let edit = rt.state.draft().unwrap();
    assert_ne!(edit.anchor, edit.focus);
    assert_eq!(rt.state.panel_width(), 368.);
    assert!(rt.state.scroll_height().is_none());
}

#[test]
fn rail_flips_without_covering_the_card_or_the_top_resize_strip() {
    for flipped in [true, false] {
        let rt = single(super::rail_fixture(if flipped {
            "slippy-hud-rail-flipped"
        } else {
            "slippy-hud-rail"
        }));
        let [x, y, w, h] = rect(&rt, "slippy-hud-thread");
        let [rx, ry, rw, rh] = rect(&rt, "conversation-rail");
        assert_eq!(rw, 222.);
        assert_eq!((ry, rh), (y, h));
        assert_eq!(if flipped { rx - x - w } else { x - rx - rw }, 8.);
        let [tx, ty, tw, _] = rect(&rt, "conversation-toggle");
        assert!(tx >= x + 44. && tx + tw <= x + w - 44.);
        assert_eq!(ty - y, 8.);
        assert!(rt.find("resize-n").is_some());
    }
}

#[test]
fn only_command_arrows_cycle_threads_and_bare_arrows_move_the_caret() {
    let mut rt = single(super::rail_fixture("slippy-hud-rail"));
    rt.update(|_, tx| tx.focus(COMPOSER, false));
    rt.frame(0.);
    press(&mut rt, Key::Text("one\ntwo".into()), Mods::default());
    let cmd = Mods {
        cmd: true,
        ..Default::default()
    };
    let first = rt.state.snapshot.target.clone();
    press(&mut rt, Key::Up, Mods::default());
    assert_eq!(rt.state.snapshot.target, first);
    assert!(rt.state.draft().unwrap().focus <= 3);
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.snapshot.target, first);
    assert!(rt.state.draft().unwrap().focus >= 4);
    for mods in [
        Mods { shift: true, ..cmd },
        Mods { alt: true, ..cmd },
        Mods { ctrl: true, ..cmd },
    ] {
        for arrow in [Key::Up, Key::Down] {
            press(&mut rt, arrow, mods);
            assert_eq!(rt.state.snapshot.target, first);
        }
    }
    for old in ['[', ']'] {
        press(&mut rt, Key::Command(old), cmd);
        assert_eq!(rt.state.snapshot.target, first);
    }
    press(&mut rt, Key::Up, cmd);
    assert_eq!(
        rt.state.selected().unwrap().title,
        "Summarize customer calls"
    );
    press(&mut rt, Key::Down, cmd);
    assert_eq!(rt.state.snapshot.target, first);
    assert_eq!(rt.state.draft().unwrap().text, "one\ntwo");
}

#[test]
fn click_selects_a_thread_then_its_title_renames_in_place() {
    let mut rt = single(super::rail_fixture("slippy-hud-rail"));
    let key = hud_view::task_key(&rt.state.snapshot.tasks[1].ts);
    let (x, y) = rt.find(&key).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.);
    assert_eq!(
        rt.state.selected().unwrap().title,
        "Review onboarding notes"
    );
    assert!(rt.state.rail.rename.is_none());
    let [left, top, ..] = rect(&rt, "thread-rename");
    rt.pointer_down(left + 4., top + 4.);
    rt.pointer_up(left + 4., top + 4.);
    rt.frame(0.);
    let [x, y, ..] = rect(&rt, super::keys::RENAME);
    assert_eq!((x, y), (left, top));
    press(&mut rt, Key::Text("Revised".into()), Mods::default());
    press(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.selected().unwrap().title, "Revised");
}

#[test]
fn commands_and_composer_keep_working_during_default_send() {
    use crate::slippy::Target;
    let mut hud = fixture(false);
    hud.snapshot.threads_capable = true;
    hud.pending.insert(
        Target::Default,
        super::Submission {
            visual: false,
            text: "Pending".into(),
            response: std::sync::mpsc::channel().1,
        },
    );
    let mut rt = single(hud);
    let cmd = Mods {
        cmd: true,
        ..Default::default()
    };
    rt.update(|_, tx| tx.focus(COMPOSER, false));
    rt.frame(0.);
    press(&mut rt, Key::Text("follow-up".into()), Mods::default());
    press(&mut rt, Key::Enter, Mods::default());
    assert!(!rt.state.can_send());
    press(&mut rt, Key::Command('n'), cmd);
    assert!(matches!(rt.state.snapshot.target, Target::Local(_)));
    assert!(rt.state.rail.open);
    press(&mut rt, Key::Text("side question".into()), Mods::default());
    assert!(rt.state.can_send());
    press(&mut rt, Key::Command('1'), cmd);
    assert_eq!(rt.state.draft().unwrap().text, "follow-up");
    for arrow in [Key::Up, Key::Down] {
        press(&mut rt, arrow, Mods::default());
        assert!(rt.state.sending());
    }
    press(&mut rt, Key::Down, cmd);
    assert_eq!(
        rt.state.selected().unwrap().title,
        "Review onboarding notes"
    );
    press(&mut rt, Key::Up, cmd);
    assert!(rt.state.sending());
}

#[test]
fn filter_rename_archive_and_undo_work_from_the_keyboard() {
    let mut hud = fixture(false);
    hud.snapshot.threads_capable = true;
    let mut rt = single(hud);
    let cmd = Mods {
        cmd: true,
        ..Default::default()
    };
    press(&mut rt, Key::Backspace, cmd);
    assert!(!rt.state.snapshot.tasks[0].archived);
    press(&mut rt, Key::Command('k'), cmd);
    press(&mut rt, Key::Text("pricing".into()), Mods::default());
    press(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.selected().unwrap().title, "Compare pricing pages");
    press(&mut rt, Key::Command('r'), cmd);
    press(&mut rt, Key::Text("Revised".into()), Mods::default());
    press(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.selected().unwrap().title, "Revised");
    press(&mut rt, Key::Backspace, cmd);
    assert!(rt.state.snapshot.tasks[2].archived);
    rt.settle_all();
    rt.frame(0.);
    let (x, y) = rt.find("archive-undo").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.);
    assert!(!rt.state.snapshot.tasks[2].archived);
}

#[test]
fn hidden_capture_starts_fresh_and_record_inside_chat_keeps_its_target() {
    let mut hud = super::rail_fixture("slippy-hud-rail");
    hud.fixture_capture = true;
    let mut rt = single(hud);
    rt.update(|h, tx| {
        h.mode = HudMode::Hidden;
        h.prepare_capture_target(tx);
    });
    assert!(matches!(
        rt.state.snapshot.target,
        crate::slippy::Target::Local(_)
    ));
    assert!(!rt.state.rail.open);
    rt.update(|h, tx| {
        h.mode = HudMode::Interactive;
        let other = crate::slippy::Target::server(&h.snapshot.tasks[1].ts);
        h.choose(other.clone(), tx);
        h.control(super::Control::Record, tx);
        assert_eq!(h.capture.target, other);
    });
}

#[test]
fn empty_new_conversation_survives_cycling_in_session_and_drops_on_close() {
    use crate::slippy::Target;

    let mut rt = single(super::rail_fixture("slippy-hud-rail"));
    let cmd = Mods {
        cmd: true,
        ..Default::default()
    };

    // Open a new conversation, leave it empty, and cycle away -> stays alive during the session.
    press(&mut rt, Key::Command('n'), cmd);
    let empty_target = rt.state.snapshot.target.clone();
    assert!(matches!(empty_target, Target::Local(_)));
    press(&mut rt, Key::Down, cmd);
    assert_eq!(rt.state.selected().unwrap().title, "Draft the launch brief");
    assert_eq!(rt.state.local_targets(), vec![empty_target.clone()]);

    // Cmd+Up cycles right back to the empty draft tab in the same session.
    press(&mut rt, Key::Up, cmd);
    assert_eq!(rt.state.snapshot.target, empty_target);

    // Closing the HUD from the empty draft drops it and restores a server thread.
    rt.update(|h, tx| h.close(tx));
    rt.frame(0.);
    assert_eq!(rt.state.mode, HudMode::Hidden);
    assert!(!matches!(rt.state.snapshot.target, Target::Local(_)));
    assert!(rt.state.local_targets().is_empty());

    // Reopen, create an empty conversation, cycle to a server thread, then close -> empty tab drops on close.
    rt.update(|h, tx| h.open(tx));
    rt.frame(0.);
    press(&mut rt, Key::Command('n'), cmd);
    let second_empty = rt.state.snapshot.target.clone();
    assert!(matches!(second_empty, Target::Local(_)));
    press(&mut rt, Key::Down, cmd);
    assert_eq!(rt.state.local_targets(), vec![second_empty]);
    rt.update(|h, tx| h.close(tx));
    rt.frame(0.);
    assert!(rt.state.local_targets().is_empty());

    // Reopen, create a conversation with typed text -> kept on switch and close, reachable via Cmd+Up/Down.
    rt.update(|h, tx| h.open(tx));
    rt.frame(0.);
    press(&mut rt, Key::Command('n'), cmd);
    press(
        &mut rt,
        Key::Text("Follow up on launch".into()),
        Mods::default(),
    );
    let draft_target = rt.state.snapshot.target.clone();
    assert!(matches!(draft_target, Target::Local(_)));

    // Cmd+Down moves from draft tab to first server thread; Cmd+Up moves back to draft tab.
    press(&mut rt, Key::Down, cmd);
    assert_eq!(rt.state.selected().unwrap().title, "Draft the launch brief");
    press(&mut rt, Key::Up, cmd);
    assert_eq!(rt.state.snapshot.target, draft_target);
    assert_eq!(rt.state.draft().unwrap().text, "Follow up on launch");

    // Cmd+Up from the top draft tab wraps to the last active server thread, and Cmd+Down returns.
    press(&mut rt, Key::Up, cmd);
    assert_eq!(
        rt.state.selected().unwrap().title,
        "Summarize customer calls"
    );
    press(&mut rt, Key::Down, cmd);
    assert_eq!(rt.state.snapshot.target, draft_target);

    // Closing the HUD with typed text preserves the draft tab.
    rt.update(|h, tx| h.close(tx));
    rt.frame(0.);
    assert_eq!(rt.state.snapshot.target, draft_target);
    assert_eq!(rt.state.local_targets(), vec![draft_target]);
}

#[test]
fn holding_command_reveals_shortcuts_only_when_interactive_and_new_chords_work() {
    let mut hud = fixture(false);
    hud.snapshot.threads_capable = true;
    hud.fixture_capture = true;
    hud.snapshot.tasks.truncate(1);
    let mut rt = single(hud);
    let cmd = Mods {
        cmd: true,
        ..Default::default()
    };

    // Single-thread user hides the header pill at rest, and reveals it while holding Command.
    assert!(rt.find("conversation-toggle").is_none());
    rt.update(|h, _| {
        assert!(h.set_cmd_held(true));
    });
    rt.frame(0.);
    assert!(rt.find("conversation-toggle").is_some());
    assert!(rt.find("close").is_some());
    assert!(rt.find("capture-record").is_some());

    // Cmd+D starts a live walkthrough; Cmd+. cancels it; Cmd+D + Cmd+Enter sends it.
    press(&mut rt, Key::Command('d'), cmd);
    assert!(rt.state.capture.phase.live());
    press(&mut rt, Key::Command('.'), cmd);
    assert!(!rt.state.capture.phase.live());

    press(&mut rt, Key::Command('d'), cmd);
    assert!(rt.state.capture.phase.live());
    press(&mut rt, Key::Enter, cmd);
    assert!(!rt.state.capture.phase.live());
    assert_eq!(
        rt.state.capture.job,
        crate::rune_ui::labs::slippy::hud_gesture::SettledJob::InFlight
    );

    // Releasing Command hides the single-thread header pill again.
    rt.update(|h, _| {
        assert!(h.set_cmd_held(false));
    });
    rt.frame(0.);
    assert!(rt.find("conversation-toggle").is_none());

    // Cmd+W closes the HUD and clears cmd_held; set_cmd_held is ignored while hidden.
    rt.update(|h, _| {
        h.set_cmd_held(true);
    });
    press(&mut rt, Key::Command('w'), cmd);
    assert_eq!(rt.state.mode, HudMode::Hidden);
    assert!(!rt.state.cmd_held);
    rt.update(|h, _| {
        assert!(!h.set_cmd_held(true));
    });
}

#[test]
fn clicking_outside_keeps_interactive_hud_open_until_escape_or_close() {
    let mut rt = single(fixture(false));
    rt.update(|hud, tx| hud.on_focus(true, tx));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some(COMPOSER));

    press(&mut rt, Key::Text("Keep me open".into()), Mods::default());
    assert_eq!(rt.state.draft().unwrap().text, "Keep me open");

    // Clicking outside blurs the composer but must keep the toggled HUD open.
    rt.update(|hud, tx| hud.on_focus(false, tx));
    rt.frame(0.0);
    assert_eq!(rt.state.mode, HudMode::Interactive);
    assert_eq!(rt.presented_focus_key(), None);
    assert_eq!(rt.state.draft().unwrap().text, "Keep me open");

    // Returning focus and hitting Escape still closes the HUD.
    rt.update(|hud, tx| hud.on_focus(true, tx));
    rt.frame(0.0);
    press(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.mode, HudMode::Hidden);
}

#[test]
fn unfocused_hud_ignores_cmd_held_and_does_not_intercept_cmd_w() {
    let mut hud = fixture(false);
    hud.fixture = false;
    let mut tx = rune::Tx::default();
    hud.on_focus(true, &mut tx);
    assert!(hud.set_cmd_held(true));
    assert!(hud.cmd_held);

    // Losing focus clears cmd_held and stops Cmd+W / Command badges from targeting the HUD.
    hud.on_focus(false, &mut tx);
    assert_eq!(hud.mode, HudMode::Interactive);
    assert!(!hud.cmd_held);
    assert!(!hud.set_cmd_held(true));
    assert!(!super::close_if_open());
}
