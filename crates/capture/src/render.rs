//! PNG output and deterministic, CPU-rendered review images.
mod annotations;
mod glyphs;
pub use annotations::*;

use crate::model::*;
use glyphs::glyph;
use std::path::Path;
mod mark_badges;
mod sheet_layout;
use sheet_layout::plan_contact_sheet_rows;

type Color = [u8; 4];
pub(crate) const RED: Color = [255, 59, 48, 255];
pub(crate) const WHITE: Color = [255, 255, 255, 255];

pub fn encode_png(frame: &RgbaFrame) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        frame.width > 0 && frame.height > 0,
        "PNG dimensions must be nonzero"
    );
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .and_then(|n| n.checked_mul(4));
    anyhow::ensure!(
        expected == Some(frame.rgba.len()),
        "Invalid RGBA buffer length"
    );
    let mut bytes = Vec::with_capacity((frame.rgba.len() / 8).max(16_384));
    {
        let mut encoder = png::Encoder::new(&mut bytes, frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::Sub);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&frame.rgba)?;
        writer.finish()?;
    }
    Ok(bytes)
}

/// Encodes a keyframe PNG with its mark and corner index badges applied.
///
/// Uniquely owned buffers are stamped in place. Shared buffers (such as raw predecoded keyframes
/// kept cached while speculative visuals render) with no interior mark badges only copy the top
/// badge band so the full-resolution RGBA buffer stays zero-copy shared.
pub fn encode_stamped_keyframe_png(
    mut frame: RgbaFrame,
    keyframe: &Keyframe,
) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        frame.width > 0 && frame.height > 0,
        "PNG dimensions must be nonzero"
    );
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .and_then(|n| n.checked_mul(4));
    anyhow::ensure!(
        expected == Some(frame.rgba.len()),
        "Invalid RGBA buffer length"
    );
    let w = frame.width as f32;
    let h = frame.height as f32;
    let badge_k = (h / 480.0).min(w / 280.0).max(0.45);
    let size = 16.0 * badge_k;
    let badge_h = size * 1.5;
    let inset = 5.0 * badge_k;
    let ring = (1.4 * badge_k).max(1.0);
    let band_h = ((inset + badge_h + ring + size * 0.5).ceil() as u32 + 4).min(frame.height);
    if std::sync::Arc::strong_count(&frame.rgba) > 1
        && frame.mark_badges.is_empty()
        && band_h < frame.height
    {
        use std::io::Write;
        let band_bytes = (frame.width as usize) * (band_h as usize) * 4;
        let mut band = RgbaFrame::new(
            frame.t_ms,
            frame.width,
            band_h,
            frame.rgba[..band_bytes].to_vec(),
        );
        draw_keyframe_badge(
            &mut band,
            [0.0, 0.0, w, h],
            keyframe,
            badge_k,
            frame.badge_top_right,
        );
        let mut bytes = Vec::with_capacity((frame.rgba.len() / 8).max(16_384));
        {
            let mut encoder = png::Encoder::new(&mut bytes, frame.width, frame.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Fast);
            encoder.set_filter(png::Filter::Sub);
            let mut writer = encoder.write_header()?;
            let mut stream = writer.stream_writer_with_size(64 * 1024)?;
            stream.write_all(&band.rgba)?;
            stream.write_all(&frame.rgba[band_bytes..])?;
            stream.finish()?;
        }
        return Ok(bytes);
    }
    mark_badges::stamp(&mut frame, [0.0, 0.0, w, h]);
    stamp_keyframe_badge_in_place(&mut frame, keyframe);
    encode_png(&frame)
}

pub fn save_png(frame: &RgbaFrame, path: &Path) -> anyhow::Result<()> {
    crate::routing::undo::write_private(path, &encode_png(frame)?)?;
    Ok(())
}

pub fn decode_png<R: std::io::BufRead + std::io::Seek>(source: R) -> anyhow::Result<RgbaFrame> {
    let mut decoder = png::Decoder::new(source);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| anyhow::anyhow!("PNG is too large"))?;
    let mut data = vec![0; size];
    let info = reader.next_frame(&mut data)?;
    anyhow::ensure!(
        info.bit_depth == png::BitDepth::Eight,
        "Unsupported PNG bit depth"
    );
    let data = &data[..info.buffer_size()];
    let mut rgba = Vec::with_capacity(info.width as usize * info.height as usize * 4);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(data),
        png::ColorType::Rgb => {
            for p in data.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
        }
        png::ColorType::Grayscale => {
            for &v in data {
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for p in data.as_chunks::<2>().0 {
                rgba.extend_from_slice(&[p[0], p[0], p[0], p[1]]);
            }
        }
        png::ColorType::Indexed => anyhow::bail!("PNG palette was not expanded"),
    }
    Ok(RgbaFrame::new(0, info.width, info.height, rgba))
}

/// Box-filtered copy at most `max_w` wide.
pub fn downscale(frame: &RgbaFrame, max_w: u32) -> RgbaFrame {
    let f = frame.width.div_ceil(max_w.max(1)).max(1);
    if f == 1 {
        return frame.clone();
    }
    let (w, h) = (frame.width / f, frame.height / f);
    let mut rgba = vec![0_u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0_u32; 4];
            for dy in 0..f {
                let row = ((y * f + dy) * frame.width + x * f) as usize * 4;
                for px in frame.rgba[row..row + f as usize * 4].as_chunks::<4>().0 {
                    for (a, v) in acc.iter_mut().zip(px) {
                        *a += u32::from(*v);
                    }
                }
            }
            let i = ((y * w + x) * 4) as usize;
            for c in 0..4 {
                rgba[i + c] = (acc[c] / (f * f)) as u8;
            }
        }
    }
    RgbaFrame::new(frame.t_ms, w, h, rgba)
}

fn solid(width: u32, height: u32, color: Color) -> RgbaFrame {
    let mut rgba = vec![0; width as usize * height as usize * 4];
    for p in rgba.as_chunks_mut::<4>().0 {
        p.copy_from_slice(&color);
    }
    RgbaFrame::new(0, width, height, rgba)
}

const SHEET_PAD: u32 = 6;
const SHEET_GAP: u32 = 6;
const SHEET_BG: Color = [28, 29, 34, 255];
/// One chip size on every tile, about 24 px square with its ring: the smallest that models still
/// read on a sheet shown at half size (20 px wasn't).
const SHEET_CHIP_K: f32 = 0.9;
const SHEET_MAX_EDGE: f32 = 1600.0;
const SHEET_MAX_PIXELS: f32 = 1_560_000.0;

