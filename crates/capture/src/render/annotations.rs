//! Stroke, interaction and badge drawing shared by keyframes and visual captures.
use super::*;
use crate::sketch::{FreehandOptions, freehand_outline, slice_laser_window, smooth_laser_points};
use glyphs::stroke_badge_anchor;

/// Source-over, retaining straight alpha even when the input is transparent.
pub(super) fn blend(frame: &mut RgbaFrame, x: i32, y: i32, color: Color, coverage: f32) {
    if x < 0 || y < 0 || x >= frame.width as i32 || y >= frame.height as i32 {
        return;
    }
    let a = (color[3] as f32 / 255.0 * coverage).clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let i = (y as usize * frame.width as usize + x as usize) * 4;
    let Some(dst) = frame.rgba_mut().get_mut(i..i + 4) else {
        return;
    };
    let da = dst[3] as f32 / 255.0;
    let out = a + da * (1.0 - a);
    for c in 0..3 {
        dst[c] = ((color[c] as f32 * a + dst[c] as f32 * da * (1.0 - a)) / out).round() as u8;
    }
    dst[3] = (out * 255.0).round() as u8;
}

fn opacity(mut color: Color, alpha: f32) -> Color {
    color[3] = (color[3] as f32 * alpha.clamp(0.0, 1.0)).round() as u8;
    color
}

