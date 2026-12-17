//! Same-website / same-task thread continuation for Hex annotations sent to
//! Slippy. Remembers recent `task_ts` threads keyed by normalized site +
//! contextual target elements over a 30-minute sliding window, falling back to
//! a new thread whenever the site differs or the existing thread is closed.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::client::{Status, Task};

const CONTINUATION_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_RECENT: usize = 32;
const CRM_INTERNAL_SUFFIX: &str = ".internal.theslipstreamadvisors.com";
const LOCAL_DRAFT_PREFIX: &str = "/__site-preview/draft/";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ThreadContextKey {
    pub(super) site_key: String,
    pub(super) tokens: Vec<String>,
}

impl ThreadContextKey {
    pub(super) fn from_page(
        page_url: Option<&str>,
        target_selector: Option<&str>,
        target_summary: Option<&str>,
    ) -> Option<Self> {
        let site_key = normalize_site_key(page_url?)?;
        let mut tokens = Vec::new();
        if let Some(selector) = target_selector {
            collect_tokens(selector, &mut tokens);
        }
        if let Some(summary) = target_summary {
            collect_tokens(summary, &mut tokens);
        }
        tokens.sort();
        tokens.dedup();
        Some(Self { site_key, tokens })
    }
}

#[derive(Clone, Debug)]
struct Entry {
    ts: String,
    site_key: String,
    tokens: HashSet<String>,
    last_used: Instant,
}

#[derive(Default)]
pub(super) struct RecentThreads {
    entries: Vec<Entry>,
}

impl RecentThreads {
    pub(super) fn match_thread(
        &mut self,
        key: &ThreadContextKey,
        tasks: &HashMap<String, Task>,
        now: Instant,
    ) -> Option<String> {
        self.prune(now);
        let mut best: Option<(usize, Instant, &str)> = None;
        for entry in &self.entries {
            if entry.site_key != key.site_key {
                continue;
            }
            if tasks
                .get(&entry.ts)
                .is_some_and(|task| task.status == Status::Failed)
            {
                continue;
            }
            let overlap = key
                .tokens
                .iter()
                .filter(|token| entry.tokens.contains(token.as_str()))
                .count();
            let candidate = (overlap, entry.last_used, entry.ts.as_str());
            if best.is_none_or(|current| (candidate.0, candidate.1) > (current.0, current.1)) {
                best = Some(candidate);
            }
        }
        best.map(|(_, _, ts)| ts.to_owned())
    }

    pub(super) fn record(&mut self, key: &ThreadContextKey, ts: String, now: Instant) {
        self.prune(now);
        if let Some(existing) = self.entries.iter_mut().find(|entry| entry.ts == ts) {
            existing.site_key = key.site_key.clone();
            existing.tokens.extend(key.tokens.iter().cloned());
            existing.last_used = now;
            return;
        }
        self.entries.push(Entry {
            ts,
            site_key: key.site_key.clone(),
            tokens: key.tokens.iter().cloned().collect(),
            last_used: now,
        });
        if self.entries.len() > MAX_RECENT {
            self.entries.sort_by_key(|entry| entry.last_used);
            let excess = self.entries.len() - MAX_RECENT;
            self.entries.drain(0..excess);
        }
    }

    pub(super) fn remove(&mut self, ts: &str) {
        self.entries.retain(|entry| entry.ts != ts);
    }

    fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|entry| now.saturating_duration_since(entry.last_used) <= CONTINUATION_TTL);
    }
}

pub(super) fn normalize_site_key(raw: &str) -> Option<String> {
    normalize_site_key_for(raw, CRM_INTERNAL_SUFFIX)
}

fn normalize_site_key_for(raw: &str, crm_suffix: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))?;
    let (authority, rest) = match without_scheme.find(['/', '?', '#']) {
        Some(idx) => (&without_scheme[..idx], &without_scheme[idx..]),
        None => (without_scheme, ""),
    };
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let path = rest.split(['?', '#']).next().unwrap_or("/");
    if let Some(slug) = host.strip_suffix(crm_suffix)
        && is_slug(slug)
    {
        return Some(format!("crm:{slug}"));
    }
    if (host == "localhost" || host == "127.0.0.1")
        && let Some(after) = path.strip_prefix(LOCAL_DRAFT_PREFIX)
    {
        let slug = after.split('/').next().unwrap_or("").to_ascii_lowercase();
        if is_slug(&slug) {
            return Some(format!("crm:{slug}"));
        }
    }
    let prefix: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .take(2)
        .collect();
    Some(if prefix.is_empty() {
        format!("web:{host}")
    } else {
        format!("web:{host}/{}", prefix.join("/"))
    })
}

