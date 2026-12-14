//! Coordinates are in sampled frame pixels, top-left origin. Pointer samples
//! stay in display points until the host maps their anchors to this frame.
use super::Pin;
use crate::model::RgbaFrame;
use crate::render::{RED, WHITE, annotation_sizes, draw_ink, draw_pin, polyline, ring};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn full(frame: &RgbaFrame) -> Self {
        Self {
            x: 0,
            y: 0,
            w: frame.width,
            h: frame.height,
        }
    }
    fn right(self) -> u32 {
        self.x.saturating_add(self.w)
    }
    fn bottom(self) -> u32 {
        self.y.saturating_add(self.h)
    }
    fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self {
            x,
            y,
            w: self.right().max(other.right()) - x,
            h: self.bottom().max(other.bottom()) - y,
        }
    }
    fn intersects(self, other: Self) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }
}

#[derive(Clone, Debug)]
pub enum Region {
    Box(Rect),
    Point([u32; 2]),
    Ink(Vec<[u32; 2]>),
    Dwell([u32; 2]),
    Loop([u32; 2]),
}

#[derive(Clone, Debug)]
pub struct RegionStamp {
    pub pin: Pin,
    pub region: Region,
}

impl RegionStamp {
    pub fn bounds(&self) -> Option<Rect> {
        let pixel = |[x, y]: [u32; 2]| Rect { x, y, w: 1, h: 1 };
        match &self.region {
            Region::Box(rect) => Some(*rect),
            Region::Point(p) | Region::Dwell(p) | Region::Loop(p) => Some(pixel(*p)),
            Region::Ink(points) => points.iter().copied().map(pixel).reduce(Rect::union),
        }
    }
}

