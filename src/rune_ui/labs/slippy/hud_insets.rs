//! Screen safe-area insets for the Slippy HUD: `NSScreen.visibleFrame()` for the
//! menu bar and persistent Dock, combined with the Dock's live Accessibility
//! frame so an auto-hidden Dock sliding in on hover pushes the HUD out of the way.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSEvent, NSRunningApplication, NSScreen};
use objc2_core_foundation::{CFArray, CFGetTypeID, CFRetained, CFString, CFType, CGPoint, CGSize};
use objc2_foundation::{NSNumber, NSRect, NSString};

const DOCK_POLL_INTERVAL: Duration = Duration::from_millis(40);
const AX_TIMEOUT_SECS: f32 = 0.05;
const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;
const DOCK_EDGE_SLOP: f64 = 32.0;
const MAX_INSET_FRACTION: f64 = 0.35;

/// Clearance inside the full-screen HUD overlay, in logical points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ScreenInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

/// Display bounds in top-down global CoreGraphics points (`[x, y, width, height]`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DisplayMetrics {
    pub id: u32,
    pub frame: [f64; 4],
    pub visible: [f64; 4],
    pub notch: Option<[f32; 2]>,
    pub bar_height: f32,
}

impl ScreenInsets {
    /// Resolves insets inside `frame` from `visible` (`NSScreen.visibleFrame`)
    /// plus an optional live Dock rect (`AXList`), all in top-down global points.
    pub(super) fn resolve(frame: [f64; 4], visible: [f64; 4], dock: Option<[f64; 4]>) -> Self {
        let [fx, fy, fw, fh] = frame;
        if !fw.is_finite() || !fh.is_finite() || fw <= 0.0 || fh <= 0.0 {
            return Self::default();
        }
        let [vx, vy, vw, vh] = visible;
        let mut left = (vx - fx).max(0.0);
        let top = (vy - fy).max(0.0);
        let mut right = ((fx + fw) - (vx + vw)).max(0.0);
        let mut bottom = ((fy + fh) - (vy + vh)).max(0.0);

        if let Some([dx, dy, dw, dh]) = dock
            && dw.is_finite()
            && dh.is_finite()
            && dx.is_finite()
            && dy.is_finite()
            && dw > 0.0
            && dh > 0.0
        {
            let overlap_x = (fx + fw).min(dx + dw) - fx.max(dx);
            let overlap_y = (fy + fh).min(dy + dh) - fy.max(dy);
            if overlap_x > 1.0 && overlap_y > 1.0 {
                let bottom_gap = ((fy + fh) - (dy + dh)).max(0.0);
                let left_gap = (dx - fx).max(0.0);
                let right_gap = ((fx + fw) - (dx + dw)).max(0.0);
                if dw > dh {
                    if bottom_gap <= DOCK_EDGE_SLOP {
                        bottom = bottom.max((fy + fh) - dy);
                    }
                } else if dh > dw {
                    if left_gap <= right_gap && left_gap <= DOCK_EDGE_SLOP {
                        left = left.max((dx + dw) - fx);
                    } else if right_gap <= DOCK_EDGE_SLOP {
                        right = right.max((fx + fw) - dx);
                    }
                } else if bottom_gap <= left_gap
                    && bottom_gap <= right_gap
                    && bottom_gap <= DOCK_EDGE_SLOP
                {
                    bottom = bottom.max((fy + fh) - dy);
                } else if left_gap <= right_gap && left_gap <= DOCK_EDGE_SLOP {
                    left = left.max((dx + dw) - fx);
                } else if right_gap <= DOCK_EDGE_SLOP {
                    right = right.max((fx + fw) - dx);
                }
            }
        }

        let max_x = fw * MAX_INSET_FRACTION;
        let max_y = fh * MAX_INSET_FRACTION;
        Self {
            top: top.clamp(0.0, max_y).ceil() as f32,
            right: right.clamp(0.0, max_x).ceil() as f32,
            bottom: bottom.clamp(0.0, max_y).ceil() as f32,
            left: left.clamp(0.0, max_x).ceil() as f32,
        }
    }
}

fn screen_id(screen: &NSScreen) -> Option<u32> {
    let description = screen.deviceDescription();
    let key = NSString::from_str("NSScreenNumber");
    let number = description.objectForKey(&key)?;
    Some(number.downcast_ref::<NSNumber>()?.unsignedIntValue())
}