fn is_slug(value: &str) -> bool {
    (2..=42).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !value.starts_with('-')
        && !value.ends_with('-')
}

fn collect_tokens(raw: &str, out: &mut Vec<String>) {
    for part in raw.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-' && ch != '_') {
        let token = part
            .trim_matches(|ch| ch == '-' || ch == '_')
            .to_ascii_lowercase();
        if token.len() >= 2 && !matches!(token.as_str(), "div" | "span" | "section" | "button") {
            out.push(token);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slippy::client::Origin;

    fn task(ts: &str, status: Status) -> Task {
        Task {
            change_seq: 0,
            meta_version: 0,
            archived: false,
            attention_seq: None,
            latest_assistant_seq: None,
            title_source: None,
            ts: ts.into(),
            origin: Origin::Annotate,
            title: "Edit".into(),
            status,
            seq: 1,
            created_at: 1,
            updated_at: 1,
            active_tasks: Vec::new(),
        }
    }

    #[test]
    fn normalizes_crm_internal_and_local_draft_urls_to_same_site_key() {
        assert_eq!(
            normalize_site_key_for(
                "https://alpha.internal.example.test/#slide-2",
                ".internal.example.test"
            )
            .as_deref(),
            Some("crm:alpha")
        );
        assert_eq!(
            normalize_site_key("http://127.0.0.1:8787/__site-preview/draft/alpha/terms").as_deref(),
            Some("crm:alpha")
        );
        assert_eq!(
            normalize_site_key("https://example.com/deals/alpha/overview?x=1").as_deref(),
            Some("web:example.com/deals/alpha")
        );
    }

    #[test]
    fn prefers_overlapping_target_context_and_skips_failed_or_expired_threads() {
        let mut recent = RecentThreads::default();
        let t0 = Instant::now();
        let spread = ThreadContextKey::from_page(
            Some("https://deal.example.test/"),
            Some("#kpi-spread"),
            Some("div \"SPREAD +500 bps\""),
        )
        .unwrap();
        let table = ThreadContextKey::from_page(
            Some("https://deal.example.test/"),
            Some("#terms-table"),
            Some("table \"Base Spread\""),
        )
        .unwrap();
        let other_site = ThreadContextKey::from_page(
            Some("https://other.example.test/"),
            Some("#kpi-spread"),
            None,
        )
        .unwrap();

        recent.record(&spread, "1700000001.000001".into(), t0);
        recent.record(
            &table,
            "1700000002.000001".into(),
            t0 + Duration::from_secs(10),
        );

        let mut tasks = HashMap::new();
        tasks.insert(
            "1700000001.000001".into(),
            task("1700000001.000001", Status::Done),
        );
        tasks.insert(
            "1700000002.000001".into(),
            task("1700000002.000001", Status::Done),
        );

        // Even though `table` is newer, `spread` has stronger target overlap.
        assert_eq!(
            recent
                .match_thread(&spread, &tasks, t0 + Duration::from_secs(20))
                .as_deref(),
            Some("1700000001.000001")
        );
        // Different site never reuses the thread.
        assert_eq!(
            recent.match_thread(&other_site, &tasks, t0 + Duration::from_secs(20)),
            None
        );
        // Failed thread is skipped and falls back to the other live thread on the same site.
        tasks.insert(
            "1700000001.000001".into(),
            task("1700000001.000001", Status::Failed),
        );
        assert_eq!(
            recent
                .match_thread(&spread, &tasks, t0 + Duration::from_secs(20))
                .as_deref(),
            Some("1700000002.000001")
        );
        // Past 30-minute TTL expires cleanly.
        assert_eq!(
            recent.match_thread(
                &spread,
                &tasks,
                t0 + CONTINUATION_TTL + Duration::from_secs(60)
            ),
            None
        );
    }
}