/// Opaque replacement on the clean buffer. Mask before resampling to avoid
/// leaking neighboring secure pixels through interpolation.
pub fn mask_secure_fields(frame: &mut RgbaFrame, masks: &[Rect]) {
    let (w, h) = (frame.width, frame.height);
    for &rect in masks {
        if rect.x >= w || rect.y >= h {
            continue;
        }
        let rgba = frame.rgba_mut();
        for y in rect.y..rect.bottom().min(h) {
            let row = y as usize * w as usize;
            let bytes =
                &mut rgba[(row + rect.x as usize) * 4..(row + rect.right().min(w) as usize) * 4];
            for pixel in bytes.chunks_exact_mut(4) {
                pixel.copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
}

#[derive(Debug)]
pub struct Crop {
    pub rect: Rect,
    pub pins: Vec<Pin>,
}

pub fn plan_crops(frame: &RgbaFrame, stamps: &[RegionStamp]) -> Vec<Crop> {
    let mut crops: Vec<Crop> = Vec::new();
    let (w, h) = (frame.width, frame.height);
    for stamp in stamps {
        let Some(r) = stamp.bounds() else { continue };
        if r.x >= w
            || r.y >= h
            || (matches!(stamp.region, Region::Box(_) | Region::Ink(_))
                && r.w as f64 * r.h as f64 > 0.4 * w as f64 * h as f64)
        {
            continue;
        }
        let axis = |start: u32, len: u32, pad: u32, aim: u32, limit: u32| {
            let extent = aim.max(len.saturating_add(pad)).min(limit);
            let origin = start
                .saturating_sub(extent.saturating_sub(len) / 2)
                .min(limit - extent);
            (origin, extent)
        };
        let (x, width) = axis(r.x, r.w, 352, 960, w);
        let (y, height) = axis(r.y, r.h, 224, 600, h);
        let rect = Rect {
            x,
            y,
            w: width,
            h: height,
        };
        // Keep a merged crop readable at overview size. Nearby badges
        // need independent placements when the targets nearly coincide.
        if let Some(existing) = crops.iter_mut().find(|c| {
            let union = c.rect.union(rect);
            c.rect.intersects(rect)
                && union.w <= 1600
                && union.h <= 1000
                && stamps
                    .iter()
                    .filter(|s| c.pins.contains(&s.pin))
                    .filter_map(RegionStamp::bounds)
                    .all(|other| r.x.abs_diff(other.x) >= 36 || r.y.abs_diff(other.y) >= 36)
        }) {
            existing.rect = existing.rect.union(rect);
            existing.pins.push(stamp.pin);
        } else {
            crops.push(Crop {
                rect,
                pins: vec![stamp.pin],
            });
        }
    }
    crops
}

/// The transform is the native source rectangle filling the output image.
/// Paint target outlines first so a later line never overwrites a badge.
pub fn stamp_region_pins(frame: &mut RgbaFrame, transform: Rect, stamps: &[RegionStamp]) {
    if transform.w == 0 || transform.h == 0 || frame.width == 0 || frame.height == 0 {
        return;
    }
    let (w, h) = (frame.width as f32, frame.height as f32);
    let map = |[x, y]: [u32; 2]| {
        [
            (x as f32 - transform.x as f32) * w / transform.w as f32,
            (y as f32 - transform.y as f32) * h / transform.h as f32,
        ]
    };
    let mut badges: Vec<([f32; 2], Pin)> = Vec::new();
    for stamp in stamps {
        let Some(r) = stamp.bounds().filter(|r| transform.intersects(*r)) else {
            continue;
        };
        let [x, y] = map([r.x, r.y]);
        let [right, bottom] = map([r.right(), r.bottom()]);
        let ([x, y], [right, bottom]) = if let Region::Ink(path) = &stamp.region {
            let points = path.iter().copied().map(map).collect::<Vec<_>>();
            let start = points[0]; // bounds() excludes empty paths
            // The Annotate outline includes a round dot for a tap.
            draw_ink(frame, &points, annotation_sizes(w, h).1);
            (start, start)
        } else {
            for (color, width) in [(WHITE, 3.0), (RED, 1.7)] {
                match &stamp.region {
                    Region::Box(_) => polyline(
                        frame,
                        &[[x, y], [right, y], [right, bottom], [x, bottom], [x, y]],
                        width,
                        color,
                    ),
                    kind => {
                        let radius = match kind {
                            Region::Dwell(_) => 12.,
                            Region::Loop(_) => 18.,
                            _ => 7.,
                        };
                        ring(frame, [x, y], radius, width * 2., color)
                    }
                }
            }
            ([x, y], [right, bottom])
        };
        let margin = 17_f32.min(w / 2.).min(h / 2.);
        let candidates = [
            [x - 21., y - 21.],
            [right + 21., y - 21.],
            [x - 21., bottom + 21.],
            [right + 21., bottom + 21.],
            [x, y - 28.],
            [right + 28., y],
            [x, bottom + 28.],
            [x - 28., y],
        ];
        let anchor = candidates
            .into_iter()
            .find(|&[a, b]| {
                a >= margin
                    && a <= w - margin
                    && b >= margin
                    && b <= h - margin
                    && badges.iter().all(|([u, v], _)| (a - u).hypot(b - v) >= 33.)
            })
            .unwrap_or([x.clamp(margin, w - margin), y.clamp(margin, h - margin)]);
        badges.push((anchor, stamp.pin));
    }
    for (point, pin) in badges {
        draw_pin(frame, point, pin.0.into(), 1.);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ink_taps_and_strokes_are_visible_and_badged_at_the_start() {
        for path in [vec![[80, 160]], vec![[80, 160], [120, 120], [180, 60]]] {
            let mut frame = RgbaFrame::new(0, 240, 240, vec![255; 240 * 240 * 4]);
            let full = Rect::full(&frame);
            let stroke = path.len() > 1;
            stamp_region_pins(
                &mut frame,
                full,
                &[RegionStamp {
                    pin: Pin(1),
                    region: Region::Ink(path),
                }],
            );
            let green = |x: usize, y: usize| frame.rgba[(y * 240 + x) * 4 + 1];
            assert!(green(80, 160) < 150);
            assert!(green(52, 139) < 150);
            if stroke {
                assert!(green(120, 120) < 150);
                assert_eq!(green(52, 39), 255);
            }
        }
    }

    #[test]
    fn crops_merge_only_readable_targets_and_skip_large_boxes() {
        let f = RgbaFrame::new(0, 1800, 900, vec![255; 1800 * 900 * 4]);
        let stamps = [
            Region::Point([0, 0]),
            Region::Dwell([520, 300]),
            Region::Loop([1799, 899]),
            Region::Box(Rect {
                x: 0,
                y: 0,
                w: 1500,
                h: 800,
            }),
            Region::Ink(vec![[0, 0], [1499, 799]]),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, region)| RegionStamp {
            pin: Pin(i as u16 + 1),
            region,
        })
        .collect::<Vec<_>>();
        let crops = plan_crops(&f, &stamps);
        assert_eq!(crops.len(), 2);
        assert_eq!(crops[0].pins, [Pin(1), Pin(2)]);
        assert_eq!(
            crops[1].rect,
            Rect {
                x: 840,
                y: 300,
                w: 960,
                h: 600
            }
        );
        let mut painted = f.clone();
        stamp_region_pins(&mut painted, Rect::full(&f), &stamps);
        assert_ne!(painted.rgba, f.rgba);
    }
}
