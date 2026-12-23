//! Interactive message body (clickable links + text selection) and hover copy
//! footer for the Slippy HUD.

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use rune::{
    Color, Cursor, El, Link, LinkPaint, LiveRegion, PointerButton, Span, Tx, col, el, icon, row,
    text,
};
use rune_theme_opencode::icons::CHECK_SMALL;
use url::Url;

use super::hud::SlippyHud;
use super::hud_tasks_view::slate_accent;
use super::hud_view::HudState;
use crate::desktop::i18n::tr;
use crate::rune_ui::controls::Paint;
use crate::rune_ui::list_detail as ld;
use crate::slippy::{AttachmentMeta, Role};

pub(super) const COPY_CONFIRM_DURATION: Duration = Duration::from_millis(1600);
const COPY_ROW_H: f32 = 18.0;
const COPY_ICON_SIZE: f32 = 12.0;
const CHECK_ICON_SIZE: f32 = 12.0;
/// Matches Rune's `open_url` length cap so accepted links always open.
const MAX_URL_LEN: usize = 8192;

impl SlippyHud {
    pub(super) fn copy_message(&mut self, ts: String, text: String, tx: &mut Tx) {
        tx.copy(text);
        self.copied_message = Some((ts, Instant::now() + COPY_CONFIRM_DURATION));
        tx.wake_after(COPY_CONFIRM_DURATION);
    }

    pub(super) fn is_copied(&self, ts: &str) -> bool {
        self.copied_message
            .as_ref()
            .is_some_and(|(copied_ts, _)| copied_ts == ts)
    }

    pub(super) fn expire_copied(&mut self, tx: &mut Tx) -> bool {
        self.expire_copied_at(Instant::now(), tx)
    }