fn to_top_down(rect: NSRect, primary_height: f64) -> [f64; 4] {
    [
        rect.origin.x,
        primary_height - rect.origin.y - rect.size.height,
        rect.size.width,
        rect.size.height,
    ]
}

fn metrics_for(screen: &NSScreen, primary_height: f64) -> DisplayMetrics {
    let id = screen_id(screen).unwrap_or(0);
    let metrics = MainThreadMarker::new().and_then(|mtm| crate::rune_hud::screen_by_id(mtm, id));
    DisplayMetrics {
        id,
        notch: metrics
            .as_ref()
            .and_then(|s| s.notch())
            .map(|n| [n.width as f32, n.height as f32]),
        bar_height: metrics.map_or(0., |s| s.bar as f32),
        frame: to_top_down(screen.frame(), primary_height),
        visible: to_top_down(screen.visibleFrame(), primary_height),
    }
}

/// Metrics for the display under the pointer (matching Rune's `DisplayTarget::UnderPointer`
/// half-open containment rule), falling back to the primary display.
pub(super) fn display_for_pointer() -> Option<DisplayMetrics> {
    let mtm = MainThreadMarker::new()?;
    let screens = NSScreen::screens(mtm);
    let primary = screens.iter().next()?;
    let primary_height = primary.frame().size.height;
    let pointer = NSEvent::mouseLocation();
    let screen = screens
        .iter()
        .find(|screen| {
            let f = screen.frame();
            pointer.x >= f.origin.x
                && pointer.x < f.origin.x + f.size.width
                && pointer.y > f.origin.y
                && pointer.y <= f.origin.y + f.size.height
        })
        .unwrap_or(primary);
    Some(metrics_for(&screen, primary_height))
}

/// Metrics for a previously captured display ID, falling back to `display_for_pointer`.
pub(super) fn display_by_id(id: u32) -> Option<DisplayMetrics> {
    let mtm = MainThreadMarker::new()?;
    let screens = NSScreen::screens(mtm);
    let primary = screens.iter().next()?;
    let primary_height = primary.frame().size.height;
    if let Some(screen) = screens.iter().find(|screen| screen_id(screen) == Some(id)) {
        return Some(metrics_for(&screen, primary_height));
    }
    display_for_pointer()
}

type ChangeCallback = Arc<dyn Fn() + Send + Sync>;

struct WatchState {
    active: bool,
    started: bool,
    latest: Option<[f64; 4]>,
    on_change: Option<ChangeCallback>,
}

struct DockWatcher {
    state: Mutex<WatchState>,
    wake: Condvar,
}

static WATCHER: OnceLock<DockWatcher> = OnceLock::new();

fn watcher() -> &'static DockWatcher {
    WATCHER.get_or_init(|| DockWatcher {
        state: Mutex::new(WatchState {
            active: false,
            started: false,
            latest: None,
            on_change: None,
        }),
        wake: Condvar::new(),
    })
}

pub(super) fn on_change(callback: impl Fn() + Send + Sync + 'static) {
    let mut state = watcher()
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    state.on_change = Some(Arc::new(callback));
}

pub(super) fn latest_dock_rect() -> Option<[f64; 4]> {
    watcher()
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .latest
}

pub(super) fn set_watching(active: bool) {
    let watcher = watcher();
    let spawn = {
        let mut state = watcher
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.active = active;
        if active && !state.started {
            state.started = true;
            true
        } else {
            false
        }
    };
    if spawn {
        let _ = std::thread::Builder::new()
            .name("slippy-hud-dock".into())
            .spawn(run_dock_watcher);
    }
    watcher.wake.notify_all();
}

fn rounded_rect(rect: Option<[f64; 4]>) -> Option<[i32; 4]> {
    rect.map(|[x, y, w, h]| {
        [
            x.round() as i32,
            y.round() as i32,
            w.round() as i32,
            h.round() as i32,
        ]
    })
}