pub fn render_contact_sheet_for_duration(
    duration_ms: u64,
    annotated_frames: &[(Keyframe, RgbaFrame)],
) -> RgbaFrame {
    let frames = annotated_frames;
    if frames.is_empty() {
        let mut sheet = solid(640, 360, SHEET_BG);
        sheet.t_ms = duration_ms;
        return sheet;
    }

    let aspects: Vec<f32> = frames
        .iter()
        .map(|(_, f)| (f.width.max(1) as f32 / f.height.max(1) as f32).clamp(0.25, 4.5))
        .collect();
    let rows = plan_contact_sheet_rows(&aspects);
    let row_aspects: Vec<f32> = rows
        .iter()
        .map(|r| aspects[r.clone()].iter().sum::<f32>().max(0.1))
        .collect();
    let inv_sum: f32 = row_aspects.iter().map(|a| 1.0 / a).sum();
    let sheet_aspect = 1.0 / inv_sum.max(0.01);

    let pad = SHEET_PAD as f32;
    let gap = SHEET_GAP as f32;
    let native_row_w = rows
        .iter()
        .map(|r| {
            let sum_w: u32 = frames[r.clone()].iter().map(|(_, f)| f.width).sum();
            sum_w as f32 + gap * r.len().saturating_sub(1) as f32
        })
        .fold(0.0f32, f32::max);
    let min_inner_w = if frames.len() == 1 { 640.0 } else { 960.0 };
    let desired_inner_w = native_row_w.max(min_inner_w);

    let mut w_inner = if sheet_aspect >= 1.0 {
        (SHEET_MAX_EDGE - 2.0 * pad).min(desired_inner_w)
    } else {
        ((SHEET_MAX_EDGE - 2.0 * pad) * sheet_aspect).min(desired_inner_w)
    };

    let calc_h_inner = |wi: f32| -> f32 {
        rows.iter()
            .zip(&row_aspects)
            .map(|(r, &a)| {
                let avail = (wi - gap * r.len().saturating_sub(1) as f32).max(32.0);
                avail / a
            })
            .sum::<f32>()
            + gap * rows.len().saturating_sub(1) as f32
    };

    let h_inner = calc_h_inner(w_inner);
    let mut total_w = w_inner + 2.0 * pad;
    let total_h = h_inner + 2.0 * pad;

    let mut scale = 1.0f32;
    if total_w.max(total_h) > SHEET_MAX_EDGE {
        scale = scale.min(SHEET_MAX_EDGE / total_w.max(total_h));
    }
    if total_w * total_h > SHEET_MAX_PIXELS {
        scale = scale.min((SHEET_MAX_PIXELS / (total_w * total_h)).sqrt());
    }
    if scale < 1.0 {
        w_inner = ((total_w * scale) - 2.0 * pad).max(64.0);
        total_w = w_inner + 2.0 * pad;
    }

    let inner_w_px = total_w.round().max(64.0) as u32 - 2 * SHEET_PAD;
    let row_heights_px: Vec<u32> = rows
        .iter()
        .zip(&row_aspects)
        .map(|(r, &a)| {
            let total_gap = SHEET_GAP * r.len().saturating_sub(1) as u32;
            let avail_w = inner_w_px.saturating_sub(total_gap).max(1);
            (avail_w as f32 / a).round().max(1.0) as u32
        })
        .collect();

    let width = inner_w_px + 2 * SHEET_PAD;
    let height = 2 * SHEET_PAD
        + row_heights_px.iter().sum::<u32>()
        + SHEET_GAP * rows.len().saturating_sub(1) as u32;

    let mut sheet = solid(width, height, SHEET_BG);
    sheet.t_ms = duration_ms;

    let mut cells = Vec::with_capacity(frames.len());
    let mut row_y = SHEET_PAD;
    for (r_idx, row) in rows.iter().enumerate() {
        let row_h = row_heights_px[r_idx];
        let k = row.len();
        let total_gap = SHEET_GAP * k.saturating_sub(1) as u32;
        let avail_w = inner_w_px.saturating_sub(total_gap);
        let a_row = row_aspects[r_idx];
        let mut cum_a = 0.0f32;

        for (j, i) in row.clone().enumerate() {
            let x0 = (avail_w as f32 * (cum_a / a_row)).round() as u32;
            cum_a += aspects[i];
            let x1 = if j + 1 == k {
                avail_w
            } else {
                (avail_w as f32 * (cum_a / a_row)).round() as u32
            };
            let cell_w = x1.saturating_sub(x0).max(1);
            let cell_x = SHEET_PAD + x0 + j as u32 * SHEET_GAP;
            let rect = [cell_x as f32, row_y as f32, cell_w as f32, row_h as f32];
            cells.push((i, rect));
        }
        row_y += row_h + SHEET_GAP;
    }

    for (i, rect) in cells {
        let (kf, image) = &frames[i];
        blit_scaled(&mut sheet, image, rect, 0.0);
        sheet.mark_badges.clone_from(&image.mark_badges);
        mark_badges::stamp(&mut sheet, rect);
        draw_keyframe_badge(&mut sheet, rect, kf, SHEET_CHIP_K, image.badge_top_right);
    }
    sheet.mark_badges.clear();
    sheet
}

/// An `M:SS.mmm` pill in the bottom-left corner, for `scrawl zoom` cells; `k` is how many frame
/// pixels make one pixel of the finished sheet.
pub fn draw_time_label(frame: &mut RgbaFrame, text: &str, k: f32) {
    let (w, h) = (frame.width as f32, frame.height as f32);
    if w == 0.0 || h == 0.0 {
        return;
    }
    let k = k.max(0.5);
    let font_size = 13.0 * k;
    let pill_h = 22.0 * k;
    let text_w = text_width(text, font_size, true);
    let pill_w = text_w + 14.0 * k;
    let margin = 6.0 * k;
    let (x, y) = (margin, h - pill_h - margin);
    rounded(
        frame,
        [x, y, pill_w, pill_h],
        pill_h * 0.5,
        [255, 255, 255, 42],
    );
    rounded(
        frame,
        [x + 1.0, y + 1.0, pill_w - 2.0, pill_h - 2.0],
        pill_h * 0.5 - 1.0,
        [18, 18, 20, 218],
    );
    draw_text(
        frame,
        text,
        x + 7.0 * k,
        y + 5.0 * k,
        font_size,
        WHITE,
        true,
    );
}

