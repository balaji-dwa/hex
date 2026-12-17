//! Deterministic fixture snapshot and synthetic Finder preview bitmap for
//! `--snap --scene mac-skydive-lab` and UI tests.

use std::sync::Arc;

#[cfg(test)]
use crate::slippy::skydive_lab::OverlayBox;
use crate::slippy::skydive_lab::{
    ActionTraceItem, CursorPoint, ElementBounds, PendingConfirm, SimElement, SkydiveLabSnapshot,
    StepTimings, WorkflowOption,
};

pub(super) fn fixture_snapshot() -> SkydiveLabSnapshot {
    let delete_bounds = ElementBounds {
        x: 0.58,
        y: 0.59,
        width: 0.22,
        height: 0.10,
    };
    let file_row_bounds = ElementBounds {
        x: 0.14,
        y: 0.34,
        width: 0.72,
        height: 0.11,
    };
    SkydiveLabSnapshot {
        mode: "sim".into(),
        available_modes: vec!["sim".into(), "browser".into(), "macos-watch".into()],
        running: false,
        read_only: false,
        browser_url: None,
        action_trace: vec![
            ActionTraceItem {
                id: "trace-1".into(),
                timestamp: "14:21:08.110".into(),
                mode: "sim".into(),
                step: 1,
                app: "Finder".into(),
                goal: "Locate Q4-Forecast.pdf in Finder".into(),
                strategy: "hybrid-planner".into(),
                action_kind: "sense".into(),
                target_label: "Finder · Documents / Q4".into(),
                overlay_box: None,
                confidence: 0.99,
                irreversible: false,
                executed: false,
                read_only: true,
                decision_ms: 41.5,
                total_ms: 58.2,
                reason: Some("initial_observation".into()),
            },
            ActionTraceItem {
                id: "trace-2".into(),
                timestamp: "14:21:08.420".into(),
                mode: "sim".into(),
                step: 2,
                app: "Finder".into(),
                goal: "Locate Q4-Forecast.pdf in Finder".into(),
                strategy: "hybrid-planner".into(),
                action_kind: "focus".into(),
                target_label: "Documents / Q4".into(),
                overlay_box: None,
                confidence: 0.96,
                irreversible: false,
                executed: true,
                read_only: false,
                decision_ms: 64.2,
                total_ms: 82.0,
                reason: None,
            },
            ActionTraceItem {
                id: "trace-3".into(),
                timestamp: "14:21:08.810".into(),
                mode: "sim".into(),
                step: 3,
                app: "Finder".into(),
                goal: "Select Q4-Forecast.pdf in Finder".into(),
                strategy: "hybrid-planner".into(),
                action_kind: "click".into(),
                target_label: "Q4-Forecast.pdf (2.4 MB)".into(),
                overlay_box: Some(file_row_bounds.to_overlay_box()),
                confidence: 0.97,
                irreversible: false,
                executed: true,
                read_only: false,
                decision_ms: 88.4,
                total_ms: 118.6,
                reason: None,
            },
            ActionTraceItem {
                id: "trace-4".into(),
                timestamp: "14:21:09.250".into(),
                mode: "sim".into(),
                step: 4,
                app: "Finder".into(),
                goal: "Request confirmation before deleting permanently".into(),
                strategy: "hybrid-planner".into(),
                action_kind: "delete_permanently".into(),
                target_label: "Delete Permanently".into(),
                overlay_box: Some(delete_bounds.to_overlay_box()),
                confidence: 0.95,
                irreversible: true,
                executed: false,
                read_only: false,
                decision_ms: 142.0,
                total_ms: 237.2,
                reason: Some("safety_gate_confirmation_required".into()),
            },
        ],
        workflows: vec![
            WorkflowOption {
                id: "irreversible-delete-gate".into(),
                title: "Safety Gate: Delete Permanently".into(),
                goal: "Locate Q4-Forecast.pdf in Finder and request confirmation before deleting permanently".into(),
                mode: "sim".into(),
            },
            WorkflowOption {
                id: "finder-archive".into(),
                title: "Finder: Archive Q4-Forecast.pdf".into(),
                goal: "Archive Q4-Forecast.pdf in Finder".into(),
                mode: "sim".into(),
            },
            WorkflowOption {
                id: "browser-pdf-annotate".into(),
                title: "PDF Annotate".into(),
                goal: "Open the PDF viewer and add a review annotation".into(),
                mode: "browser".into(),
            },
            WorkflowOption {
                id: "mac-watch-excel-sheet-edit".into(),
                title: "Excel sheet edit".into(),
                goal: "Locate the target formula cell in Excel (observe only)".into(),
                mode: "macos-watch".into(),
            },
        ],
        scenario_id: "irreversible-delete-gate".into(),
        scenario_title: "Safety Gate: Delete Permanently".into(),
        goal: "Locate Q4-Forecast.pdf in Finder and request confirmation before deleting permanently"
            .into(),
        strategy: "hybrid-planner".into(),
        resolution: "960x600".into(),
        status: "awaiting_confirm".into(),
        active_app: Some("Finder".into()),
        frame_gen: 14,
        preemption_epoch: 2,
        speech_epoch: 3,
        cursor: CursorPoint { x: 0.69, y: 0.64 },
        overlay_box: Some(delete_bounds.to_overlay_box()),
        pending_confirm: Some(PendingConfirm {
            action_id: "act-42".into(),
            kind: "delete_permanently".into(),
            reason: "Permanent deletion of Q4-Forecast.pdf cannot be undone without explicit human approval."
                .into(),
        }),
        live_transcript: "Hold on — verify Q4-Forecast.pdf first, then confirm.".into(),
        last_timings: Some(StepTimings {
            capture_ms: 14.2,
            diff_ms: 3.1,
            asr_ms: 68.5,
            decision_ms: 142.0,
            exec_ms: 9.4,
            total_ms: 237.2,
        }),
        elements: vec![
            SimElement {
                id: "hdr-finder".into(),
                label: "Finder · Documents / Q4".into(),
                role: "heading".into(),
                app: Some("Finder".into()),
                ..Default::default()
            },
            SimElement {
                id: "row-file".into(),
                label: "Q4-Forecast.pdf (2.4 MB)".into(),
                role: "row".into(),
                app: Some("Finder".into()),
                bounds: Some(file_row_bounds),
                ..Default::default()
            },
            SimElement {
                id: "btn-delete-perm".into(),
                label: "Delete Permanently".into(),
                role: "button".into(),
                app: Some("Finder".into()),
                bounds: Some(delete_bounds),
                focused: true,
                irreversible: true,
                ..Default::default()
            },
            SimElement {
                id: "btn-cancel".into(),
                label: "Keep File".into(),
                role: "button".into(),
                app: Some("Finder".into()),
                bounds: Some(ElementBounds {
                    x: 0.36,
                    y: 0.59,
                    width: 0.18,
                    height: 0.10,
                }),
                ..Default::default()
            },
        ],
        step_count: 4,
        goal_met: false,
        frame_png_base64: None,
    }
}