fn run_dock_watcher() {
    let watcher = watcher();
    let mut cached_pid: Option<i32> = None;
    loop {
        {
            let mut state = watcher
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            while !state.active {
                state = watcher
                    .wake
                    .wait(state)
                    .unwrap_or_else(|error| error.into_inner());
            }
        }

        let rect = query_dock_list_rect(&mut cached_pid);
        let notify = {
            let mut state = watcher
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let changed = rounded_rect(state.latest) != rounded_rect(rect);
            state.latest = rect;
            if changed && state.active {
                state.on_change.clone()
            } else {
                None
            }
        };
        if let Some(cb) = notify {
            cb();
        }

        let state = watcher
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.active {
            let _ = watcher
                .wake
                .wait_timeout(state, DOCK_POLL_INTERVAL)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
}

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
    fn AXValueGetValue(value: *const c_void, value_type: u32, out: *mut c_void) -> bool;
}

fn retain(raw: *const c_void) -> Option<CFRetained<CFType>> {
    let ptr = NonNull::new(raw.cast_mut().cast::<CFType>())?;
    // SAFETY: CoreFoundation / Accessibility returned an owned +1 reference.
    Some(unsafe { CFRetained::from_raw(ptr) })
}

fn ax_attr(el: &CFRetained<CFType>, name: &str) -> Option<CFRetained<CFType>> {
    let key = CFString::from_str(name);
    let mut out: *const c_void = ptr::null();
    // SAFETY: `el` and `key` are valid CoreFoundation objects and `out` is a writable pointer.
    let status = unsafe {
        AXUIElementCopyAttributeValue(
            CFRetained::as_ptr(el).as_ptr().cast(),
            ptr::from_ref(&*key).cast(),
            &raw mut out,
        )
    };
    (status == 0).then(|| retain(out)).flatten()
}

fn ax_role(el: &CFRetained<CFType>) -> Option<String> {
    ax_attr(el, "AXRole")?
        .downcast::<CFString>()
        .ok()
        .map(|s| s.to_string())
}

fn dock_pid() -> Option<i32> {
    let bundle = NSString::from_str("com.apple.dock");
    let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle);
    apps.iter()
        .next()
        .map(|app| app.processIdentifier())
        .filter(|&pid| pid > 0)
}

fn query_dock_list_rect(cached_pid: &mut Option<i32>) -> Option<[f64; 4]> {
    let pid = match *cached_pid {
        Some(pid) => pid,
        None => {
            let pid = dock_pid()?;
            *cached_pid = Some(pid);
            pid
        }
    };
    if let Some(rect) = query_dock_list_rect_for_pid(pid) {
        return Some(rect);
    }
    // Dock may have restarted with a new PID; refresh once.
    let next = dock_pid();
    *cached_pid = next;
    let next = next.filter(|&new_pid| new_pid != pid)?;
    query_dock_list_rect_for_pid(next)
}