/// A tight grid of every frame of a `scrawl zoom` burst, in time order: four portrait or three
/// landscape frames to a row.
pub fn render_zoom_sheet(frames: &[RgbaFrame]) -> RgbaFrame {
    const PAD: f32 = 12.0;
    const GAP: f32 = 10.0;
    if frames.is_empty() {
        return solid(640, 360, [20, 20, 20, 255]);
    }
    let portrait = frames.iter().all(|f| f.height > f.width);
    let (cell, columns) = if portrait { (300.0, 4) } else { (480.0, 3) };
    let columns = frames.len().min(columns);
    let sizes: Vec<[f32; 2]> = frames
        .iter()
        .map(|f| {
            let scale = cell / f.width.max(1) as f32;
            [cell, f.height as f32 * scale]
        })
        .collect();
    let rows: Vec<f32> = sizes
        .chunks(columns)
        .map(|row| row.iter().map(|s| s[1]).fold(0.0, f32::max))
        .collect();
    let width = (PAD * 2.0 + cell * columns as f32 + GAP * (columns - 1) as f32) as u32;
    let height = (PAD * 2.0 + rows.iter().sum::<f32>() + GAP * rows.len().saturating_sub(1) as f32)
        .ceil() as u32;
    let mut sheet = solid(width, height, [20, 20, 20, 255]);
    let mut y = PAD;
    for (row, row_h) in rows.iter().enumerate() {
        for col in 0..columns {
            let i = row * columns + col;
            let (Some(size), Some(frame)) = (sizes.get(i), frames.get(i)) else {
                continue;
            };
            let x = PAD + col as f32 * (cell + GAP);
            rounded(&mut sheet, [x, y, size[0], size[1]], 8.0, [46, 46, 48, 255]);
            blit_scaled(
                &mut sheet,
                frame,
                [x + 1.0, y + 1.0, size[0] - 2.0, size[1] - 2.0],
                7.0,
            );
        }
        y += row_h + GAP;
    }
    sheet
}

pub(crate) fn sample_bilinear(
    src: &RgbaFrame,
    row0: usize,
    row1: usize,
    fy: f32,
    x0: usize,
    x1: usize,
    fx: f32,
) -> [f32; 4] {
    let w_y0 = 1.0 - fy;
    let w00 = (1.0 - fx) * w_y0;
    let w10 = fx * w_y0;
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;
    let i00 = row0 + x0 * 4;
    let i10 = row0 + x1 * 4;
    let i01 = row1 + x0 * 4;
    let i11 = row1 + x1 * 4;
    let p00 = &src.rgba[i00..i00 + 4];
    let p10 = &src.rgba[i10..i10 + 4];
    let p01 = &src.rgba[i01..i01 + 4];
    let p11 = &src.rgba[i11..i11 + 4];
    if (p00[3] & p10[3] & p01[3] & p11[3]) == 255 {
        return [
            p00[0] as f32 * w00 + p10[0] as f32 * w10 + p01[0] as f32 * w01 + p11[0] as f32 * w11,
            p00[1] as f32 * w00 + p10[1] as f32 * w10 + p01[1] as f32 * w01 + p11[1] as f32 * w11,
            p00[2] as f32 * w00 + p10[2] as f32 * w10 + p01[2] as f32 * w01 + p11[2] as f32 * w11,
            255.0,
        ];
    }
    let mut accum = [0.0f32; 4];
    for (p, weight) in [(p00, w00), (p10, w10), (p01, w01), (p11, w11)] {
        let a = p[3] as f32 / 255.0;
        for c in 0..3 {
            accum[c] += p[c] as f32 * a * weight;
        }
        accum[3] += a * weight;
    }
    if accum[3] > 0.0 {
        [
            accum[0] / accum[3],
            accum[1] / accum[3],
            accum[2] / accum[3],
            accum[3] * 255.0,
        ]
    } else {
        [0.0; 4]
    }
}

fn blit_scaled(dst: &mut RgbaFrame, src: &RgbaFrame, rect: [f32; 4], radius: f32) {
    let [x, y, w, h] = rect;
    if src.width == 0 || src.height == 0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    let src_w = src.width as usize;
    let src_h = src.height as usize;
    let dst_w = dst.width as usize;
    let px_start = (x.floor() as i32).max(0);
    let px_end = ((x + w).ceil() as i32).min(dst.width as i32);
    if px_start >= px_end {
        return;
    }
    let inv_w = src.width as f32 / w;
    let inv_h = src.height as f32 / h;
    let max_sx = src.width.saturating_sub(1) as f32;
    let max_sy = src.height.saturating_sub(1) as f32;
    let supersample = inv_w > 1.35 || inv_h > 1.35;

    let x_tap = |sample_x: f32| -> (usize, usize, f32) {
        let sx = sample_x.clamp(0.0, max_sx);
        let x0 = sx.floor() as usize;
        let x1 = (x0 + 1).min(src_w - 1);
        (x0, x1, sx - x0 as f32)
    };
    let y_tap = |sample_y: f32| -> (usize, usize, f32) {
        let sy = sample_y.clamp(0.0, max_sy);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        (y0 * src_w * 4, y1 * src_w * 4, sy - y0 as f32)
    };

    // Precompute X sample taps across the horizontal span once.
    let span = (px_end - px_start) as usize;
    let mut x_taps = Vec::with_capacity(span);
    for px in px_start..px_end {
        let cx = px as f32 + 0.5;
        if supersample {
            let sx_a = (cx - 0.25 - x) * inv_w - 0.5;
            let sx_b = (cx + 0.25 - x) * inv_w - 0.5;
            x_taps.push((cx, x_tap(sx_a), x_tap(sx_b)));
        } else {
            let t = x_tap((cx - x) * inv_w - 0.5);
            x_taps.push((cx, t, t));
        }
    }

    for py in (y.floor() as i32).max(0)..((y + h).ceil() as i32).min(dst.height as i32) {
        let cy = py as f32 + 0.5;
        let (ya, yb) = if supersample {
            (
                y_tap((cy - 0.25 - y) * inv_h - 0.5),
                y_tap((cy + 0.25 - y) * inv_h - 0.5),
            )
        } else {
            let t = y_tap((cy - y) * inv_h - 0.5);
            (t, t)
        };
        let dst_row = py as usize * dst_w * 4;
        let y_inside_band = cy >= y + r + 0.5 && cy <= y + h - r - 0.5;
        let y_inside_box = cy >= y + 0.5 && cy <= y + h - 0.5;

        for (idx, &(cx, xa, xb)) in x_taps.iter().enumerate() {
            let px = px_start + idx as i32;
            let full_cov = (y_inside_band && cx >= x + 0.5 && cx <= x + w - 0.5)
                || (y_inside_box && cx >= x + r + 0.5 && cx <= x + w - r - 0.5);
            let coverage = if full_cov {
                1.0
            } else {
                let c = (0.5 - rounded_distance(cx, cy, rect, radius)).clamp(0.0, 1.0);
                if c <= 0.0 {
                    continue;
                }
                c
            };

            let rgba = if supersample {
                let s00 = sample_bilinear(src, ya.0, ya.1, ya.2, xa.0, xa.1, xa.2);
                let s10 = sample_bilinear(src, ya.0, ya.1, ya.2, xb.0, xb.1, xb.2);
                let s01 = sample_bilinear(src, yb.0, yb.1, yb.2, xa.0, xa.1, xa.2);
                let s11 = sample_bilinear(src, yb.0, yb.1, yb.2, xb.0, xb.1, xb.2);
                [
                    ((s00[0] + s10[0] + s01[0] + s11[0]) * 0.25).round() as u8,
                    ((s00[1] + s10[1] + s01[1] + s11[1]) * 0.25).round() as u8,
                    ((s00[2] + s10[2] + s01[2] + s11[2]) * 0.25).round() as u8,
                    ((s00[3] + s10[3] + s01[3] + s11[3]) * 0.25).round() as u8,
                ]
            } else {
                let s = sample_bilinear(src, ya.0, ya.1, ya.2, xa.0, xa.1, xa.2);
                [
                    s[0].round() as u8,
                    s[1].round() as u8,
                    s[2].round() as u8,
                    s[3].round() as u8,
                ]
            };

            if full_cov && rgba[3] == 255 {
                let out_i = dst_row + px as usize * 4;
                dst.rgba_mut()[out_i..out_i + 4].copy_from_slice(&rgba);
            } else if rgba[3] > 0 {
                blend(dst, px, py, rgba, coverage);
            }
        }
    }
}

