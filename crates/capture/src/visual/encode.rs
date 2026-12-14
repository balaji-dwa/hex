//! Encode from clean, masked RGBA. No temporary files or PNG intermediates.
use super::Pin;
use super::render::{Rect, RegionStamp, plan_crops, stamp_region_pins};
use crate::model::RgbaFrame;
use anyhow::{Result, ensure};

pub const MAX_BYTES: usize = 4 << 20;
pub const MAX_EDGE: u32 = 2560;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Webp,
    Png,
}

pub struct Image {
    pub format: Format,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

pub struct Images {
    pub overview: Image,
    pub crops: Vec<(Vec<Pin>, Image)>,
    pub omitted: Vec<Pin>,
}

impl Images {
    pub fn bytes(&self) -> usize {
        self.overview.bytes.len() + self.crops.iter().map(|(_, i)| i.bytes.len()).sum::<usize>()
    }
}

/// Fit both edge and RGBA allocation limits without upsampling.
pub fn fit(w: u32, h: u32, edge: u32, bytes: usize) -> (u32, u32) {
    if w == 0 || h == 0 || edge == 0 || bytes < 4 {
        return (0, 0);
    }
    let scale = (edge as f64 / w.max(h) as f64)
        .min(1.)
        .min((bytes as f64 / (4. * w as f64 * h as f64)).sqrt());
    let dim = |n: u32| ((n as f64 * scale).floor() as u32).max(1);
    (dim(w), dim(h))
}

#[cfg(target_os = "macos")]
fn accelerate(src: &RgbaFrame, dst: &mut RgbaFrame) -> bool {
    use std::ffi::c_void;
    #[repr(C)]
    struct Buffer {
        data: *mut c_void,
        height: usize,
        width: usize,
        row_bytes: usize,
    }
    #[link(name = "Accelerate", kind = "framework")]
    unsafe extern "C" {
        fn vImageScale_ARGB8888(
            src: *const Buffer,
            dst: *const Buffer,
            temp: *mut c_void,
            flags: u32,
        ) -> isize;
    }
    let buffer = |f: &RgbaFrame, data| Buffer {
        data,
        height: f.height as usize,
        width: f.width as usize,
        row_bytes: f.width as usize * 4,
    };
    for frame in [src, &*dst] {
        let len = (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|pixels| pixels.checked_mul(4));
        if len != Some(frame.rgba.len()) {
            return false;
        }
    }
    let input = buffer(src, src.rgba.as_ptr().cast_mut().cast());
    let data = dst.rgba_mut().as_mut_ptr().cast();
    let output = buffer(dst, data);
    // SAFETY: distinct, tightly packed four-channel buffers live through the
    // synchronous call. All channels use the same filter regardless of order.
    unsafe { vImageScale_ARGB8888(&input, &output, std::ptr::null_mut(), 0) == 0 }
}

pub fn scale(src: &RgbaFrame, edge: u32, bytes: usize) -> RgbaFrame {
    let (w, h) = fit(src.width, src.height, edge, bytes);
    if (w, h) == (src.width, src.height) {
        return src.clone();
    }
    let mut dst = RgbaFrame::new(src.t_ms, w, h, vec![0; w as usize * h as usize * 4]);
    if w == 0 || h == 0 {
        return dst;
    }
    #[cfg(target_os = "macos")]
    if accelerate(src, &mut dst) {
        return dst;
    }
    let axis = |i: u32, n: u32, m: u32| {
        let p = ((i as f32 + 0.5) * n as f32 / m as f32 - 0.5).max(0.);
        let a = (p as usize).min(n as usize - 1);
        (a, (a + 1).min(n as usize - 1), p.fract())
    };
    let stride = src.width as usize * 4;
    let out = dst.rgba_mut();
    for y in 0..h {
        let (a, b, fy) = axis(y, src.height, h);
        for x in 0..w {
            let (u, v, fx) = axis(x, src.width, w);
            let p = crate::render::sample_bilinear(src, a * stride, b * stride, fy, u, v, fx);
            let i = (y as usize * w as usize + x as usize) * 4;
            out[i..i + 4].copy_from_slice(&p.map(|c| c.round() as u8));
        }
    }
    dst
}

fn webp(frame: &RgbaFrame, quality: f32, limit: usize) -> Option<Vec<u8>> {
    let mut config = webp::WebPConfig::new().ok()?;
    config.quality = quality;
    config.method = 1;
    config.thread_level = i32::from(frame.width.max(frame.height) >= 1200);
    let encoder = webp::Encoder::from_rgba(&frame.rgba, frame.width, frame.height);
    let data = encoder.encode_advanced(&config).ok()?;
    (data.len() <= limit).then(|| data.to_vec())
}

fn png(frame: &RgbaFrame) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_deflate_compression(png::DeflateCompression::Level(1));
        encoder.set_filter(png::Filter::Sub);
        encoder.write_header()?.write_image_data(&frame.rgba)?;
    }
    ensure!(bytes.len() <= MAX_BYTES, "image exceeds attachment cap");
    Ok(bytes)
}

fn bounded_webp(frame: &RgbaFrame, quality: f32, limit: usize) -> Option<Vec<u8>> {
    webp(frame, quality, limit).or_else(|| webp(frame, 65., limit))
}