fn query_dock_list_rect_for_pid(pid: i32) -> Option<[f64; 4]> {
    // SAFETY: `AXUIElementCreateApplication` returns a +1 retained AXUIElement or null.
    let app = retain(unsafe { AXUIElementCreateApplication(pid) })?;
    // SAFETY: `app` is a valid AXUIElement.
    unsafe {
        AXUIElementSetMessagingTimeout(CFRetained::as_ptr(&app).as_ptr().cast(), AX_TIMEOUT_SECS)
    };

    let children = ax_attr(&app, "AXChildren")?.downcast::<CFArray>().ok()?;
    // SAFETY: `AXUIElementGetTypeID` is a pure runtime type ID query.
    let ax_type = unsafe { AXUIElementGetTypeID() };
    let count = children.count();
    for index in 0..count {
        // SAFETY: `index` is within `0..count` and `children` is a retained `CFArray` of CF objects.
        let raw = unsafe { children.value_at_index(index) };
        let Some(ptr) = NonNull::new(raw.cast_mut().cast::<CFType>()) else {
            continue;
        };
        // SAFETY: The element lives at least as long as `children`; retain it for safe access.
        let child = unsafe { CFRetained::retain(ptr) };
        if CFGetTypeID(Some(&child)) != ax_type {
            continue;
        }
        // SAFETY: `child` is verified to be an AXUIElement via `CFGetTypeID`.
        unsafe {
            AXUIElementSetMessagingTimeout(
                CFRetained::as_ptr(&child).as_ptr().cast(),
                AX_TIMEOUT_SECS,
            )
        };
        if ax_role(&child).as_deref() != Some("AXList") {
            continue;
        }
        let pos_val = ax_attr(&child, "AXPosition")?;
        let size_val = ax_attr(&child, "AXSize")?;
        let mut pos = CGPoint::default();
        let mut size = CGSize::default();
        // SAFETY: `pos_val` and `size_val` are retained CoreFoundation objects; `AXValueGetValue`
        // validates the type before writing to `CGPoint` / `CGSize`.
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
        if ok_pos && ok_size && size.width > 0.0 && size.height > 0.0 {
            return Some([pos.x, pos.y, size.width, size.height]);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP_FRAME: [f64; 4] = [0.0, 0.0, 1512.0, 982.0];

    #[test]
    fn persistent_left_dock_and_menu_bar_produce_left_and_top_insets() {
        let visible = [72.0, 33.0, 1440.0, 949.0];
        let insets = ScreenInsets::resolve(LAPTOP_FRAME, visible, None);
        assert_eq!(
            insets,
            ScreenInsets {
                top: 33.0,
                right: 0.0,
                bottom: 0.0,
                left: 72.0,
            }
        );
    }

    #[test]
    fn persistent_right_and_bottom_docks_produce_matching_insets() {
        let right = ScreenInsets::resolve(LAPTOP_FRAME, [0.0, 33.0, 1444.0, 949.0], None);
        assert_eq!(right.right, 68.0);
        assert_eq!(right.left, 0.0);

        let bottom = ScreenInsets::resolve(LAPTOP_FRAME, [0.0, 33.0, 1512.0, 873.0], None);
        assert_eq!(bottom.bottom, 76.0);
        assert_eq!(bottom.top, 33.0);
    }

    #[test]
    fn autohidden_bottom_dock_pushes_bottom_inset_only_while_pulled_up() {
        let visible = [0.0, 33.0, 1512.0, 949.0];
        // Hidden flush below the bottom edge: no bottom inset.
        let hidden =
            ScreenInsets::resolve(LAPTOP_FRAME, visible, Some([40.0, 982.0, 1432.0, 72.0]));
        assert_eq!(hidden.bottom, 0.0);

        // Partially pulled up mid-animation.
        let sliding =
            ScreenInsets::resolve(LAPTOP_FRAME, visible, Some([40.0, 940.0, 1432.0, 72.0]));
        assert_eq!(sliding.bottom, 42.0);

        // Fully pulled up, floating 6 pt above the bottom edge.
        let shown = ScreenInsets::resolve(LAPTOP_FRAME, visible, Some([40.0, 904.0, 1432.0, 72.0]));
        assert_eq!(shown.bottom, 78.0);
        assert_eq!(shown.left, 0.0);
        assert_eq!(shown.right, 0.0);
    }

    #[test]
    fn autohidden_left_and_right_docks_push_their_edge_when_pulled_out() {
        let visible = [0.0, 33.0, 1512.0, 949.0];
        let left_hidden =
            ScreenInsets::resolve(LAPTOP_FRAME, visible, Some([-72.0, 120.0, 72.0, 680.0]));
        assert_eq!(left_hidden.left, 0.0);

        let left_shown =
            ScreenInsets::resolve(LAPTOP_FRAME, visible, Some([4.0, 120.0, 72.0, 680.0]));
        assert_eq!(left_shown.left, 76.0);
        assert_eq!(left_shown.bottom, 0.0);

        let right_shown =
            ScreenInsets::resolve(LAPTOP_FRAME, visible, Some([1436.0, 120.0, 72.0, 680.0]));
        assert_eq!(right_shown.right, 76.0);
        assert_eq!(right_shown.left, 0.0);
    }

    #[test]
    fn dock_on_another_monitor_is_ignored() {
        let external_frame = [1512.0, -200.0, 2560.0, 1440.0];
        let external_visible = [1512.0, -175.0, 2560.0, 1415.0];
        // Laptop's left and bottom Docks never overlap the external monitor.
        let laptop_bottom_dock = [40.0, 904.0, 1432.0, 72.0];
        let insets =
            ScreenInsets::resolve(external_frame, external_visible, Some(laptop_bottom_dock));
        assert_eq!(
            insets,
            ScreenInsets {
                top: 25.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            }
        );
    }

    #[test]
    fn wide_bottom_dock_near_side_edges_never_sets_left_or_right_inset() {
        let visible = [0.0, 33.0, 1512.0, 949.0];
        let wide_bottom = [12.0, 904.0, 1488.0, 72.0];
        let insets = ScreenInsets::resolve(LAPTOP_FRAME, visible, Some(wide_bottom));
        assert_eq!(insets.bottom, 78.0);
        assert_eq!(insets.left, 0.0);
        assert_eq!(insets.right, 0.0);
    }
}
