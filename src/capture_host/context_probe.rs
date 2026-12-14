//! Captures bounded browser page and target-element context for finished Hex
//! Annotate captures. Prefers the local Chrome Native Messaging bridge (40 ms
//! timeout) and falls back to macOS Accessibility for page and element details.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use scrawl_capture::capture::{Finished, RouteContext};
use scrawl_capture::model::{InteractionEvent, SCALE, Stroke, TargetFrame};

use crate::slippy::{InspectPoint, inspect_points};

pub(crate) const CTX_PAGE_URL: &str = "slippy.pageUrl";
pub(crate) const CTX_PAGE_TITLE: &str = "slippy.pageTitle";
pub(crate) const CTX_SITE_REV: &str = "slippy.siteRev";
pub(crate) const CTX_TARGET_SELECTOR: &str = "slippy.targetSelector";
pub(crate) const CTX_TARGET_SUMMARY: &str = "slippy.targetSummary";

const CHROME_BRIDGE_TIMEOUT: Duration = Duration::from_millis(40);
const AX_FALLBACK_BUDGET: Duration = Duration::from_millis(80);
const MAX_POINTS: usize = 4;

#[derive(Clone, Debug, Default)]
pub(super) struct EarlySnapshot {
    url: Option<String>,
    title: Option<String>,
    site_rev: Option<u32>,
    web_area_frame: Option<[f64; 4]>,
}

static EARLY_SNAPSHOTS: LazyLock<Mutex<HashMap<PathBuf, Receiver<EarlySnapshot>>>> =
    LazyLock::new(Mutex::default);

/// Starts a non-blocking browser snapshot the moment a capture stops, while
/// the user's browser window is still active.
pub(super) fn capture_early(bundle_dir: &Path, route_hint: &RouteContext) {
    let pid = route_hint.app_pid;
    let bundle_id = route_hint.captured_bundle_id.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    {
        let mut map = EARLY_SNAPSHOTS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        map.insert(bundle_dir.to_path_buf(), rx);
    }
    let _ = thread::Builder::new()
        .name("hex-context-probe".into())
        .spawn(move || {
            let snapshot = probe_early(pid, bundle_id.as_deref());
            let _ = tx.send(snapshot);
        });
}

pub(super) fn discard(bundle_dir: &Path) {
    take_early(bundle_dir);
}

pub(super) fn take_early(bundle_dir: &Path) -> Option<Receiver<EarlySnapshot>> {
    EARLY_SNAPSHOTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(bundle_dir)
}

pub(super) fn enrich_finished(finished: &Finished, early: Option<Receiver<EarlySnapshot>>) {
    let early = early
        .and_then(|rx| rx.recv_timeout(AX_FALLBACK_BUDGET).ok())
        .unwrap_or_default();

    let points = representative_points(
        finished.bundle.target.frame,
        &finished.bundle.strokes,
        &finished.bundle.events,
    );
    let mut url = early.url;
    let mut title = early.title;
    let mut site_rev = early.site_rev;
    let mut target_selector: Option<String> = None;
    let mut target_summary: Option<String> = None;

    // 1. Fast path: Chrome bridge DOM hit-test calibrated against AXWebArea (40 ms budget).
    let inspect_args = if points.is_empty() {
        Vec::new()
    } else {
        let frame = early.web_area_frame.unwrap_or([
            finished.bundle.target.frame.x,
            finished.bundle.target.frame.y,
            finished.bundle.target.frame.width,
            finished.bundle.target.frame.height,
        ]);
        points
            .iter()
            .filter_map(|&(x, y)| to_ratio_point(x, y, frame))
            .collect()
    };

    if let Some(reply) = inspect_points(inspect_args, CHROME_BRIDGE_TIMEOUT) {
        if let Some(reply_url) = clean_http_url(reply.url.as_deref()) {
            url = Some(reply_url);
        }
        if let Some(reply_title) = clean_line(reply.title.as_deref(), 140) {
            title = Some(reply_title);
        }
        if reply.site_rev.is_some() {
            site_rev = reply.site_rev;
        }
        if let Some(first) = reply.elements.as_deref().and_then(|items| items.first()) {
            target_selector = clean_line(Some(&first.selector), 160);
            target_summary = format_dom_summary(&first.tag, &first.text);
        }
    }

    // 2. Bounded 80 ms macOS Accessibility fallback (never osascript).
    let started = Instant::now();
    if url.is_none()
        && let Some(pid) = finished.route_hint.app_pid
    {
        let pages = crate::accessibility::browser_pages(pid);
        url = pages
            .urls
            .iter()
            .find_map(|candidate| clean_http_url(Some(candidate)));
        if title.is_none() {
            title = pages
                .titles
                .iter()
                .find_map(|candidate| clean_line(Some(candidate), 140));
        }
    }

    if target_selector.is_none()
        && target_summary.is_none()
        && started.elapsed() < AX_FALLBACK_BUDGET
        && let Some(&(x, y)) = points.first()
        && let Some(pid) = finished.route_hint.app_pid
        && let Some((role, identifier, label)) = ax::element_at(pid, x, y)
    {
        if let Some(id) = identifier.as_deref().and_then(safe_ax_selector) {
            target_selector = Some(id);
        }
        target_summary = format_ax_summary(&role, label.as_deref());
    }

    let mut bundle = finished.bundle.clone();
    let changed = apply_context(
        &mut bundle.context,
        url.as_deref(),
        title.as_deref(),
        site_rev,
        target_selector.as_deref(),
        target_summary.as_deref(),
    );
    if changed && let Err(error) = scrawl_capture::bundle::publish(&finished.dir, &bundle) {
        tracing::warn!(
            target: "hex::slippy",
            error = %error,
            "could not persist captured page context into annotation bundle"
        );
    }
}

