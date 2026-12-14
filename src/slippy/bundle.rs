use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use scrawl_capture::model::{ScrawlBundle, Stroke, WordTiming};

use crate::capture_host::context_probe::{
    CTX_PAGE_TITLE, CTX_PAGE_URL, CTX_SITE_REV, CTX_TARGET_SELECTOR, CTX_TARGET_SUMMARY,
};

use super::client::{Attachment, Error, MAX_TEXT_UTF16};
use super::thread_match::ThreadContextKey;

#[cfg_attr(
    not(test),
    allow(dead_code, reason = "reserved for Slippy visual capture")
)]
pub(crate) const VISUAL_WEBP_NAMES: [&str; 4] = ["01.webp", "02.webp", "03.webp", "04.webp"];
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "reserved for Slippy visual capture")
)]
pub(crate) const VISUAL_PNG_NAMES: [&str; 4] = ["01.png", "02.png", "03.png", "04.png"];

pub(super) struct BundlePayload {
    pub text: String,
    pub attachment: Attachment,
    pub thread_key: Option<ThreadContextKey>,
    pub encode_ms: f64,
}

pub(super) fn read(path: &Path) -> Result<BundlePayload, Error> {
    let manifest = scrawl_capture::bundle::read_manifest(path).map_err(|_| Error::Image)?;
    let base = format_body(&manifest);
    let marks = format_strokes_block(&manifest.strokes, &manifest.transcript.words);
    let context = format_context_block(&manifest.context);
    let text = fit_text_limit(&base, marks.as_deref(), context.as_deref());
    let thread_key = ThreadContextKey::from_page(
        manifest.context.get(CTX_PAGE_URL).map(String::as_str),
        manifest
            .context
            .get(CTX_TARGET_SELECTOR)
            .map(String::as_str),
        manifest.context.get(CTX_TARGET_SUMMARY).map(String::as_str),
    );
    let first = manifest.keyframes.first().map(|frame| frame.file.as_str());
    let multi_stroke_single_frame =
        manifest.keyframes.len() == 1 && manifest.strokes.iter().filter(|s| !s.laser).count() >= 2;
    let candidates = if multi_stroke_single_frame {
        [first, Some(manifest.contact_sheet.as_str())]
    } else {
        [Some(manifest.contact_sheet.as_str()), first]
    };
    let crop = manifest
        .autocrop
        .as_ref()
        .and_then(|info| info.crops.first())
        .map(|c| c.rect(&manifest.target.frame));
    let encode_started = std::time::Instant::now();
    let attachment = candidates
        .into_iter()
        .flatten()
        .filter(|name| {
            let name = name.to_ascii_lowercase();
            name.ends_with(".png") || name.ends_with(".webp")
        })
        .find_map(|name| {
            let file = File::open(path.join(name)).ok()?;
            let mut bytes = Vec::new();
            let max = 128 * 1024 * 1024;
            file.take(max + 1).read_to_end(&mut bytes).ok()?;
            if bytes.len() as u64 > max {
                return None;
            }
            let is_webp = name.to_ascii_lowercase().ends_with(".webp");
            let needs_pins = multi_stroke_single_frame && first == Some(name);
            let bytes = if is_webp && !needs_pins {
                match super::image::attachment_webp(super::image::Kind::Annotation, bytes) {
                    Ok(att) => return Some(att),
                    Err(raw) => raw,
                }
            } else {
                bytes
            };
            let bytes = if is_webp {
                scrawl_capture::contact_sheet::as_png(&bytes).ok()?
            } else {
                bytes
            };
            let upload_bytes = if needs_pins {
                stamp_numbered_pins(&bytes, &manifest.strokes, crop).unwrap_or(bytes)
            } else {
                bytes
            };
            super::image::attachment(super::image::Kind::Annotation, &upload_bytes).ok()
        })
        .ok_or(Error::Image)?;
    let encode_ms = super::telemetry::duration_ms(encode_started.elapsed());
    Ok(BundlePayload {
        text,
        attachment,
        thread_key,
        encode_ms,
    })
}

fn stamp_numbered_pins(
    bytes: &[u8],
    strokes: &[Stroke],
    crop: Option<[f32; 4]>,
) -> Option<Vec<u8>> {
    let mut frame = scrawl_capture::render::decode_png(std::io::Cursor::new(bytes)).ok()?;
    scrawl_capture::render::stamp_stroke_pins(&mut frame, strokes, crop);
    scrawl_capture::render::encode_png(&frame).ok()
}

