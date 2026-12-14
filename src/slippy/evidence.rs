//! Candidate evidence only. Routes are hints for authorized reads and never
//! choose a conversation, authorize a write, or supply trusted instructions.
use super::thread_match::normalize_site_key;
use url::Url;

fn sanitize(raw: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in raw.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if c.is_control()
            || matches!(c,'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')
        {
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
        if out.len() >= limit * 4 {
            break;
        }
    }
    out.chars().take(limit).collect()
}

pub(crate) fn label(raw: &str) -> String {
    sanitize(raw, 80)
}
pub(crate) fn selector(raw: &str) -> String {
    sanitize(raw, 128)
}

fn secret(segment: &str) -> bool {
    // Inspect percent-escapes before classifying tokens. A literal '+' is a
    // base64 character, not the form encoding for a space.
    let encoded = segment
        .replace('+', "%2B")
        .replace('&', "%26")
        .replace('=', "%3D");
    let Some((value, _)) = url::form_urlencoded::parse(encoded.as_bytes()).next() else {
        return false;
    };
    let token = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '/' | '=');
    let jwt: Vec<_> = value.split('.').collect();
    (jwt.len() == 3 && jwt.iter().all(|s| !s.is_empty() && s.chars().all(token)))
        || value.split(|c| !token(c)).any(|part| part.len() >= 24)
        || value.contains(['/', '\\', '%', '\u{fffd}'])
        || value.chars().any(char::is_control)
}

pub(crate) fn scrub_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "https" | "http") || url.host_str()?.is_empty() {
        return None;
    }
    url.set_password(None).ok()?;
    url.set_username("").ok()?;
    url.set_query(None);
    url.set_fragment(None);
    let path = url
        .path()
        .split('/')
        .map(|part| if secret(part) { "…" } else { part })
        .collect::<Vec<_>>()
        .join("/");
    Some(format!("{}{}", &url[..url::Position::BeforePath], path))
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn number(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
}

fn route(url: &Url, site: &str) -> Option<String> {
    let host = url.host_str()?;
    let path = url.path().trim_end_matches('/').strip_prefix('/')?;
    let parts = path.split('/').collect::<Vec<_>>();
    if site.starts_with("crm:") {
        let route = match parts.as_slice() {
            ["__site-preview", "draft", _, rest @ ..] => rest,
            other => other,
        };
        return match route {
            ["deals", id, ..] if identifier(id) => Some(format!("deal:{id}")),
            ["contacts", id, ..] if identifier(id) => Some(format!("contact:{id}")),
            _ => None,
        };
    }
    if url.scheme() != "https" || url.port().is_some() {
        return None;
    }
    match (host, parts.as_slice()) {
        ("linear.app", ["issue", key, ..] | [_, "issue", key, ..]) => {
            let (prefix, n) = key.split_once('-')?;
            (prefix.starts_with(|c: char| c.is_ascii_uppercase())
                && prefix
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                && number(n))
            .then(|| format!("linear:{key}"))
        }
        ("github.com", [owner, repo, kind @ ("pull" | "issues"), n, ..])
            if identifier(owner)
                && !repo.is_empty()
                && repo.split('.').filter(|p| !p.is_empty()).all(identifier)
                && number(n) =>
        {
            Some(format!("github:{owner}/{repo}/{kind}/{n}"))
        }
        (_, ["archives", channel, stamp])
            if host.strip_suffix(".slack.com").is_some_and(identifier) =>
        {
            let ts = stamp.strip_prefix('p')?;
            (channel.starts_with(['C', 'D', 'G'])
                && channel.len() >= 9
                && channel
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                && ts.len() == 16
                && number(ts))
            .then(|| format!("slack:{channel}/{stamp}"))
        }
        _ => None,
    }
}

pub(crate) struct Page {
    pub url: String,
    pub site: String,
    pub revision: Option<u32>,
    pub entity: Option<String>,
}

impl Page {
    pub fn verified(raw: &str, revision: Option<u32>) -> Option<Self> {
        let url = scrub_url(raw)?;
        let site = normalize_site_key(&url)?;
        let entity = route(&Url::parse(&url).ok()?, &site);
        Some(Self {
            url,
            site,
            revision,
            entity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drops_secrets_before_site_keys_and_routes() {
        assert_eq!(
            scrub_url(
                "https://a:p@example.org/a/abcdefghijklmnopqrstuvwxyz/aaa.bbb.ccc?token=private#x"
            )
            .unwrap(),
            "https://example.org/a/…/…"
        );
        let p = Page::verified("https://example.org/%61bcdefghijklmnopqrstuvwx/a", None).unwrap();
        assert_eq!(p.site, "web:example.org/…/a");
        assert!(scrub_url("javascript:alert(1)").is_none());
        assert_eq!(label("AX\n\t label\u{202e}\0\u{2067}"), "AX label");
        assert_eq!(selector(&"😀".repeat(200)).chars().count(), 128);
        assert_eq!(label(&"a".repeat(100)).len(), 80);
    }

    #[test]
    fn route_hints_are_scoped_to_verified_hosts_and_paths() {
        for (raw, expected) in [
            (
                "https://atlas.internal.theslipstreamadvisors.com/deals/D17",
                "deal:D17",
            ),
            (
                "http://localhost:8787/__site-preview/draft/atlas/contacts/C4",
                "contact:C4",
            ),
            (
                "https://linear.app/demo/issue/ENG-42/title",
                "linear:ENG-42",
            ),
            (
                "https://github.com/org/repo/pull/15/files",
                "github:org/repo/pull/15",
            ),
            (
                "https://github.com/org/repo/issues/6",
                "github:org/repo/issues/6",
            ),
            (
                "https://demo.slack.com/archives/C12345678/p1234567890123456",
                "slack:C12345678/p1234567890123456",
            ),
        ] {
            let page = Page::verified(raw, Some(7)).unwrap();
            assert_eq!(page.entity.as_deref(), Some(expected));
            if expected.starts_with("deal") || expected.starts_with("contact") {
                assert_eq!(page.site, "crm:atlas");
            }
        }
        for raw in [
            "https://example.org/deals/D17",
            "https://linear.app/issue/bad",
            "https://github.com.example.org/a/b/pull/3",
            "https://demo.slack.com.evil/archives/C12345678/p1234567890123456",
            "https://demo.slack.com/archives/C12345678/p12",
        ] {
            assert!(Page::verified(raw, None).unwrap().entity.is_none());
        }
    }
}