fn probe_early(pid: Option<i32>, bundle_id: Option<&str>) -> EarlySnapshot {
    let started = Instant::now();
    let mut snapshot = EarlySnapshot::default();
    if is_chromium(bundle_id)
        && let Some(reply) = inspect_points(Vec::new(), CHROME_BRIDGE_TIMEOUT)
    {
        snapshot.url = clean_http_url(reply.url.as_deref());
        snapshot.title = clean_line(reply.title.as_deref(), 140);
        snapshot.site_rev = reply.site_rev;
    }
    if let Some(pid) = pid {
        if started.elapsed() < AX_FALLBACK_BUDGET {
            snapshot.web_area_frame = ax::focused_web_area_frame(pid);
        }
        if snapshot.url.is_none() && started.elapsed() < AX_FALLBACK_BUDGET {
            let pages = crate::accessibility::browser_pages(pid);
            snapshot.url = pages
                .urls
                .iter()
                .find_map(|candidate| clean_http_url(Some(candidate)));
            if snapshot.title.is_none() {
                snapshot.title = pages
                    .titles
                    .iter()
                    .find_map(|candidate| clean_line(Some(candidate), 140));
            }
        }
    }
    snapshot
}

pub(super) fn is_chromium(bundle_id: Option<&str>) -> bool {
    matches!(
        bundle_id,
        Some(
            "com.google.Chrome"
                | "com.google.Chrome.beta"
                | "com.google.Chrome.canary"
                | "com.google.chrome.for.testing"
                | "org.chromium.Chromium"
                | "company.thebrowser.Browser"
                | "com.brave.Browser"
                | "com.microsoft.edgemac"
        )
    )
}