fn encode(frame: &RgbaFrame, quality: f32) -> Result<Image> {
    let (width, height) = (frame.width, frame.height);
    ensure!(
        width.min(height) > 0 && width.max(height) <= MAX_EDGE,
        "invalid image dimensions"
    );
    let (format, bytes) = match bounded_webp(frame, quality, MAX_BYTES) {
        Some(data) => (Format::Webp, data),
        None => (Format::Png, png(frame)?),
    };
    Ok(Image {
        format,
        bytes,
        width,
        height,
    })
}

pub fn overview(clean: &RgbaFrame, stamps: &[RegionStamp]) -> Result<Image> {
    let mut out = scale(clean, 1600, usize::MAX);
    stamp_region_pins(&mut out, Rect::full(clean), stamps);
    encode(&out, 82.)
}

pub fn native_crop(clean: &RgbaFrame, r: Rect, stamps: &[RegionStamp]) -> Result<Image> {
    ensure!(
        r.w.min(r.h) > 0
            && r.w.max(r.h) <= MAX_EDGE
            && r.x.checked_add(r.w).is_some_and(|x| x <= clean.width)
            && r.y.checked_add(r.h).is_some_and(|y| y <= clean.height),
        "invalid native crop"
    );
    let mut rgba = Vec::with_capacity((r.w * r.h * 4) as usize);
    for y in r.y..r.y + r.h {
        let start = (y as usize * clean.width as usize + r.x as usize) * 4;
        rgba.extend_from_slice(&clean.rgba[start..start + r.w as usize * 4]);
    }
    let mut out = RgbaFrame::new(clean.t_ms, r.w, r.h, rgba);
    stamp_region_pins(&mut out, r, stamps);
    encode(&out, 85.)
}

pub fn render(clean: &RgbaFrame, stamps: &[RegionStamp]) -> Result<Images> {
    let mut crops = plan_crops(clean, stamps).into_iter().map(|crop| {
        let selected = stamps
            .iter()
            .filter(|s| crop.pins.contains(&s.pin))
            .cloned()
            .collect::<Vec<_>>();
        (crop.pins, native_crop(clean, crop.rect, &selected))
    });
    // Overlap the largest two pieces without an unbounded worker per pin.
    // Account for the overview first, preserving the original crop budget.
    let (overview, first) = if crops.len() == 0 {
        (overview(clean, stamps)?, None)
    } else {
        std::thread::scope(|scope| {
            let branch = scope.spawn(|| overview(clean, stamps));
            let first = crops.next();
            branch.join().unwrap().map(|image| (image, first))
        })?
    };
    let mut result = Images {
        overview,
        crops: Vec::new(),
        omitted: Vec::new(),
    };
    let mut total = result.bytes();
    for (pins, image) in first.into_iter().chain(crops) {
        if let Ok(image) = image
            && total + image.bytes.len() <= super::ring::CACHE_BYTES
        {
            total += image.bytes.len();
            result.crops.push((pins, image));
        } else {
            result.omitted.extend(pins);
        }
    }
    Ok(result)
}

impl Image {
    pub fn decode(&self) -> Option<RgbaFrame> {
        match self.format {
            Format::Png => crate::render::decode_png(std::io::Cursor::new(&self.bytes)).ok(),
            Format::Webp => {
                let image = webp::Decoder::new(&self.bytes).decode()?;
                let rgba = if image.is_alpha() {
                    image.to_vec()
                } else {
                    image
                        .chunks_exact(3)
                        .flat_map(|c| [c[0], c[1], c[2], 255])
                        .collect()
                };
                Some(RgbaFrame::new(0, image.width(), image.height(), rgba))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oversized_crop_retries_at_lower_quality() {
        let rgba = (0u32..256 * 256)
            .flat_map(|i| {
                let [r, g, b, _] = i.wrapping_mul(2654435761).to_le_bytes();
                [r, g, b, 255]
            })
            .collect();
        let frame = RgbaFrame::new(0, 256, 256, rgba);
        let smaller = webp(&frame, 65., MAX_BYTES).unwrap();
        assert!(webp(&frame, 85., smaller.len()).is_none());
        assert_eq!(bounded_webp(&frame, 85., smaller.len()).unwrap(), smaller);
    }

    #[test]
    fn masked_native_crop_is_lossy_and_overview_is_bounded() {
        let mut frame = RgbaFrame::new(1, 2000, 400, vec![255; 2000 * 400 * 4]);
        let rect = Rect {
            x: 40,
            y: 40,
            w: 80,
            h: 90,
        };
        super::super::render::mask_secure_fields(&mut frame, &[rect]);
        let image = native_crop(&frame, rect, &[]).unwrap();
        assert_eq!(image.format, Format::Webp);
        assert_eq!(&image.bytes[12..16], b"VP8 ");
        assert!(
            image
                .decode()
                .unwrap()
                .rgba
                .chunks_exact(4)
                .all(|p| p[..3].iter().all(|&v| v < 10) && p[3] == 255)
        );
        let image = overview(&frame, &[]).unwrap();
        assert_eq!((image.width, image.height), (1600, 320));
        assert_eq!(&image.bytes[12..16], b"VP8 ");
        assert!(image.decode().unwrap().rgba[(60 * 1600 + 60) * 4] < 10);
        assert!(png(&frame).unwrap().starts_with(b"\x89PNG"));
    }
}