    pub(super) fn expire_copied_at(&mut self, now: Instant, tx: &mut Tx) -> bool {
        if let Some((_, deadline)) = &self.copied_message {
            let left = deadline.saturating_duration_since(now);
            if left.is_zero() {
                self.copied_message = None;
                return true;
            }
            tx.wake_after(left);
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParsedLink {
    /// UTF-8 byte range inside `ParsedMessage::text`.
    pub(super) range: Range<usize>,
    /// Validated `http://`, `https://`, or `mailto:` destination accepted by Rune.
    pub(super) url: String,
    /// True when the displayed label differs from `url`.
    pub(super) aliased: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParsedMessage {
    pub(super) text: String,
    pub(super) links: Vec<ParsedLink>,
}

/// Precomputed single-pass bracket/paren matches so malformed inputs with
/// thousands of unmatched `[` or `(` never cause quadratic scanning.
struct DelimiterMap {
    brackets: HashMap<usize, usize>,
    parens: HashMap<usize, usize>,
}

impl DelimiterMap {
    fn build(raw: &str) -> Option<Self> {
        let bytes = raw.as_bytes();
        if !bytes.contains(&b'[') {
            return None;
        }
        let mut brackets = HashMap::new();
        let mut parens = HashMap::new();
        let mut bracket_stack = Vec::new();
        let mut paren_stack = Vec::new();
        for (idx, &b) in bytes.iter().enumerate() {
            match b {
                b'\n' => {
                    bracket_stack.clear();
                    paren_stack.clear();
                }
                b'[' => bracket_stack.push(idx),
                b']' => {
                    if let Some(open) = bracket_stack.pop() {
                        brackets.insert(open, idx);
                    }
                }
                b'(' => paren_stack.push(idx),
                b')' => {
                    if let Some(open) = paren_stack.pop() {
                        parens.insert(open, idx);
                    }
                }
                b' ' | b'\t' | b'\r' => {
                    // Markdown link URLs cannot contain whitespace.
                    paren_stack.clear();
                }
                _ => {}
            }
        }
        Some(Self { brackets, parens })
    }
}

/// Parses clickable `http://`, `https://`, and `mailto:` links out of raw
/// Slippy message copy in linear time, supporting Markdown `[label](url)`,
/// Slack mrkdwn `<url|label>` / `<url>`, and bare URLs. Invalid or
/// non-allowlisted destinations remain plain literal text.
pub(super) fn parse_message_links(raw: &str) -> ParsedMessage {
    let delims = DelimiterMap::build(raw);
    let mut out = String::with_capacity(raw.len());
    let mut links = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some(map) = delims.as_ref()
            && let Some((label, url, next_i)) = parse_markdown_link(raw, i, map)
        {
            push_link(&mut out, &mut links, label, url);
            i = next_i;
            continue;
        }
        if bytes[i] == b'<'
            && let Some((label, url, next_i)) = parse_angle_link(raw, i)
        {
            push_link(&mut out, &mut links, &label, url);
            i = next_i;
            continue;
        }
        if let Some((display, url, next_i)) = parse_bare_url(raw, i) {
            push_link(&mut out, &mut links, display, url);
            i = next_i;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    ParsedMessage { text: out, links }
}

fn push_link(out: &mut String, links: &mut Vec<ParsedLink>, label: &str, url: String) {
    let start = out.len();
    out.push_str(label);
    let end = out.len();
    if end > start {
        let aliased = label != url;
        links.push(ParsedLink {
            range: start..end,
            url,
            aliased,
        });
    }
}

fn has_bad_percent(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

/// Validates and normalizes `candidate` against the exact rules enforced by
/// `Tx::open_url_redacted`, so no parsed link can silently fail on click.
fn validated_url(candidate: &str) -> Option<String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_URL_LEN
        || trimmed.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '\\' | '"' | '<' | '>' | '`' | '^' | '{' | '|' | '}')
        })
        || has_bad_percent(trimmed.as_bytes())
    {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let normalized = match parsed.scheme() {
        "http" | "https" => {
            if !parsed.has_host() {
                return None;
            }
            // Percent-encode bare `[` / `]` in path/query/fragment (e.g. `?filter[]=a`)
            // while keeping IPv6 authority brackets intact.
            let (scheme, rest) = trimmed.split_once(':')?;
            let after = rest.strip_prefix("//")?;
            let tail_start = after.find(['/', '?', '#']).unwrap_or(after.len());
            let (authority, tail) = after.split_at(tail_start);
            if tail.contains(['[', ']']) {
                let encoded_tail = tail.replace('[', "%5B").replace(']', "%5D");
                format!(
                    "{}://{}{}",
                    scheme.to_ascii_lowercase(),
                    authority,
                    encoded_tail
                )
            } else {
                format!("{}:{}", scheme.to_ascii_lowercase(), rest)
            }
        }
        "mailto" => {
            let (_, rest) = trimmed.split_once(':')?;
            if rest.is_empty()
                || rest.starts_with("//")
                || !rest.contains('@')
                || rest.contains(['[', ']'])
            {
                return None;
            }
            format!("mailto:{rest}")
        }
        _ => return None,
    };
    if normalized.len() > MAX_URL_LEN || has_bad_percent(normalized.as_bytes()) {
        return None;
    }
    // Cross-check with Rune's public URL opener validation so accepted links never fail on open.
    Tx::default()
        .open_url_redacted(&normalized)
        .ok()
        .map(|()| normalized)
}

fn parse_markdown_link<'a>(
    raw: &'a str,
    start: usize,
    delims: &DelimiterMap,
) -> Option<(&'a str, String, usize)> {
    let close_bracket = *delims.brackets.get(&start)?;
    let label = &raw[start + 1..close_bracket];
    if label.trim().is_empty() {
        return None;
    }
    let open_paren = close_bracket + 1;
    if raw.as_bytes().get(open_paren) != Some(&b'(') {
        return None;
    }
    let close_paren = *delims.parens.get(&open_paren)?;
    let raw_url = &raw[open_paren + 1..close_paren];
    let url = validated_url(raw_url)?;
    Some((label, url, close_paren + 1))
}

fn decode_slack_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if let Some(after) = tail.strip_prefix("&amp;") {
            out.push('&');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("&lt;") {
            out.push('<');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("&gt;") {
            out.push('>');
            rest = after;
        } else {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

fn parse_angle_link(raw: &str, start: usize) -> Option<(String, String, usize)> {
    let rest = &raw[start + 1..];
    // Stop at the first `>`, `<`, or `\n` so every byte is scanned at most once.
    let close = rest
        .bytes()
        .position(|b| matches!(b, b'>' | b'<' | b'\n'))?;
    if rest.as_bytes()[close] != b'>' {
        return None;
    }
    let inner = &rest[..close];
    let (raw_url, raw_label) = match inner.split_once('|') {
        Some((u, l)) if !l.trim().is_empty() => (u, l),
        Some((u, _)) => (u, u),
        None => (inner, inner),
    };
    let unescaped_url = decode_slack_entities(raw_url);
    let url = validated_url(&unescaped_url)?;
    let label = decode_slack_entities(raw_label);
    Some((label, url, start + 1 + close + 1))
}

fn has_scheme_at(raw: &str, index: usize) -> bool {
    let tail = &raw[index..];
    let matched = tail
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || tail
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || tail
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("mailto:"));
    if !matched {
        return false;
    }
    // Avoid matching mid-word like `foohttps://...`.
    if let Some(prev) = raw[..index].chars().next_back()
        && (prev.is_alphanumeric() || prev == '_' || prev == '-')
    {
        return false;
    }
    true
}

fn parse_bare_url(raw: &str, start: usize) -> Option<(&str, String, usize)> {
    if !has_scheme_at(raw, start) {
        return None;
    }
    let rest = &raw[start..];
    let mut end = rest.len();
    for (offset, ch) in rest.char_indices() {
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '`') {
            end = offset;
            break;
        }
    }
    let mut candidate = &rest[..end];
    let mut open_paren = 0usize;
    let mut close_paren = 0usize;
    let mut open_bracket = 0usize;
    let mut close_bracket = 0usize;
    let mut open_brace = 0usize;
    let mut close_brace = 0usize;
    for ch in candidate.chars() {
        match ch {
            '(' => open_paren += 1,
            ')' => close_paren += 1,
            '[' => open_bracket += 1,
            ']' => close_bracket += 1,
            '{' => open_brace += 1,
            '}' => close_brace += 1,
            _ => {}
        }
    }
    while !candidate.is_empty() {
        let last = candidate.chars().next_back().unwrap();
        let trim = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' => true,
            ')' if close_paren > open_paren => {
                close_paren -= 1;
                true
            }
            ']' if close_bracket > open_bracket => {
                close_bracket -= 1;
                true
            }
            '}' if close_brace > open_brace => {
                close_brace -= 1;
                true
            }
            _ => false,
        };
        if !trim {
            break;
        }
        candidate = &candidate[..candidate.len() - last.len_utf8()];
    }
    let url = validated_url(candidate)?;
    Some((candidate, url, start + candidate.len()))
}

/// Renders a message body with highlight-to-copy selection and clickable links.
pub(super) fn message_body<S: 'static>(
    raw: &str,
    p: Paint,
    dark: bool,
    role: Role,
    text_color: Color,
    state: HudState<S>,
) -> El {
    let parsed = parse_message_links(raw);
    let selection_bg = match role {
        Role::User => p.k.c.text_contrast.alpha(0.28),
        Role::Assistant => p.k.selection(),
    };
    let mut el = text(&parsed.text)
        .key("body")
        .font(p.row_title())
        .color(text_color)
        .wrap_anywhere()
        .min_w(0.0)
        .selectable(true)
        .selection_color(selection_bg);

    if parsed.links.is_empty() {
        return el;
    }

    let (link_ink, rest_underline, hover_ink, pressed_ink) = match role {
        Role::User => (
            p.k.c.text_contrast,
            p.k.c.text_contrast.alpha(0.65),
            p.k.c.text_contrast,
            p.k.c.text_contrast.alpha(0.78),
        ),
        Role::Assistant => {
            let accent = slate_accent(p, dark);
            (accent, accent.alpha(0.50), accent, accent.alpha(0.75))
        }
    };

    let spans = parsed
        .links
        .iter()
        .map(|link| {
            Span::new(link.range.start, link.range.end)
                .color(link_ink)
                .underline(rest_underline)
        })
        .collect::<Vec<_>>();
    el = el.spans(spans);

    let hover_paint = LinkPaint::new().color(hover_ink).underline(hover_ink);
    let pressed_paint = LinkPaint::new().color(pressed_ink).underline(pressed_ink);
    let mut destinations = Vec::with_capacity(parsed.links.len());
    for (index, link) in parsed.links.into_iter().enumerate() {
        let mut spec = Link::new(link.range, format!("link-{index}"))
            .href(link.url.clone())
            .hover(hover_paint)
            .pressed(pressed_paint);
        if link.aliased {
            spec = spec.help(link.url.clone());
        }
        destinations.push(link.url);
        el = el.link(spec);
    }

    el.on_link(move |model: &mut S, id: &str, tx: &mut Tx| {
        if tx.button() == PointerButton::Secondary {
            return;
        }
        let _ = state(model);
        let Some(url) = id
            .strip_prefix("link-")
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|index| destinations.get(index))
        else {
            return;
        };
        if let Err(error) = tx.open_url_redacted(url) {
            tracing::warn!(%error, "could not open Slippy message link");
        }
    })
}