mod ax {
    use objc2_core_foundation::{CFGetTypeID, CFRetained, CFString, CFType};
    use std::ffi::c_void;
    use std::ptr::{self, NonNull};

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
    const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXUIElementCreateApplication(pid: i32) -> *const c_void;
        fn AXUIElementCopyAttributeValue(
            element: *const c_void,
            attribute: *const c_void,
            value: *mut *const c_void,
        ) -> i32;
        fn AXUIElementSetMessagingTimeout(element: *const c_void, timeout: f32) -> i32;
        fn AXUIElementGetTypeID() -> usize;
        fn AXUIElementCopyElementAtPosition(
            element: *const c_void,
            x: f32,
            y: f32,
            out: *mut *const c_void,
        ) -> i32;
        fn AXValueGetValue(value: *const c_void, value_type: u32, out: *mut c_void) -> bool;
    }

    fn retain(raw: *const c_void) -> Option<CFRetained<CFType>> {
        let ptr = NonNull::new(raw.cast_mut().cast::<CFType>())?;
        // SAFETY: Caller hands over a +1 retained CoreFoundation object.
        Some(unsafe { CFRetained::from_raw(ptr) })
    }

    fn attr(el: &CFRetained<CFType>, name: &str) -> Option<CFRetained<CFType>> {
        let key = CFString::from_str(name);
        let mut out: *const c_void = ptr::null();
        let status = unsafe {
            AXUIElementCopyAttributeValue(
                CFRetained::as_ptr(el).as_ptr().cast(),
                ptr::from_ref(&*key).cast(),
                &raw mut out,
            )
        };
        (status == 0).then(|| retain(out)).flatten()
    }

    fn text_attr(el: &CFRetained<CFType>, name: &str) -> Option<String> {
        attr(el, name)?
            .downcast::<CFString>()
            .ok()
            .map(|s| s.to_string())
    }

    fn app(pid: i32) -> Option<CFRetained<CFType>> {
        if pid <= 0 || pid == std::process::id() as i32 {
            return None;
        }
        // SAFETY: The AX API returns an owned application element for this PID.
        let app = retain(unsafe { AXUIElementCreateApplication(pid) })?;
        // SAFETY: The retained application element is valid.
        unsafe { AXUIElementSetMessagingTimeout(CFRetained::as_ptr(&app).as_ptr().cast(), 0.05) };
        Some(app)
    }

    pub(super) fn element_at(
        pid: i32,
        x: f64,
        y: f64,
    ) -> Option<(String, Option<String>, Option<String>)> {
        let app = app(pid)?;
        let mut out = ptr::null();
        // SAFETY: The application element and the out pointer are valid.
        let status = unsafe {
            AXUIElementCopyElementAtPosition(
                CFRetained::as_ptr(&app).as_ptr().cast(),
                x as f32,
                y as f32,
                &raw mut out,
            )
        };
        if status != 0 {
            return None;
        }
        let hit = retain(out)?;
        let role = text_attr(&hit, "AXRole")?;
        let identifier = text_attr(&hit, "AXIdentifier");
        let label = text_attr(&hit, "AXTitle")
            .filter(|title| !title.is_empty())
            .or_else(|| text_attr(&hit, "AXDescription"));
        Some((role, identifier, label))
    }

    pub(super) fn focused_web_area_frame(pid: i32) -> Option<[f64; 4]> {
        let app = app(pid)?;
        let mut cur = attr(&app, "AXFocusedUIElement")?;
        let mut web_area: Option<CFRetained<CFType>> = None;
        let element_type = unsafe { AXUIElementGetTypeID() };
        for _ in 0..48 {
            if CFGetTypeID(Some(&cur)) != element_type {
                break;
            }
            if text_attr(&cur, "AXRole").as_deref() == Some("AXWebArea") {
                web_area = Some(cur);
                break;
            }
            let Some(parent) = attr(&cur, "AXParent") else {
                break;
            };
            cur = parent;
        }
        let area = web_area?;
        let pos_val = attr(&area, "AXPosition")?;
        let size_val = attr(&area, "AXSize")?;
        let mut pos = CGPoint::default();
        let mut size = CGSize::default();
        let ok_pos = unsafe {
            AXValueGetValue(
                CFRetained::as_ptr(&pos_val).as_ptr().cast(),
                K_AX_VALUE_CGPOINT_TYPE,
                (&raw mut pos).cast::<c_void>(),
            )
        };
        let ok_size = unsafe {
            AXValueGetValue(
                CFRetained::as_ptr(&size_val).as_ptr().cast(),
                K_AX_VALUE_CGSIZE_TYPE,
                (&raw mut size).cast::<c_void>(),
            )
        };
        (ok_pos && ok_size && size.width > 10.0 && size.height > 10.0).then_some([
            pos.x,
            pos.y,
            size.width,
            size.height,
        ])
    }
}

pub(crate) fn representative_points(
    frame: TargetFrame,
    strokes: &[Stroke],
    events: &[InteractionEvent],
) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for stroke in strokes.iter().take(MAX_POINTS) {
        let mut min_x = i32::MAX;
        let mut max_x = i32::MIN;
        let mut min_y = i32::MAX;
        let mut max_y = i32::MIN;
        for chunk in stroke.pts.as_chunks::<3>().0 {
            min_x = min_x.min(chunk[0]);
            max_x = max_x.max(chunk[0]);
            min_y = min_y.min(chunk[1]);
            max_y = max_y.max(chunk[1]);
        }
        if min_x <= max_x && min_y <= max_y {
            let cx = f64::from(min_x + max_x) / (2.0 * f64::from(SCALE));
            let cy = f64::from(min_y + max_y) / (2.0 * f64::from(SCALE));
            out.push((frame.x + cx * frame.width, frame.y + cy * frame.height));
        }
    }
    if out.len() < MAX_POINTS {
        for event in events {
            if let InteractionEvent::Click { x, y, .. } = event {
                let gx = frame.x + (f64::from(*x) / f64::from(SCALE)) * frame.width;
                let gy = frame.y + (f64::from(*y) / f64::from(SCALE)) * frame.height;
                out.push((gx, gy));
                if out.len() >= MAX_POINTS {
                    break;
                }
            }
        }
    }
    out
}