#[cfg(test)]
fn wrap_text(text: &str, size: f32, width: f32, bold: bool) -> Vec<String> {
    wrap_text_indented(text, size, width, width, bold)
}

#[cfg(test)]
fn wrap_text_indented(
    text: &str,
    size: f32,
    width: f32,
    first_width: f32,
    bold: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let candidate = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            let available = if lines.is_empty() { first_width } else { width };
            if text_width(&candidate, size, bold) <= available {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            // Character boundaries avoid slicing inside UTF-8, including emoji.
            for ch in word.chars() {
                let mut candidate = line.clone();
                candidate.push(ch);
                let available = if lines.is_empty() { first_width } else { width };
                if !line.is_empty() && text_width(&candidate, size, bold) > available {
                    lines.push(std::mem::take(&mut line));
                }
                line.push(ch);
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
    }
    lines
}

#[cfg(target_os = "macos")]
mod native_text {
    use core_foundation::{
        attributed_string::CFMutableAttributedString,
        base::{CFRange, TCFType},
        boolean::CFBoolean,
        string::CFString,
    };
    use core_graphics::{
        base::kCGImageAlphaNone,
        color_space::CGColorSpace,
        context::{CGContext, CGTextDrawingMode},
    };
    use core_text::{
        font::{self, CTFont},
        line::CTLine,
        string_attributes::{kCTFontAttributeName, kCTForegroundColorFromContextAttributeName},
    };

    pub fn line(text: &str, size: f32, bold: bool) -> Option<(CTFont, CTLine)> {
        let font = font::new_from_name(
            if bold {
                "HelveticaNeue-Bold"
            } else {
                "HelveticaNeue"
            },
            size as f64,
        )
        .ok()?;
        let mut attributed = CFMutableAttributedString::new();
        attributed.replace_str(&CFString::new(text), CFRange::init(0, 0));
        unsafe {
            attributed.set_attribute(
                CFRange::init(0, attributed.char_len()),
                kCTFontAttributeName,
                &font,
            );
            attributed.set_attribute(
                CFRange::init(0, attributed.char_len()),
                kCTForegroundColorFromContextAttributeName,
                &CFBoolean::true_value(),
            );
        }
        let line = CTLine::new_with_attributed_string(attributed.as_concrete_TypeRef());
        Some((font, line))
    }

    pub fn mask(text: &str, size: f32, bold: bool) -> Option<(usize, usize, Vec<u8>)> {
        let (font, line) = line(text, size, bold)?;
        let width = line.get_typographic_bounds().width.ceil().max(1.0) as usize + 4;
        let height = (font.ascent() + font.descent() + font.leading())
            .ceil()
            .max(1.0) as usize
            + 4;
        let space = CGColorSpace::create_device_gray();
        let mut ctx = CGContext::create_bitmap_context(
            None,
            width,
            height,
            8,
            width,
            &space,
            kCGImageAlphaNone,
        );
        ctx.data().fill(0);
        ctx.set_should_antialias(true);
        ctx.set_gray_fill_color(1.0, 1.0);
        ctx.set_text_drawing_mode(CGTextDrawingMode::CGTextFill);
        ctx.set_text_position(2.0, height as f64 - 2.0 - font.ascent());
        line.draw(&ctx);
        ctx.flush();
        Some((width, height, ctx.data().to_vec()))
    }
}

/// Arial (Windows' Helvetica) from the system fonts, through `ab_glyph`.
#[cfg(target_os = "windows")]
mod native_text {
    use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
    use std::sync::OnceLock;

    fn font(bold: bool) -> Option<&'static FontVec> {
        static REGULAR: OnceLock<Option<FontVec>> = OnceLock::new();
        static BOLD: OnceLock<Option<FontVec>> = OnceLock::new();
        let load = |name: &str| {
            let dir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
            let bytes = std::fs::read(std::path::Path::new(&dir).join("Fonts").join(name)).ok()?;
            FontVec::try_from_vec(bytes).ok()
        };
        if bold {
            BOLD.get_or_init(|| load("arialbd.ttf")).as_ref()
        } else {
            REGULAR.get_or_init(|| load("arial.ttf")).as_ref()
        }
    }

    /// Glyph positions along the baseline, kerned.
    fn layout(text: &str, size: f32, bold: bool) -> Option<(f32, Vec<ab_glyph::Glyph>)> {
        let font = font(bold)?.as_scaled(PxScale::from(size));
        let mut x = 0.0;
        let mut previous = None;
        let mut glyphs = Vec::new();
        for ch in text.chars() {
            let id = font.glyph_id(ch);
            if let Some(prev) = previous {
                x += font.kern(prev, id);
            }
            glyphs.push(id.with_scale_and_position(size, ab_glyph::point(x, font.ascent())));
            x += font.h_advance(id);
            previous = Some(id);
        }
        Some((x, glyphs))
    }

    pub fn width(text: &str, size: f32, bold: bool) -> Option<f32> {
        layout(text, size, bold).map(|(w, _)| w)
    }

    /// An 8-bit coverage mask with 2 px of padding, like the macOS CoreText one.
    pub fn mask(text: &str, size: f32, bold: bool) -> Option<(usize, usize, Vec<u8>)> {
        let font = font(bold)?;
        let scaled = font.as_scaled(PxScale::from(size));
        let (w, glyphs) = layout(text, size, bold)?;
        let width = w.ceil().max(1.0) as usize + 4;
        let height = (scaled.ascent() - scaled.descent() + scaled.line_gap())
            .ceil()
            .max(1.0) as usize
            + 4;
        let mut pixels = vec![0_u8; width * height];
        for glyph in glyphs {
            let Some(outline) = font.outline_glyph(glyph) else {
                continue;
            };
            let bounds = outline.px_bounds();
            outline.draw(|gx, gy, coverage| {
                let x = bounds.min.x as i32 + gx as i32 + 2;
                let y = bounds.min.y as i32 + gy as i32 + 2;
                if x >= 0 && y >= 0 && (x as usize) < width && (y as usize) < height {
                    let p = &mut pixels[y as usize * width + x as usize];
                    *p = (*p).max((coverage.clamp(0.0, 1.0) * 255.0) as u8);
                }
            });
        }
        Some((width, height, pixels))
    }
}