/// Hover-revealed copy button at the bottom of a message bubble, switching to
/// a green check + "Copied" confirmation while active.
pub(super) fn copy_footer<S: 'static>(
    p: Paint,
    dark: bool,
    role: Role,
    ts: &str,
    raw_text: &str,
    copied: bool,
    state: HudState<S>,
) -> El {
    let key = format!("copy-message-{ts}");
    let ts_owned = ts.to_owned();
    let text_owned = raw_text.to_owned();
    let hover_bg = p.text().alpha(if dark { 0.10 } else { 0.07 });

    let mut button = row()
        .key(key)
        .role("button")
        .label(if copied { tr("Copied") } else { tr("Copy") })
        .help(if copied { tr("Copied") } else { tr("Copy") })
        .h(COPY_ROW_H)
        .min_w(COPY_ROW_H)
        .center()
        .radius(p.k.radius.sm)
        .focusable(true)
        .keyboard_focus_only()
        .focus_ring(2.0, 0.0, p.k.c.border_focus)
        .cursor(Cursor::Pointer)
        .hover(hover_bg)
        .on_press(move |model: &mut S, tx: &mut Tx| {
            state(model).copy_message(ts_owned.clone(), text_owned.clone(), tx);
            tx.announce(tr("Copied"), LiveRegion::Polite);
        });

    button = if copied {
        button
            .px(4.0)
            .gap(4.0)
            .child(
                icon(&CHECK_SMALL, CHECK_ICON_SIZE)
                    .color(p.success())
                    .a11y_hidden(),
            )
            .child(
                text(tr("Copied"))
                    .font(p.meta())
                    .color(p.success())
                    .a11y_hidden(),
            )
    } else {
        button
            .w(COPY_ROW_H)
            .child(
                icon(ld::COPY_ICON, COPY_ICON_SIZE)
                    .color(p.muted())
                    .a11y_hidden(),
            )
            .group_opacity(0.0, 1.0)
    };

    let footer = row().w_full().h(COPY_ROW_H).mt(2.0).center_y();
    match role {
        Role::User => footer.justify_end().pr(4.0).child(button),
        Role::Assistant => footer.justify_start().pl(4.0).child(button),
    }
}