/// Formats the same rich summary that Hex Paste writes (header, note, per-keyframe
/// timeline, marks/pins, clicks, scene changes), stripping only local filesystem paths
/// that remote Slippy cannot open.
pub(super) fn format_body(manifest: &ScrawlBundle) -> String {
    let has_rich_paste_info = !manifest.keyframes.is_empty()
        || manifest
            .note
            .as_deref()
            .is_some_and(|n| !n.trim().is_empty())
        || !manifest.events.is_empty()
        || !manifest.marks.is_empty();
    if !has_rich_paste_info {
        let words = manifest.transcript.text.trim();
        return if words.is_empty() {
            "Annotation".to_owned()
        } else {
            words.to_owned()
        };
    }

    let mut clean = manifest.clone();
    clean.context.retain(|k, _| !k.starts_with("slippy."));
    let raw = scrawl_capture::sketch::summary_markdown(&clean, Path::new("."));
    let mut out = Vec::new();
    for line in raw.lines() {
        if line.starts_with("Open ") && line.contains("in that folder before changing anything") {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
            && let Some(stripped) = inner.strip_suffix(" · .")
        {
            out.push(format!("[{stripped}]"));
            continue;
        }
        if line.starts_with("Cropped to: ")
            && let Some((head, _)) = line.split_once(" (full frames in ")
        {
            out.push(head.to_owned());
            continue;
        }
        out.push(line.to_owned());
    }
    let body = out.join("\n").trim().to_owned();
    if body.is_empty() {
        let words = manifest.transcript.text.trim();
        if words.is_empty() {
            "Annotation".to_owned()
        } else {
            words.to_owned()
        }
    } else {
        body
    }
}

pub(super) fn format_context_block(context: &BTreeMap<String, String>) -> Option<String> {
    let page = context
        .get(CTX_PAGE_URL)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let title = context
        .get(CTX_PAGE_TITLE)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let rev = context
        .get(CTX_SITE_REV)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    let selector = context
        .get(CTX_TARGET_SELECTOR)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let summary = context
        .get(CTX_TARGET_SUMMARY)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    let mut lines = Vec::new();
    if let Some(url) = page {
        match rev {
            Some(rev) => lines.push(format!("Page: {url} (v{rev})")),
            None => lines.push(format!("Page: {url}")),
        }
    }
    if let Some(title) = title {
        lines.push(format!("Title: {title}"));
    }
    match (selector, summary) {
        (Some(sel), Some(sum)) => lines.push(format!("Target: {sel} ({sum})")),
        (Some(sel), None) => lines.push(format!("Target: {sel}")),
        (None, Some(sum)) => lines.push(format!("Target: {sum}")),
        (None, None) => {}
    }
    if lines.is_empty() {
        None
    } else {
        Some(format!("Context:\n{}", lines.join("\n")))
    }
}

fn format_mmss(ms: u64) -> String {
    let secs = (ms + 500) / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

pub(super) fn format_strokes_block(strokes: &[Stroke], words: &[WordTiming]) -> Option<String> {
    let active: Vec<&Stroke> = strokes.iter().filter(|s| !s.laser).collect();
    if active.len() < 2 {
        return None;
    }
    let mut boundaries = Vec::with_capacity(active.len().saturating_sub(1));
    for pair in active.windows(2) {
        let prev = pair[0];
        let curr = pair[1];
        let cut = if curr.t0 >= prev.t1 {
            prev.t1.midpoint(curr.t0)
        } else {
            prev.t0
                .midpoint(prev.t1)
                .midpoint(curr.t0.midpoint(curr.t1))
        };
        boundaries.push(cut);
    }
    let mut lines = Vec::with_capacity(active.len() + 1);
    lines.push("Marks (numbered in drawing order on the image):".to_owned());
    for (idx, stroke) in active.iter().enumerate() {
        let lo = if idx == 0 { 0 } else { boundaries[idx - 1] };
        let hi = if idx + 1 == active.len() {
            u64::MAX
        } else {
            boundaries[idx]
        };
        let phrase: Vec<&str> = words
            .iter()
            .filter(|w| w.t0 >= lo && w.t0 < hi)
            .map(|w| w.text.trim())
            .filter(|t| !t.is_empty())
            .collect();
        let time = format!("{}–{}", format_mmss(stroke.t0), format_mmss(stroke.t1));
        if phrase.is_empty() {
            lines.push(format!("#{} ({time})", idx + 1));
        } else {
            lines.push(format!("#{} ({time}): \"{}\"", idx + 1, phrase.join(" ")));
        }
    }
    Some(lines.join("\n"))
}

/// Joins the annotation body, optional marks block, and optional context block
/// while capping total length at [`MAX_TEXT_UTF16`] UTF-16 code units so long
/// annotations are never rejected by Slippy's request-length limit.
pub(super) fn fit_text_limit(body: &str, marks: Option<&str>, context: Option<&str>) -> String {
    let mut sections = vec![body];
    if let Some(marks) = marks {
        sections.push(marks);
    }
    if let Some(context) = context {
        sections.push(context);
    }
    let full = sections.join("\n\n");
    if full.encode_utf16().count() <= MAX_TEXT_UTF16 {
        return full;
    }
    let tail = context.map(|block| format!("\n\n{block}"));
    let tail_len = tail.as_deref().map_or(0, utf16_len);
    let head = match marks {
        Some(marks) => format!("{body}\n\n{marks}"),
        None => body.to_owned(),
    };
    if let Some(tail) = tail
        && tail_len + 16 < MAX_TEXT_UTF16
    {
        let budget = MAX_TEXT_UTF16 - tail_len;
        let truncated = truncate_utf16(&head, budget);
        return format!("{truncated}{tail}");
    }
    truncate_utf16(&full, MAX_TEXT_UTF16)
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn truncate_utf16(s: &str, max_units: usize) -> String {
    if utf16_len(s) <= max_units {
        return s.to_owned();
    }
    let ellipsis = "…";
    let target = max_units.saturating_sub(utf16_len(ellipsis));
    let mut units = 0;
    let mut end = 0;
    for (idx, ch) in s.char_indices() {
        let ch_units = ch.len_utf16();
        if units + ch_units > target {
            break;
        }
        units += ch_units;
        end = idx + ch.len_utf8();
    }
    let prefix = s[..end].trim_end();
    if prefix.is_empty() {
        s[..end].to_owned()
    } else {
        format!("{prefix}{ellipsis}")
    }
}