fn text_width(text: &str, size: f32, bold: bool) -> f32 {
    #[cfg(target_os = "macos")]
    if let Some((_, line)) = native_text::line(text, size, bold) {
        return line.get_typographic_bounds().width as f32;
    }
    #[cfg(target_os = "windows")]
    if let Some(width) = native_text::width(text, size, bold) {
        return width;
    }
    let _ = bold;
    text.chars().count() as f32 * size * 6.0 / 7.0
}

fn draw_text(
    frame: &mut RgbaFrame,
    text: &str,
    x: f32,
    y: f32,
    size: f32,
    color: Color,
    bold: bool,
) {
    if text.is_empty() || size <= 0.0 {
        return;
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if let Some((width, height, pixels)) = native_text::mask(text, size, bold) {
        for py in 0..height {
            for px in 0..width {
                blend(
                    frame,
                    x.round() as i32 + px as i32 - 2,
                    y.round() as i32 + py as i32 - 2,
                    color,
                    pixels[py * width + px] as f32 / 255.0,
                );
            }
        }
        return;
    }
    let _ = bold;
    let scale = size / 7.0;
    for (index, ch) in text.chars().enumerate() {
        let rows = glyph(ch);
        for (row, bits) in rows.iter().enumerate() {
            for col in 0..5 {
                if bits & (1 << (4 - col)) != 0 {
                    rounded(
                        frame,
                        [
                            x + (index * 6 + col) as f32 * scale,
                            y + row as f32 * scale,
                            scale,
                            scale,
                        ],
                        0.0,
                        color,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn key(index: usize) -> Keyframe {
        Keyframe {
            index,
            t: 4000,
            reason: KeyframeReason::Mark,
            file: format!("frames/{index}.png"),
            event: "✎ circled region x 0.42–0.58, y 0.26–0.34 over “Band header”".into(),
            said: Some("When I click Used 12 tools…".into()),
            mark_id: None,
            cursor: None,
        }
    }

    #[test]
    fn opaque_rounded_spans_match_source_over_edges_and_clipping() {
        for rect in [
            [0.0, 0.0, 32.0, 24.0],
            [-4.25, -2.5, 21.75, 16.25],
            [8.75, 5.25, 31.5, 24.75],
            [2.25, 3.75, 0.5, 1.25],
            [-50.0, 0.0, 5.0, 5.0],
            [40.0, 0.0, 5.0, 5.0],
        ] {
            for radius in [0.0, 0.25, 2.5, 10.0, 100.0] {
                for alpha in [0, 127, 255] {
                    let color = [59, 130, 243, alpha];
                    let mut expected = solid(32, 24, [90, 60, 30, 137]);
                    let mut actual = expected.clone();
                    rounded(&mut actual, rect, radius, color);
                    let [x, y, w, h] = rect;
                    for py in (y.floor() as i32 - 1).max(0)..((y + h).ceil() as i32 + 1).min(24) {
                        for px in (x.floor() as i32 - 1).max(0)..((x + w).ceil() as i32 + 1).min(32)
                        {
                            let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
                            let qx = (px as f32 + 0.5 - x - w * 0.5).abs() - w * 0.5 + r;
                            let qy = (py as f32 + 0.5 - y - h * 0.5).abs() - h * 0.5 + r;
                            let distance = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                            let coverage = (0.5 - distance).clamp(0.0, 1.0);
                            blend(&mut expected, px, py, color, coverage);
                        }
                    }
                    assert_eq!(
                        actual.rgba, expected.rgba,
                        "rect={rect:?} radius={radius} alpha={alpha}"
                    );
                }
            }
        }
    }

    #[test]
    fn swipes_leave_a_trail_on_phone_keyframes() {
        let base = solid(400, 860, [240, 240, 240, 255]);
        let swipe = InteractionEvent::Drag {
            t: 3000,
            t1: 3400,
            x0: 0.5,
            y0: 0.8,
            x1: 0.5,
            y1: 0.3,
            label: None,
            button: Some("touch".into()),
            path: vec![[0.5, 0.8], [0.52, 0.55], [0.5, 0.3]],
        };
        let blue = |frame: &RgbaFrame| {
            frame
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[2] > 200 && p[0] < 120)
                .count()
        };
        let after =
            render_annotated_keyframe(&base, &key(1), &[], &[], std::slice::from_ref(&swipe));
        assert!(blue(&after) > 500, "trail missing");
        let mut later = key(1);
        later.t = 6000;
        let stale = render_annotated_keyframe(&base, &later, &[], &[], &[swipe]);
        assert_eq!(blue(&stale), 0, "an old swipe should not be drawn");
    }

    /// A click is marked by a thin ring and a small dot: what was clicked stays visible.
    #[test]
    fn click_marks_leave_what_they_mark_visible() {
        let base = solid(1280, 800, [240, 240, 240, 255]);
        let mut keyframe = key(1);
        keyframe.reason = KeyframeReason::Click;
        keyframe.cursor = Some([0.5, 0.5]);
        let after = render_annotated_keyframe(&base, &keyframe, &[], &[], &[]);
        let changed: Vec<(usize, usize)> = (0..800)
            .flat_map(|y| (0..1280).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let i = (y * 1280 + x) * 4;
                after.rgba[i..i + 4] != base.rgba[i..i + 4]
            })
            .filter(|&(x, y)| x > 600 && x < 680 && y > 360 && y < 440)
            .collect();
        assert!(!changed.is_empty(), "click mark missing");
        // A quarter of the filled 18 px disc it replaces, and the band between dot and ring is
        // left alone.
        assert!(changed.len() < 260, "{} px painted", changed.len());
        for (x, y) in [(645, 400), (640, 395), (636, 400)] {
            let i = (y * 1280 + x) * 4;
            assert_eq!(
                after.rgba[i..i + 4],
                base.rgba[i..i + 4],
                "({x}, {y}) covered"
            );
        }
        // Nothing is opaque: the screen shows through every pixel of the mark.
        for (x, y) in changed {
            let i = (y * 1280 + x) * 4;
            assert!(after.rgba[i] > 20, "({x}, {y}) hides the screen");
        }
    }

    #[test]
    fn png_round_trip_preserves_rgba_including_alpha() {
        let frame = RgbaFrame::new(
            123,
            2,
            2,
            vec![
                255, 59, 48, 255, 3, 5, 7, 0, 23, 42, 91, 128, 255, 255, 255, 255,
            ],
        );
        let result = decode_png(Cursor::new(encode_png(&frame).unwrap())).unwrap();
        assert_eq!((result.width, result.height), (2, 2));
        assert_eq!(result.rgba, frame.rgba);
    }

    #[test]
    fn active_ink_paints_red_but_future_ink_is_hidden() {
        let base = solid(320, 200, [20, 20, 20, 255]);
        let stroke = Stroke {
            t0: 3500,
            t1: 3900,
            fw: 320,
            fh: 200,
            on: None,
            pin: None,
            laser: false,
            pts: vec![1500, 6000, 0, 5000, 6000, 200, 8500, 6000, 400],
        };
        let result =
            render_annotated_keyframe(&base, &key(1), std::slice::from_ref(&stroke), &[], &[]);
        let red = result
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(i, p)| i / 320 > 100 && p[0] == 255 && p[3] == 255)
            .count();
        assert!(
            red > 80,
            "Expected opaque red stroke pixels below the badge, got {red}"
        );
        let future = Stroke {
            t0: 5000,
            t1: 5400,
            ..stroke
        };
        let result = render_annotated_keyframe(&base, &key(1), &[future], &[], &[]);
        assert_eq!(&result.rgba[100 * 320 * 4..], &base.rgba[100 * 320 * 4..]);
        assert!(
            base.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [20, 20, 20, 255])
        );
    }

    #[test]
    fn a_grouped_keyframe_shows_every_mark_drawn_on_its_screen() {
        let base = solid(320, 200, [20, 20, 20, 255]);
        // Three strokes across the lower half, drawn long before the keyframe.
        let stroke = |y: i32| Stroke {
            t0: 100,
            t1: 300,
            fw: 320,
            fh: 200,
            on: None,
            pin: None,
            laser: false,
            pts: vec![1500, y, 0, 5000, y, 100, 8500, y, 200],
        };
        let strokes = [stroke(6000), stroke(7500), stroke(9000)];
        let mark = |id: &str, stroke: usize, frame: &str| Mark {
            id: id.into(),
            strokes: vec![stroke],
            t0: 100,
            t1: 300,
            box_norm: [0.15, 0.6, 0.85, 0.9],
            shape: Shape::Underline,
            from: None,
            to: None,
            pin: None,
            on: None,
            description: String::new(),
            frame: Some(frame.into()),
        };
        let mut keyframe = key(1);
        keyframe.mark_id = Some("m1".into());
        let marks = [
            mark("m1", 0, &keyframe.file),
            mark("m2", 1, &keyframe.file),
            mark("m3", 2, "frames/2.png"),
        ];
        let result = render_annotated_keyframe(&base, &keyframe, &strokes, &marks, &[]);
        let red_rows = |rows: std::ops::Range<usize>| {
            rows.filter(|y| {
                result.rgba[y * 320 * 4..(y + 1) * 320 * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[0] == 255 && p[1] < 80)
            })
            .count()
        };
        assert!(red_rows(115..125) > 0 && red_rows(145..155) > 0);
        assert_eq!(red_rows(175..185), 0, "another keyframe's mark");

        // Shared marks now have circled badges, in the summary's drawing order.
        assert_eq!(result.mark_badges.len(), 2);
        let foreign = result.rgba[60 * 320 * 4..]
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[..3] != [20, 20, 20] && !(p[0] > p[1] && p[0] > p[2]))
            .count();
        assert!(foreign > 100, "high-contrast badges beside the ink");
        // Tests run with experiments off, so also check the images never depend on agentContext.
        assert!(!include_str!("render.rs").contains(concat!("handoff::", "AGENT_CONTEXT")));
    }

    /// The box of pixels in `frame` that differ from `base`, as `[x0, y0, x1, y1]` inclusive.
    fn changed_box(frame: &RgbaFrame, base: &RgbaFrame) -> Option<[usize; 4]> {
        let w = frame.width as usize;
        let mut found: Option<[usize; 4]> = None;
        for (i, (a, b)) in frame
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(base.rgba.as_chunks::<4>().0.iter())
            .enumerate()
        {
            if a != b {
                let (x, y) = (i % w, i / w);
                let r = found.get_or_insert([x, y, x, y]);
                *r = [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)];
            }
        }
        found
    }

    #[test]
    fn a_keyframe_is_labelled_by_its_number_alone_in_a_small_white_chip() {
        let base = solid(1280, 800, [120, 130, 140, 255]);
        let mut frame = base.clone();
        stamp_keyframe_badge_in_place(&mut frame, &key(7));
        let [x0, y0, x1, y1] = changed_box(&frame, &base).expect("no chip");
        // k = 800 / 480: the chip sits 5k from the corner (its ring just outside) and is square
        // for one digit: no `#`, no time beside it.
        let k = 800.0 / 480.0;
        assert!((x0 as f32 - 3.6 * k).abs() <= 1.5 && (y0 as f32 - 3.6 * k).abs() <= 1.5);
        let (w, h) = ((x1 - x0 + 1) as f32, (y1 - y0 + 1) as f32);
        assert!((h - 26.8 * k).abs() <= 2.0, "{w}x{h}");
        assert!(
            (w - h).abs() <= 1.0,
            "a one-digit chip should be square, got {w}x{h}"
        );
        let at = |x: usize, y: usize| &frame.rgba[(y * 1280 + x) * 4..][..4];
        // A white fill with dark digit strokes inside it, and a dark ring around it.
        let inner: Vec<_> = (y0 + 4..y1 - 3)
            .flat_map(|y| (x0 + 4..x1 - 3).map(move |x| (x, y)))
            .map(|(x, y)| at(x, y)[0])
            .collect();
        assert!(inner.iter().filter(|&&v| v > 240).count() > inner.len() / 2);
        assert!(inner.iter().filter(|&&v| v < 40).count() > 20, "no digit");
        assert!(at(x0 + 1, (y0 + y1) / 2)[0] < 40, "no ring");

        // Two digits widen it but keep it small.
        let mut wide = base.clone();
        stamp_keyframe_badge_in_place(&mut wide, &key(12));
        let [a0, _, a1, _] = changed_box(&wide, &base).unwrap();
        let w12 = (a1 - a0 + 1) as f32;
        assert!(w12 > w && w12 < 2.0 * h, "{w12}");
    }

    #[test]
    fn the_chip_moves_to_the_top_right_when_ink_or_the_cursor_is_top_left() {
        let base = solid(1280, 800, [120, 130, 140, 255]);
        let mut inked = base.clone();
        inked.badge_top_right = true;
        stamp_keyframe_badge_in_place(&mut inked, &key(3));
        let mut pointed = base.clone();
        let mut keyframe = key(3);
        keyframe.cursor = Some([0.1, 0.05]);
        stamp_keyframe_badge_in_place(&mut pointed, &keyframe);
        for frame in [&inked, &pointed] {
            let [x0, y0, x1, _] = changed_box(frame, &base).unwrap();
            let k = 800.0 / 480.0;
            assert!(x0 > 1200, "chip at x {x0}");
            assert!((1279.0 - x1 as f32 - 3.6 * k).abs() <= 1.5);
            assert!((y0 as f32 - 3.6 * k).abs() <= 1.5);
        }
    }

    #[test]
    fn contact_sheet_chips_are_one_readable_size_in_every_tile() {
        // Twelve tiles of mixed shapes: every chip is about 24 px whatever the tile's size.
        let dims = [(1280, 800), (736, 1600), (930, 975), (1054, 327)];
        let frames: Vec<_> = (1..=12)
            .map(|i| {
                let (w, h) = dims[i % dims.len()];
                let mut frame = solid(w, h, [120, 130, 140, 255]);
                frame.badge_top_right = i % 3 == 0;
                (key(i), frame)
            })
            .collect();
        let sheet = render_contact_sheet_for_duration(8000, &frames);
        // Chip pixels are the near-white fill; group them by tile through the gray around them.
        let w = sheet.width as usize;
        let white: Vec<(usize, usize)> = sheet
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, p)| p[0] > 240 && p[1] > 240 && p[2] > 240)
            .map(|(i, _)| (i % w, i / w))
            .collect();
        let mut chips: Vec<[usize; 4]> = Vec::new();
        for (x, y) in white {
            match chips
                .iter_mut()
                .find(|c| x + 4 >= c[0] && x <= c[2] + 4 && y + 4 >= c[1] && y <= c[3] + 4)
            {
                Some(c) => *c = [c[0].min(x), c[1].min(y), c[2].max(x), c[3].max(y)],
                None => chips.push([x, y, x, y]),
            }
        }
        assert_eq!(chips.len(), 12, "{chips:?}");
        for c in chips {
            // The white fill is the chip less its ring: 21.6 px, so about 24 px with the ring.
            let h = c[3] - c[1] + 1;
            assert!((20..=23).contains(&h), "chip fill {h} px tall: {c:?}");
        }
    }

    #[test]
    fn contact_sheets_lay_out_up_to_twelve_frames() {
        for count in [1, 2, 3, 4, 7, 9, 12] {
            for size in [(1280, 800), (736, 1600), (930, 975)] {
                let frames: Vec<_> = (1..=count)
                    .map(|i| {
                        (
                            key(i),
                            solid(size.0, size.1, [40 + i as u8 * 10, 60, 80, 255]),
                        )
                    })
                    .collect();
                let sheet = render_contact_sheet_for_duration(8000, &frames);
                assert!(
                    sheet.width <= SHEET_MAX_EDGE as u32 && sheet.height <= SHEET_MAX_EDGE as u32,
                    "Sheet {}x{} exceeded max edge for count={count} size={size:?}",
                    sheet.width,
                    sheet.height
                );
                assert!(
                    (sheet.width as f32 * sheet.height as f32) <= SHEET_MAX_PIXELS * 1.03,
                    "Sheet {}x{} exceeded pixel budget for count={count} size={size:?}",
                    sheet.width,
                    sheet.height
                );
                let mut centroids = Vec::with_capacity(count);
                for i in 1..=count {
                    let color = [40 + i as u8 * 10, 60, 80, 255];
                    let mut sum_x = 0usize;
                    let mut sum_y = 0usize;
                    let mut n_px = 0usize;
                    for (idx, p) in sheet.rgba.as_chunks::<4>().0.iter().enumerate() {
                        if *p == color {
                            sum_x += idx % sheet.width as usize;
                            sum_y += idx / sheet.width as usize;
                            n_px += 1;
                        }
                    }
                    assert!(n_px > 500, "Missing card {i} of {count}");
                    centroids.push((sum_x as f32 / n_px as f32, sum_y as f32 / n_px as f32));
                }
                // Reading order: every frame is either to the right on the same row, or on a lower row.
                for pair in centroids.windows(2) {
                    let (x0, y0) = pair[0];
                    let (x1, y1) = pair[1];
                    let same_row = (y1 - y0).abs() < 20.0;
                    assert!(
                        (same_row && x1 > x0) || (!same_row && y1 > y0),
                        "Reading order violated for count={count} size={size:?}: {centroids:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn contact_sheets_pack_mixed_aspects_and_fill_width_without_letterboxing() {
        // Mixed aspect ratios like an auto-cropped screen capture: wide strip, landscape, square, tall portrait.
        let dims = [
            (1054, 327),
            (1183, 837),
            (1183, 837),
            (685, 648),
            (694, 1416),
            (898, 1416),
            (898, 1416),
        ];
        let frames: Vec<_> = dims
            .iter()
            .enumerate()
            .map(|(idx, &(w, h))| {
                let i = idx + 1;
                (key(i), solid(w, h, [50 + i as u8 * 15, 90, 130, 255]))
            })
            .collect();
        let sheet = render_contact_sheet_for_duration(8000, &frames);
        let w = sheet.width as usize;
        let h = sheet.height as usize;
        let pad = SHEET_PAD as usize;
        assert_eq!(sheet.rgba.len(), w * h * 4);
        assert!(sheet.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));

        // Every non-gutter scanline inside [pad..h-pad] must start with a frame pixel at x=pad
        // and end with a frame pixel at x=w-pad-1 (every row fills the inner width completely).
        let is_card = |p: &[u8]| p != SHEET_BG;
        let mut content_rows = 0usize;
        for y in pad..h - pad {
            let left = &sheet.rgba[(y * w + pad) * 4..(y * w + pad + 1) * 4];
            let right = &sheet.rgba[(y * w + w - pad - 1) * 4..(y * w + w - pad) * 4];
            if is_card(left) || is_card(right) {
                assert!(
                    is_card(left) && is_card(right),
                    "Row y={y} did not fill full inner width"
                );
                content_rows += 1;
                // Count non-gutter pixels in this scanline: only thin horizontal gutters may be SHEET_BG.
                let bg_px = (pad..w - pad)
                    .filter(|&x| !is_card(&sheet.rgba[(y * w + x) * 4..(y * w + x + 1) * 4]))
                    .count();
                assert!(
                    bg_px <= 5 * SHEET_GAP as usize,
                    "Unexpected blank space ({bg_px} px) on scanline y={y}"
                );
            }
        }
        assert!(content_rows > h * 4 / 5, "Too many empty scanlines");
    }

    #[test]
    fn contact_sheet_balances_per_frame_area_across_wide_and_tall_crops() {
        // Aspect mix from 17e3c-9: 5 landscape/square crops followed by 3 tall portrait crops.
        let dims = [
            (685, 648),
            (1183, 837),
            (1183, 837),
            (694, 726),
            (1183, 1095),
            (694, 1416),
            (898, 1416),
            (898, 1416),
        ];
        let aspects: Vec<f32> = dims.iter().map(|&(w, h)| w as f32 / h as f32).collect();
        let rows = plan_contact_sheet_rows(&aspects);
        let mut areas: Vec<f32> = rows
            .iter()
            .flat_map(|row| {
                let a_row: f32 = aspects[row.clone()].iter().sum();
                aspects[row.clone()]
                    .iter()
                    .map(move |&a_i| a_i / (a_row * a_row))
            })
            .collect();
        areas.sort_by(f32::total_cmp);
        let n = areas.len();
        let median = 0.5 * (areas[(n - 1) / 2] + areas[n / 2]);
        let min_ratio = areas[0] / median;
        assert!(
            min_ratio >= 0.55,
            "Tall crops were crushed relative to median frame area: min/median = {min_ratio:.2} (rows={rows:?})"
        );
    }

    #[test]
    fn portrait_frames_scale_without_smearing_lower_rows() {
        // Rows past the frame's width once blended with row `width - 1`.
        let mut frame = solid(100, 400, [200, 0, 0, 255]);
        frame.rgba_mut()[200 * 100 * 4..]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|p| p.copy_from_slice(&[0, 0, 200, 255]));
        let mut sheet = solid(100, 400, [0, 0, 0, 255]);
        blit_scaled(&mut sheet, &frame, [0.0, 0.0, 100.0, 400.0], 0.0);
        let at = |x: usize, y: usize| &sheet.rgba[(y * 100 + x) * 4..][..4];
        assert_eq!(at(50, 150), [200, 0, 0, 255]);
        assert_eq!(at(50, 300), [0, 0, 200, 255]);
        assert_eq!(at(50, 399), [0, 0, 200, 255]);
    }

    #[test]
    fn unicode_wrapping_and_empty_sheet_are_safe() {
        let lines = wrap_text(
            "✎ · – “hello” 🦀 漢字 longwordwithoutspaces",
            16.0,
            80.0,
            false,
        );
        assert!(lines.len() > 2);
        assert!(lines.iter().all(|s| text_width(s, 16.0, false) <= 81.0));
        let sheet = render_contact_sheet_for_duration(8000, &[]);
        assert!(sheet.width > 0 && sheet.height > 0);
    }

    #[test]
    fn encode_stamped_keyframe_png_matches_in_place_and_keeps_shared_buffer_clean() {
        for (w, h, index, dodge) in [
            (320, 240, 1, false),
            (640, 480, 12, true),
            (200, 160, 7, false),
        ] {
            let pixels: Vec<u8> = (0..(w * h * 4) as usize)
                .map(|i| ((i * 29 + 13) % 251) as u8)
                .collect();
            let mut cached = RgbaFrame::new(1_000, w, h, pixels.clone());
            cached.badge_top_right = dodge;
            let shared = cached.clone();
            assert!(std::sync::Arc::ptr_eq(&cached.rgba, &shared.rgba));
            assert_eq!(std::sync::Arc::strong_count(&cached.rgba), 2);

            let kf = Keyframe {
                index,
                t: 1_000,
                reason: KeyframeReason::Click,
                file: format!("frames/frame-{index:02}.png"),
                event: "tap".into(),
                said: None,
                mark_id: None,
                cursor: None,
            };
            let cached_ptr = std::sync::Arc::as_ptr(&cached.rgba);
            let streamed = encode_stamped_keyframe_png(shared, &kf).unwrap();
            let streamed_again = encode_stamped_keyframe_png(cached.clone(), &kf).unwrap();
            assert_eq!(
                streamed, streamed_again,
                "streamed PNG must be deterministic"
            );
            assert_eq!(std::sync::Arc::as_ptr(&cached.rgba), cached_ptr);
            assert_eq!(std::sync::Arc::strong_count(&cached.rgba), 1);
            assert_eq!(cached.rgba.as_slice(), pixels.as_slice());

            let mut reference = RgbaFrame::new(1_000, w, h, pixels.clone());
            reference.badge_top_right = dodge;
            let mut pair = vec![(kf.clone(), reference)];
            stamp_keyframe_badges(&mut pair);
            let expected = encode_png(&pair[0].1).unwrap();
            let decoded_streamed = decode_png(std::io::Cursor::new(&streamed)).unwrap();
            let decoded_expected = decode_png(std::io::Cursor::new(&expected)).unwrap();
            assert_eq!(
                (decoded_streamed.width, decoded_streamed.height),
                (decoded_expected.width, decoded_expected.height)
            );
            assert_eq!(
                decoded_streamed.rgba.as_slice(),
                decoded_expected.rgba.as_slice(),
                "size={w}x{h} index={index} dodge={dodge}"
            );

            // Uniquely owned frames take the in-place path and match encode_png byte-for-byte.
            let mut unique = RgbaFrame::new(1_000, w, h, pixels);
            unique.badge_top_right = dodge;
            assert_eq!(encode_stamped_keyframe_png(unique, &kf).unwrap(), expected);
        }
    }
}