/// Wraps a message bubble and its bottom copy action in one hover group so the
/// pointer stays in the group when moving from the bubble onto the copy icon.
pub(super) fn message_group(role: Role, gap: f32, bubble: El, footer: Option<El>) -> El {
    let bubble_row = match role {
        Role::User => row().w_full().justify_end().child(bubble),
        Role::Assistant => row().w_full().justify_start().child(bubble),
    };
    col()
        .w_full()
        .mt(gap)
        .hover_group()
        .child(bubble_row)
        .children(footer)
}

pub(super) fn attachments_row(
    hud: &SlippyHud,
    p: Paint,
    dark: bool,
    task_ts: &str,
    role: Role,
    files: &[AttachmentMeta],
) -> El {
    let is_user = role == Role::User;
    let img_border = if dark {
        Color::WHITE.alpha(0.12)
    } else {
        Color::BLACK.alpha(0.08)
    };
    let placeholder_bg = if is_user {
        Color::WHITE.alpha(0.14)
    } else {
        p.text().alpha(0.07)
    };
    let chip_bg = if is_user {
        Color::WHITE.alpha(0.16)
    } else {
        p.text().alpha(if dark { 0.08 } else { 0.06 })
    };
    let chip_fg = if is_user {
        Color::WHITE.alpha(0.92)
    } else {
        p.muted()
    };

    row()
        .key("attachments")
        .gap(6.0)
        .wrap()
        .children(files.iter().map(|file| {
            let key = (task_ts.to_owned(), file.id.clone());
            let decoded = hud
                .decoded
                .get(&key)
                .filter(|image| image.is_ready() && image.error().is_none());
            if let Some(image) = decoded {
                el().key(&file.id)
                    .role("img")
                    .label(&file.name)
                    .size(super::pane::THUMB, super::pane::THUMB)
                    .clip_rounded(p.k.radius.xl)
                    .continuous_corners()
                    .border(p.hair, img_border)
                    .pixels_fit(image.pixels(), rune::SurfaceFit::Fill)
            } else if file.mime_type.starts_with("image/")
                && !matches!(hud.snapshot.thumbs.get(&key), Some(None))
            {
                el().key(&file.id)
                    .size(super::pane::THUMB, super::pane::THUMB)
                    .radius(p.k.radius.xl)
                    .continuous_corners()
                    .fill(placeholder_bg)
                    .a11y_hidden()
            } else {
                row()
                    .key(&file.id)
                    .px(8.0)
                    .py(4.0)
                    .radius(p.k.radius.md)
                    .continuous_corners()
                    .max_w(240.0)
                    .fill(chip_bg)
                    .child(text(&file.name).font(p.meta()).color(chip_fg).truncate())
            }
        }))
}

#[cfg(test)]
#[path = "hud_message_tests.rs"]
mod tests;
