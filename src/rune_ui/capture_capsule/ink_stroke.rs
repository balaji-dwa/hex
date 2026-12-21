//! Drawing ink: a stroke's tapered segments in one cropped canvas, and the
//! pen's tip. Shared by Annotate's overlay, the screenshot editor, and the
//! Slippy capture HUD.
use rune::{Color, El, LineCap, Shape, canvas, el};

use super::ink_red;

/// One smoothed ink stroke (`smooth_ink_points`), tapering with its
/// pressure, or a dot when it holds one point.
pub(crate) fn stroke(points: &[([f32; 2], f32)]) -> Option<El> {
    let width = |p: f32| 4.5 * p.clamp(0.55, 1.15);
    let segments = points.windows(2).map(|pair| {
        (
            pair[0].0,
            pair[1].0,
            (width(pair[0].1) + width(pair[1].1)) * 0.5,
        )
    });
    let dot = (points.len() == 1).then(|| (points[0].0, points[0].0, 4.5 * points[0].1));
    layer(segments.chain(dot), ink_red(), 2.0)
}

/// The pen's 4 pt tip at `[x, y]`.
pub(crate) fn tip([x, y]: [f32; 2]) -> El {
    el().absolute(x - 2.0, y - 2.0)
        .size(4.0, 4.0)
        .radius(2.0)
        .fill(ink_red())
}

/// One canvas holding `segments` (from, to, width), cropped to their bounds
/// plus `pad` so a blur or opacity layer covers only what it draws.
pub(crate) fn layer(
    segments: impl Iterator<Item = ([f32; 2], [f32; 2], f32)>,
    color: Color,
    pad: f32,
) -> Option<El> {
    let segments: Vec<_> = segments.collect();
    let reach = segments.iter().map(|s| s.2).fold(0.0_f32, f32::max) * 0.5 + pad;
    let mut lo = [f32::INFINITY; 2];
    let mut hi = [f32::NEG_INFINITY; 2];
    for (a, b, _) in &segments {
        for p in [a, b] {
            lo = [lo[0].min(p[0]), lo[1].min(p[1])];
            hi = [hi[0].max(p[0]), hi[1].max(p[1])];
        }
    }
    if segments.is_empty() {
        return None;
    }
    let origin = [lo[0] - reach, lo[1] - reach];
    let local = |p: [f32; 2]| [p[0] - origin[0], p[1] - origin[1]];
    let shape = segments.iter().fold(Shape::new(), |shape, &(a, b, width)| {
        if a == b {
            shape.line(
                local(a),
                [local(a)[0] + 0.01, local(a)[1]],
                width,
                LineCap::Round,
                color,
            )
        } else {
            shape.line(local(a), local(b), width, LineCap::Round, color)
        }
    });
    Some(
        canvas(shape)
            .key("hud-ink-layer")
            .absolute(origin[0], origin[1])
            .size(hi[0] - lo[0] + 2.0 * reach, hi[1] - lo[1] + 2.0 * reach)
            .instant_changes()
            .instant_entrances(),
    )
}