pub(super) fn rounded_distance(x: f32, y: f32, rect: [f32; 4], radius: f32) -> f32 {
    let [left, top, width, height] = rect;
    let r = radius.max(0.0).min(width * 0.5).min(height * 0.5);
    let qx = (x - left - width * 0.5).abs() - width * 0.5 + r;
    let qy = (y - top - height * 0.5).abs() - height * 0.5 + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

pub(super) fn rounded(frame: &mut RgbaFrame, rect: [f32; 4], radius: f32, color: Color) {
    let [x, y, w, h] = rect;
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let left = (x.floor() as i32 - 1).max(0);
    let right = ((x + w).ceil() as i32 + 1).min(frame.width as i32);
    if left >= right {
        return;
    }
    let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    for py in (y.floor() as i32 - 1).max(0)..((y + h).ceil() as i32 + 1).min(frame.height as i32) {
        // Only fully covered, opaque pixels can bypass source-over. Keep the
        // original distance/coverage calculation on all antialiased edges.
        let (start, end) =
            if color[3] == 255 && py >= y.ceil() as i32 && py < (y + h).floor() as i32 {
                let inset = if py >= (y + r).ceil() as i32 && py < (y + h - r).floor() as i32 {
                    0.0
                } else {
                    r
                };
                let start = ((x + inset).ceil() as i32).clamp(left, right);
                let end = ((x + w - inset).floor() as i32).clamp(start, right);
                (start, end)
            } else {
                (left, left)
            };
        if start < end {
            let row = py as usize * frame.width as usize * 4;
            for pixel in frame.rgba_mut()[row + start as usize * 4..row + end as usize * 4]
                .as_chunks_mut::<4>()
                .0
            {
                pixel.copy_from_slice(&color);
            }
        }
        for px in (left..start).chain(end..right) {
            let coverage = (0.5 - rounded_distance(px as f32 + 0.5, py as f32 + 0.5, rect, radius))
                .clamp(0.0, 1.0);
            blend(frame, px, py, color, coverage);
        }
    }
}

pub(super) fn circle(frame: &mut RgbaFrame, center: [f32; 2], radius: f32, color: Color) {
    rounded(
        frame,
        [
            center[0] - radius,
            center[1] - radius,
            radius * 2.0,
            radius * 2.0,
        ],
        radius,
        color,
    );
}

pub(crate) fn ring(
    frame: &mut RgbaFrame,
    center: [f32; 2],
    radius: f32,
    thickness: f32,
    color: Color,
) {
    let [x, y] = center;
    let extent = radius + thickness * 0.5 + 1.0;
    for py in
        ((y - extent).floor() as i32).max(0)..((y + extent).ceil() as i32).min(frame.height as i32)
    {
        for px in ((x - extent).floor() as i32).max(0)
            ..((x + extent).ceil() as i32).min(frame.width as i32)
        {
            let d = (px as f32 + 0.5 - x).hypot(py as f32 + 0.5 - y);
            blend(
                frame,
                px,
                py,
                color,
                (thickness * 0.5 + 0.5 - (d - radius).abs()).clamp(0.0, 1.0),
            );
        }
    }
}

/// Four vertical subpixel scanlines, with exact horizontal span coverage.
fn polygon(frame: &mut RgbaFrame, points: &[[f32; 2]], color: Color) {
    if points.len() < 3 || points.iter().flatten().any(|v| !v.is_finite()) {
        return;
    }
    let top = points
        .iter()
        .map(|p| p[1])
        .fold(f32::INFINITY, f32::min)
        .floor()
        .max(0.0) as usize;
    let bottom = points
        .iter()
        .map(|p| p[1])
        .fold(f32::NEG_INFINITY, f32::max)
        .ceil()
        .min(frame.height as f32)
        .max(0.0) as usize;
    let left = points
        .iter()
        .map(|p| p[0])
        .fold(f32::INFINITY, f32::min)
        .floor()
        .max(0.0)
        .min(frame.width as f32) as usize;
    let right = points
        .iter()
        .map(|p| p[0])
        .fold(f32::NEG_INFINITY, f32::max)
        .ceil()
        .max(0.0)
        .min(frame.width as f32) as usize;
    if right <= left {
        return;
    }
    let mut coverage = vec![0.0f32; right - left];
    let mut crossings: Vec<(f32, i32)> = Vec::with_capacity(points.len());
    for y in top..bottom {
        coverage.fill(0.0);
        for sample in 0..4 {
            let sy = y as f32 + (sample as f32 + 0.5) / 4.0;
            crossings.clear();
            for i in 0..points.len() {
                let a = points[i];
                let b = points[(i + 1) % points.len()];
                if a[1] <= sy && b[1] > sy {
                    let x = a[0] + (sy - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
                    crossings.push((x, 1));
                } else if b[1] <= sy && a[1] > sy {
                    let x = a[0] + (sy - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
                    crossings.push((x, -1));
                }
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0_i32;
            let mut span_start = 0.0_f32;
            for &(x, dir) in &crossings {
                if winding == 0 {
                    span_start = x;
                }
                winding += dir;
                if winding == 0 {
                    let a = span_start.max(left as f32);
                    let b = x.min(right as f32);
                    if b > a {
                        for px in a.floor() as usize..(b.ceil() as usize).min(right) {
                            coverage[px - left] +=
                                ((px as f32 + 1.0).min(b) - (px as f32).max(a)).max(0.0) * 0.25;
                        }
                    }
                }
            }
        }
        for (x, &c) in coverage.iter().enumerate() {
            blend(frame, (left + x) as i32, y as i32, color, c);
        }
    }
}

fn line(frame: &mut RgbaFrame, a: [f32; 2], b: [f32; 2], r0: f32, r1: f32, color: Color) {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length = dx.hypot(dy);
    if length > 0.001 {
        let nx = -dy / length;
        let ny = dx / length;
        polygon(
            frame,
            &[
                [a[0] + nx * r0, a[1] + ny * r0],
                [b[0] + nx * r1, b[1] + ny * r1],
                [b[0] - nx * r1, b[1] - ny * r1],
                [a[0] - nx * r0, a[1] - ny * r0],
            ],
            color,
        );
    }
    circle(frame, a, r0, color);
    circle(frame, b, r1, color);
}

#[cfg(test)]
pub fn render_annotated_keyframe(
    base: &RgbaFrame,
    keyframe: &Keyframe,
    strokes: &[Stroke],
    marks: &[Mark],
    events: &[InteractionEvent],
) -> RgbaFrame {
    let mut frame = base.clone();
    annotate_keyframe_in_place(&mut frame, keyframe, strokes, marks, events);
    frame
}

pub fn annotate_keyframe_in_place(
    frame: &mut RgbaFrame,
    keyframe: &Keyframe,
    strokes: &[Stroke],
    marks: &[Mark],
    events: &[InteractionEvent],
) {
    annotate_keyframe_marks_in_place(frame, keyframe, strokes, marks, events);
    mark_badges::stamp(frame, [0.0, 0.0, frame.width as f32, frame.height as f32]);
    stamp_keyframe_badge_in_place(frame, keyframe);
}

/// Sizes for a frame of `w × h` pixels: `(k, stroke_size, pin_scale)`.
/// Tuned for ~1280×800 screen frames; phone frames are taller and denser.
pub(crate) fn annotation_sizes(w: f32, h: f32) -> (f32, f32, f32) {
    let k = (w.min(h) / 800.0).max(w.max(h) / 1280.0).clamp(1.0, 2.0);
    let size = (w.min(h) * 0.0065).clamp(4.2, 6.0) * k;
    (k, size, (w.max(h) / 1280.0).clamp(0.75, 2.5))
}

pub(crate) fn is_long_press(label: Option<&str>) -> bool {
    label.is_some_and(|l| l == "long press" || l.starts_with("long press:"))
}

pub(crate) fn draw_ink(frame: &mut RgbaFrame, points: &[[f32; 2]], size: f32) {
    let outline = freehand_outline(
        points,
        &FreehandOptions {
            size,
            ..Default::default()
        },
    );
    polygon(frame, &outline, RED);
}

pub fn annotate_keyframe_marks_in_place(
    frame: &mut RgbaFrame,
    keyframe: &Keyframe,
    strokes: &[Stroke],
    marks: &[Mark],
    events: &[InteractionEvent],
) {
    frame.t_ms = keyframe.t;
    let w = frame.width as f32;
    let h = frame.height as f32;
    if w == 0.0 || h == 0.0 {
        return;
    }
    let (k, size, pin_scale) = annotation_sizes(w, h);
    // A mark keyframe shows every mark drawn on its screen. Flags carry no ink, so a flagged
    // keyframe still shows the strokes of its moment.
    let shown = crate::sketch::marks_on(keyframe, marks);
    frame.mark_badges = mark_badges::positions(&shown);
    for (index, stroke) in strokes.iter().enumerate() {
        if stroke.laser {
            continue;
        }
        let belongs = shown.iter().any(|m| m.strokes.contains(&index));
        let active = belongs
            || (shown.is_empty()
                && !marks.iter().any(|m| m.strokes.contains(&index))
                && stroke.t0 <= keyframe.t
                && keyframe.t.saturating_sub(stroke.t1) <= MARK_GAP_MS);
        if !active {
            continue;
        }
        let points: Vec<[f32; 2]> = stroke
            .timed_points()
            .into_iter()
            .filter(|&(_, _, t)| belongs || t <= keyframe.t)
            .map(|(x, y, _)| [x * w, y * h])
            .collect();
        if let Some(number) = stroke.pin {
            if let Some(&point) = points.first() {
                draw_pin(frame, point, number, pin_scale);
            }
        } else if !points.is_empty() {
            draw_ink(frame, &points, size);
        }
    }
    for stroke in strokes.iter().filter(|s| s.laser) {
        draw_laser(frame, stroke, keyframe.t);
    }
    // Phone swipes that ended just before this moment (or produced it) leave a trail.
    for event in events {
        if let InteractionEvent::Drag {
            t,
            t1,
            x0,
            y0,
            x1,
            y1,
            path,
            button,
            label,
        } = event
            && button.as_deref() == Some("touch")
            && !is_long_press(label.as_deref())
            && *t <= keyframe.t
            && keyframe.t.saturating_sub(*t1) <= 900
        {
            let points: Vec<[f32; 2]> = if path.len() >= 2 {
                path.iter().map(|[x, y]| [x * w, y * h]).collect()
            } else {
                vec![[x0 * w, y0 * h], [x1 * w, y1 * h]]
            };
            draw_touch_trail(frame, &points, k);
        }
    }
    let click = events
        .iter()
        .filter_map(|event| match event {
            InteractionEvent::Click { t, x, y, .. } if t.abs_diff(keyframe.t) <= 600 => {
                Some((t.abs_diff(keyframe.t), [*x, *y]))
            }
            InteractionEvent::Drag {
                t,
                t1,
                x0,
                y0,
                label,
                ..
            } if is_long_press(label.as_deref())
                && ((*t <= keyframe.t && keyframe.t.saturating_sub(*t1) <= 600)
                    || t.abs_diff(keyframe.t) <= 600) =>
            {
                Some((t1.abs_diff(keyframe.t), [*x0, *y0]))
            }
            _ => None,
        })
        .min_by_key(|(delta, _)| *delta)
        .map(|(_, point)| point);
    if let Some([cx, cy]) = keyframe
        .cursor
        .or(click)
        .filter(|p| p.iter().all(|v| v.is_finite()))
    {
        let show_ripple = keyframe.reason == KeyframeReason::Click
            || (click.is_some() && keyframe.reason != KeyframeReason::Laser);
        if show_ripple {
            draw_click_ripple(frame, [cx * w, cy * h], k);
        }
    }

    let in_top_left = |[x, y]: [f32; 2]| x < 0.30 && y < 0.18;
    let in_top_right = |[x, y]: [f32; 2]| x > 0.70 && y < 0.18;
    let focus_pt = keyframe.cursor.or(click);
    let stroke_in_tl = strokes.iter().enumerate().any(|(idx, s)| {
        !s.laser
            && (shown.iter().any(|m| m.strokes.contains(&idx))
                || (shown.is_empty()
                    && s.t0 <= keyframe.t
                    && keyframe.t.saturating_sub(s.t1) <= MARK_GAP_MS))
            && s.timed_points()
                .into_iter()
                .any(|(x, y, t)| t <= keyframe.t && in_top_left([x, y]))
    });
    let busy_top_left = focus_pt.is_some_and(in_top_left) || stroke_in_tl;
    let busy_top_right = focus_pt.is_some_and(in_top_right);
    frame.badge_top_right = busy_top_left && !busy_top_right;
}

pub fn stamp_keyframe_badge_in_place(frame: &mut RgbaFrame, keyframe: &Keyframe) {
    let w = frame.width as f32;
    let h = frame.height as f32;
    if w == 0.0 || h == 0.0 {
        return;
    }
    let badge_k = (h / 480.0).min(w / 280.0).max(0.45);
    let dodge = frame.badge_top_right;
    draw_keyframe_badge(frame, [0.0, 0.0, w, h], keyframe, badge_k, dodge);
}

pub fn stamp_keyframe_badges(frames: &mut [(Keyframe, RgbaFrame)]) {
    for (kf, frame) in frames {
        mark_badges::stamp(frame, [0.0, 0.0, frame.width as f32, frame.height as f32]);
        stamp_keyframe_badge_in_place(frame, kf);
    }
}

/// Where the vertical middle of a digit sits below the top of a text mask, as a fraction of the
/// font size: Helvetica Neue through CoreText, Arial through `ab_glyph`, the 5×7 fallback.
pub(super) const DIGIT_MIDDLE: f32 = if cfg!(target_os = "macos") {
    0.59
} else if cfg!(target_os = "windows") {
    0.55
} else {
    0.5
};

/// The keyframe's number, bold black on a small white rounded square with a thin dark ring,
/// inset from the top-left corner of `rect` (top-right when ink, a click or the cursor is there).
/// `k` scales it: 1 is a 24 px square. A shaped container keeps a model from reading it as a
/// number on the screen, and summary.md carries the time.
pub(super) fn draw_keyframe_badge(
    dst: &mut RgbaFrame,
    rect: [f32; 4],
    keyframe: &Keyframe,
    k: f32,
    dodge_top_right: bool,
) {
    let [rx, ry, rw, rh] = rect;
    if rw <= 0.0 || rh <= 0.0 {
        return;
    }
    let k = k.max(0.45);
    let label = keyframe.index.to_string();
    let size = 16.0 * k;
    let text_w = text_width(&label, size, true);
    let h = size * 1.5;
    let w = (text_w + size * 0.62).max(h);
    let inset = 5.0 * k;
    let ring = (1.4 * k).max(1.0);
    let radius = size * 0.3;
    let dodge = dodge_top_right || keyframe.cursor.is_some_and(|[x, y]| x < 0.30 && y < 0.18);
    let x = if dodge {
        (rx + rw - w - inset).max(rx + inset)
    } else {
        rx + inset
    };
    let y = ry + inset;
    rounded(
        dst,
        [x - ring, y - ring, w + 2.0 * ring, h + 2.0 * ring],
        radius + ring,
        CHIP_RING,
    );
    rounded(dst, [x, y, w, h], radius, CHIP_FILL);
    draw_text(
        dst,
        &label,
        x + (w - text_w) * 0.5,
        y + h * 0.5 - size * DIGIT_MIDDLE,
        size,
        CHIP_INK,
        true,
    );
}

const CHIP_RING: Color = [16, 17, 20, 230];
pub(super) const CHIP_FILL: Color = [250, 250, 252, 255];
pub(super) const CHIP_INK: Color = [16, 17, 20, 255];

/// Stamps numbered pins (`1`, `2`, ...) onto a single-keyframe image when two or more
/// freehand strokes were drawn, mapping normalized capture coordinates through `crop` if set.
pub fn stamp_stroke_pins(frame: &mut RgbaFrame, strokes: &[Stroke], crop: Option<[f32; 4]>) {
    let w = frame.width as f32;
    let h = frame.height as f32;
    if w == 0.0 || h == 0.0 || strokes.iter().filter(|s| !s.laser).count() < 2 {
        return;
    }
    let [x0, y0, x1, y1] = crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let cw = (x1 - x0).max(1e-4);
    let ch = (y1 - y0).max(1e-4);
    let (_, _, pin_scale) = annotation_sizes(w, h);
    let mut ordinal: u32 = 0;
    for stroke in strokes {
        if stroke.laser {
            continue;
        }
        ordinal += 1;
        if stroke.pin.is_some() {
            continue;
        }
        let points: Vec<[f32; 2]> = stroke
            .timed_points()
            .into_iter()
            .map(|(x, y, _)| [((x - x0) / cw) * w, ((y - y0) / ch) * h])
            .collect();
        if let Some(anchor) = stroke_badge_anchor(&points, w, h, pin_scale) {
            draw_pin(frame, anchor, ordinal, pin_scale * 0.85);
        }
    }
}

pub(crate) fn draw_pin(frame: &mut RgbaFrame, point: [f32; 2], number: u32, scale: f32) {
    let label = number.to_string();
    let radius = 13.0 * scale;
    circle(frame, point, radius + 2.5 * scale, WHITE);
    circle(frame, point, radius, RED);
    let mut size = 16.0 * scale;
    let width = text_width(&label, size, true);
    if width > radius * 1.65 {
        size *= radius * 1.65 / width;
    }
    let width = text_width(&label, size, true);
    draw_text(
        frame,
        &label,
        point[0] - width * 0.5,
        point[1] - size * 0.58,
        size,
        WHITE,
        true,
    );
}

fn draw_laser(frame: &mut RgbaFrame, stroke: &Stroke, time: u64) {
    let fw = frame.width as f32;
    let fh = frame.height as f32;
    let raw_points = slice_laser_window(&stroke.timed_points(), time, LASER_MS, |x, y| {
        [x * fw, y * fh]
    });
    if raw_points.is_empty() {
        return;
    }
    let points = smooth_laser_points(&raw_points);
    // Subtle, realistic optical laser trail: soft atmospheric scatter + delicate ruby beam + incandescent core.
    for (radius, alpha, power, color) in [
        (7.5, 0.08, 1.1, [255, 22, 38, 255]),
        (4.2, 0.22, 1.2, [255, 36, 48, 255]),
        (2.1, 0.78, 1.3, RED),
        (0.95, 0.92, 1.5, [255, 245, 245, 255]),
    ] {
        if points.len() == 1 {
            circle(
                frame,
                points[0].0,
                radius,
                opacity(color, alpha * points[0].1.powf(power)),
            );
        }
        for pair in points.windows(2) {
            let (a, fa) = pair[0];
            let (b, fb) = pair[1];
            let w0 = radius * fa.powf(0.70);
            let w1 = radius * fb.powf(0.70);
            let seg_alpha = alpha * ((fa + fb) * 0.5).powf(power);
            line(frame, a, b, w0, w1, opacity(color, seg_alpha));
        }
    }
    // Subtle pinpoint diode head at the tip of the beam.
    if let Some(&(tip, tip_age)) = points.last()
        && tip_age > 0.20
    {
        for (r, a, col) in [
            (9.5, 0.14 * tip_age, [255, 20, 36, 255]),
            (5.5, 0.34 * tip_age, [255, 36, 48, 255]),
            (3.0, 0.88 * tip_age, RED),
            (1.5, tip_age, WHITE),
        ] {
            circle(frame, tip, r, opacity(col, a));
        }
    }
}

const CLICK_BLUE: Color = [0, 136, 255, 255];

/// Where a click landed, without hiding what's under it: a thin translucent ring with a hairline
/// white edge (so it reads on dark and on blue) and a small centre dot. No fill.
fn draw_click_ripple(frame: &mut RgbaFrame, p: [f32; 2], k: f32) {
    let r = 9.0 * k;
    ring(frame, p, r + 1.1 * k, 0.9 * k, opacity(WHITE, 0.4));
    ring(frame, p, r, 1.3 * k, opacity(CLICK_BLUE, 0.8));
    circle(frame, p, 2.0 * k, opacity(WHITE, 0.5));
    circle(frame, p, 1.3 * k, opacity(CLICK_BLUE, 0.9));
}

/// A finger's path: a thin translucent blue line from a small dot to a slightly larger one where
/// it lifted (a tap's ring there, when the keyframe has one, stays the only ring).
fn draw_touch_trail(frame: &mut RgbaFrame, points: &[[f32; 2]], k: f32) {
    let (Some(&start), Some(&end)) = (points.first(), points.last()) else {
        return;
    };
    polyline(frame, points, 1.5 * k, opacity(WHITE, 0.22));
    polyline(frame, points, 0.8 * k, opacity(CLICK_BLUE, 0.7));
    for (point, r) in [(start, 1.3 * k), (end, 2.2 * k)] {
        circle(frame, point, r + 0.7 * k, opacity(WHITE, 0.5));
        circle(frame, point, r, opacity(CLICK_BLUE, 0.9));
    }
}

/// A round-capped polyline of half-width `radius`, blended once per pixel so a translucent line
/// doesn't darken where its segments meet.
pub(crate) fn polyline(frame: &mut RgbaFrame, points: &[[f32; 2]], radius: f32, color: Color) {
    if points.len() < 2 || points.iter().flatten().any(|v| !v.is_finite()) {
        return;
    }
    let reach = radius + 1.0;
    let [bx0, by0, bx1, by1] = crate::sketch::bounds(points);
    let x0 = ((bx0 - reach).floor() as i32).max(0);
    let x1 = ((bx1 + reach).ceil() as i32).min(frame.width as i32);
    let y0 = ((by0 - reach).floor() as i32).max(0);
    let y1 = ((by1 + reach).ceil() as i32).min(frame.height as i32);
    for py in y0..y1 {
        let y = py as f32 + 0.5;
        for px in x0..x1 {
            let x = px as f32 + 0.5;
            let mut d = f32::INFINITY;
            for seg in points.windows(2) {
                let (a, b) = (seg[0], seg[1]);
                if x < a[0].min(b[0]) - reach
                    || x > a[0].max(b[0]) + reach
                    || y < a[1].min(b[1]) - reach
                    || y > a[1].max(b[1]) + reach
                {
                    continue;
                }
                let ab = [b[0] - a[0], b[1] - a[1]];
                let len2 = (ab[0] * ab[0] + ab[1] * ab[1]).max(1e-6);
                let t = (((x - a[0]) * ab[0] + (y - a[1]) * ab[1]) / len2).clamp(0.0, 1.0);
                d = d.min((x - a[0] - ab[0] * t).hypot(y - a[1] - ab[1] * t));
            }
            let coverage = (radius + 0.5 - d).clamp(0.0, 1.0);
            if coverage > 0.0 {
                blend(frame, px, py, color, coverage);
            }
        }
    }
}
