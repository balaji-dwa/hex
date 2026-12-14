//! Walk feeds Annotate's pen in global screen points. Only the finished,
//! filtered stroke crosses back into the HUD's display-local mark list.
use crate::audio::CaptureInstant;
use crate::capture_host;
use crate::rune_ui::capture_capsule::ink;
use scrawl_capture::capture::{InputSink, SharedCaptureTelemetry};
use scrawl_capture::model::TargetFrame;
use std::sync::{Arc, atomic::Ordering};

pub(super) struct VisualInk {
    telemetry: Arc<SharedCaptureTelemetry>,
    t0: CaptureInstant,
    last_point: [f32; 2],
    attached: bool,
}

impl VisualInk {
    pub(super) fn new([x, y, width, height]: [f64; 4], t0: CaptureInstant) -> Self {
        // The default sink already supplies telemetry with a disconnected UI channel.
        let telemetry = InputSink::default().telemetry().clone();
        *telemetry.target_frame.lock().unwrap() = TargetFrame {
            x,
            y,
            width,
            height,
            scale: 1.,
        };
        telemetry.start_glow.store(false, Ordering::Release);
        let attached = capture_host::attach_visual_ink(telemetry.clone(), t0);
        if attached {
            ink::wake_global();
        }
        Self {
            telemetry,
            t0,
            last_point: [0.; 2],
            attached,
        }
    }

    pub(super) fn tip(&mut self, point: Option<[f32; 2]>) {
        if let Some(point) = point {
            self.last_point = point;
            *self.telemetry.pointer_screen.lock().unwrap() = point;
        }
        let visible = point.is_some();
        let was_visible = self.telemetry.shift_held.swap(visible, Ordering::AcqRel);
        if self.attached && visible != was_visible {
            ink::wake_global();
        }
    }

    pub(super) fn draw(&mut self, at: CaptureInstant, point: [f32; 2]) {
        let starting = !self.telemetry.shift_held.load(Ordering::Acquire);
        self.last_point = point;
        *self.telemetry.pointer_screen.lock().unwrap() = point;
        self.track(at, true);
        if starting && self.attached {
            ink::wake_global();
        }
    }

    fn track(&self, at: CaptureInstant, down: bool) {
        let ms = at.duration_since(self.t0).as_millis() as u64;
        let [x, y] = self.last_point.map(f64::from);
        self.telemetry.track_ink_at(ms, (x, y), down);
    }

    pub(super) fn lift(&self, at: CaptureInstant) -> Option<Vec<[f32; 2]>> {
        // track_ink_at appends only real strokes. Read that exact path so
        // the saved mark shares the overlay's spacing, quantization and cap.
        let index = self.telemetry.strokes.lock().unwrap().len();
        self.track(at, false);
        let frame = *self.telemetry.target_frame.lock().unwrap();
        let strokes = self.telemetry.strokes.lock().unwrap();
        let mut points = strokes.get(index)?.normalized_points();
        for [x, y] in &mut points {
            *x *= frame.width as f32;
            *y *= frame.height as f32;
        }
        Some(points)
    }
}

impl Drop for VisualInk {
    fn drop(&mut self) {
        self.track(CaptureInstant::now(), false);
        if self.attached {
            capture_host::detach_visual_ink(&self.telemetry);
            ink::wake_global();
        }
    }
}