fn to_ratio_point(x: f64, y: f64, rect: [f64; 4]) -> Option<InspectPoint> {
    let [rx0, ry0, rw, rh] = rect;
    if rw <= 0.0 || rh <= 0.0 {
        return None;
    }
    let rx = (x - rx0) / rw;
    let ry = (y - ry0) / rh;
    ((0.0..=1.0).contains(&rx) && (0.0..=1.0).contains(&ry)).then_some(InspectPoint {
        point_id: None,
        x: None,
        y: None,
        rx: Some(rx),
        ry: Some(ry),
    })
}

fn clean_http_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return None;
    }
    clean_line(Some(trimmed), 512)
}

fn clean_line(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let compact = raw?.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        return None;
    }
    Some(if compact.chars().count() <= max_chars {
        compact
    } else {
        let cut: String = compact.chars().take(max_chars - 1).collect();
        format!("{}…", cut.trim_end())
    })
}

fn safe_ax_selector(id: &str) -> Option<String> {
    let trimmed = id.trim();
    (!trimmed.is_empty()
        && trimmed.len() <= 80
        && trimmed
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
    .then(|| format!("#{trimmed}"))
}

fn format_dom_summary(tag: &str, text: &str) -> Option<String> {
    let tag = clean_line(Some(tag), 24)?;
    let text = clean_line(Some(text), 80);
    Some(match text {
        Some(text) => format!("{tag} \"{text}\""),
        None => tag,
    })
}

fn format_ax_summary(role: &str, label: Option<&str>) -> Option<String> {
    let role = clean_line(Some(role), 24)?;
    let label = clean_line(label, 80)?;
    Some(format!("{role} \"{label}\""))
}

pub(crate) fn apply_context(
    context: &mut BTreeMap<String, String>,
    url: Option<&str>,
    title: Option<&str>,
    site_rev: Option<u32>,
    target_selector: Option<&str>,
    target_summary: Option<&str>,
) -> bool {
    let before = context.clone();
    if let Some(url) = url {
        context.insert(CTX_PAGE_URL.into(), url.into());
    }
    if let Some(title) = title {
        context.insert(CTX_PAGE_TITLE.into(), title.into());
    }
    if let Some(rev) = site_rev.filter(|rev| *rev > 0) {
        context.insert(CTX_SITE_REV.into(), rev.to_string());
    }
    if let Some(selector) = target_selector {
        context.insert(CTX_TARGET_SELECTOR.into(), selector.into());
    }
    if let Some(summary) = target_summary {
        context.insert(CTX_TARGET_SUMMARY.into(), summary.into());
    }
    *context != before
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn representative_points_use_stroke_centers_and_click_fallback() {
        let frame = TargetFrame {
            x: 100.0,
            y: 50.0,
            width: 1000.0,
            height: 800.0,
            scale: 2.0,
        };
        let stroke = Stroke {
            t0: 0,
            t1: 100,
            fw: 1000,
            fh: 800,
            on: None,
            pin: None,
            laser: false,
            pts: vec![2000, 4000, 0, 4000, 6000, 50],
        };
        let points = representative_points(frame, &[stroke], &[]);
        assert_eq!(points, vec![(400.0, 450.0)]);
    }

    #[test]
    fn apply_context_writes_non_empty_slippy_keys() {
        let mut ctx = BTreeMap::new();
        assert!(apply_context(
            &mut ctx,
            Some("https://deal.example.test/#slide-2"),
            Some("Example Term Sheet"),
            Some(12),
            Some("#kpi-2"),
            Some("div \"SPREAD +500 bps\""),
        ));
        assert_eq!(
            ctx.get(CTX_PAGE_URL).map(String::as_str),
            Some("https://deal.example.test/#slide-2")
        );
        assert_eq!(ctx.get(CTX_SITE_REV).map(String::as_str), Some("12"));
        assert_eq!(
            ctx.get(CTX_TARGET_SELECTOR).map(String::as_str),
            Some("#kpi-2")
        );
    }

    #[test]
    fn ratio_calibration_rejects_points_outside_web_area() {
        let rect = [100.0, 120.0, 1000.0, 800.0];
        let hit = to_ratio_point(600.0, 520.0, rect).unwrap();
        assert_eq!(hit.rx, Some(0.5));
        assert_eq!(hit.ry, Some(0.5));
        assert!(to_ratio_point(50.0, 520.0, rect).is_none());
    }
}