pub(super) fn fixture_preview_image() -> (rune::ImageCache, rune::Image) {
    let cache = rune::ImageCache::new(Arc::new(|| {}));
    let (w, h) = (320u32, 200u32);
    let preview = cache.rgba(w, h, synthetic_desktop_rgba(w, h));
    let _ = preview.wait();
    while preview.pixels().size() == (0, 0) {
        std::thread::yield_now();
    }
    (cache, preview)
}

fn synthetic_desktop_rgba(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            let in_topbar = y < 22;
            let in_window = x >= 22 && x < width - 22 && y >= 34 && y < height - 18;
            let in_card = x >= 38 && x < width - 38 && y >= 62 && y < height - 34;
            let in_btn = (186..256).contains(&x) && (118..138).contains(&y);
            let (r, g, b) = if in_btn {
                (180, 56, 56)
            } else if in_card {
                (34, 38, 46)
            } else if in_window {
                (26, 29, 36)
            } else if in_topbar {
                (22, 24, 30)
            } else {
                (17, 19, 24)
            };
            pixels[idx] = r;
            pixels[idx + 1] = g;
            pixels[idx + 2] = b;
            pixels[idx + 3] = 255;
        }
    }
    pixels
}

#[cfg(test)]
pub(super) fn overlay_matches(
    element_box: OverlayBox,
    overlay: OverlayBox,
    res: (f64, f64),
) -> bool {
    let norm = |b: OverlayBox| {
        if b.right <= 1.0 && b.bottom <= 1.0 && b.left >= 0.0 && b.top >= 0.0 {
            b
        } else {
            OverlayBox {
                left: b.left / res.0,
                top: b.top / res.1,
                right: b.right / res.0,
                bottom: b.bottom / res.1,
            }
        }
    };
    let a = norm(element_box);
    let b = norm(overlay);
    (a.left - b.left).abs() < 0.02
        && (a.top - b.top).abs() < 0.02
        && (a.right - b.right).abs() < 0.02
        && (a.bottom - b.bottom).abs() < 0.02
}
