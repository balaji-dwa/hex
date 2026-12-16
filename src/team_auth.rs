//! The macOS Dev lab's Cloudflare Access session. UI callers run these
//! blocking operations on a single worker and cancel it when the lab turns off.

mod loopback;
mod oauth;
mod session;
#[cfg(test)]
mod tests;

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use session::StoredSession;
use url::Url;

pub(crate) const DEFAULT_ORIGIN: &str = "https://hex.theslipstreamadvisors.com";
static REFRESH: Mutex<()> = Mutex::new(());
static LOOPBACK_MEMBER: Mutex<Option<(String, String)>> = Mutex::new(None);
pub(crate) const REFRESH_WINDOW_MS: u64 = 60_000;

/// Returns whether a custom Team sign-in backend origin is valid (or empty for
/// the default production origin).
pub(crate) fn valid_origin(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.is_empty() || oauth::origin(trimmed).is_ok()
}

/// Resolves the active backend origin: `HEX_TEAM_AUTH_ORIGIN` env override,
/// then the saved Labs setting (`labs.team_auth_origin`), then production.
pub(crate) fn effective_origin() -> String {
    if let Ok(env) = std::env::var("HEX_TEAM_AUTH_ORIGIN") {
        let trimmed = env.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let saved = crate::labs::team_auth_origin();
    let trimmed = saved.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    DEFAULT_ORIGIN.into()
}

/// Resolves the active backend origin normalized as a canonical URL string
/// matching [`Client::origin`], or `None` if the configured origin is invalid.
pub(crate) fn effective_origin_normalized() -> Option<String> {
    oauth::origin(&effective_origin())
        .ok()
        .map(|url| url.to_string())
}

fn cache_loopback_member(origin: &Url, sub: &str) {
    if let Ok(mut slot) = LOOPBACK_MEMBER.lock() {
        *slot = Some((origin.as_str().to_owned(), sub.to_owned()));
    }
}

fn clear_loopback_member(origin: &Url) {
    if let Ok(mut slot) = LOOPBACK_MEMBER.lock()
        && slot
            .as_ref()
            .is_some_and(|(saved, _)| saved == origin.as_str())
    {
        *slot = None;
    }
}

fn cached_loopback_member(origin: &Url) -> Option<String> {
    LOOPBACK_MEMBER.lock().ok().and_then(|slot| {
        slot.as_ref()
            .filter(|(saved, _)| saved == origin.as_str())
            .map(|(_, sub)| sub.clone())
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AuthState {
    SignedOut,
    SigningIn {
        started_at_ms: u64,
    },
    SignedIn {
        email: String,
        member_sub: String,
        expires_at_ms: Option<u64>,
    },
    NeedsReauth {
        last_email: Option<String>,
        reason: String,
    },
}

impl AuthState {
    pub(crate) fn reauth(&self, error: AuthError) -> Option<Self> {
        if !error.requires_reauth() {
            return None;
        }
        let last_email = match self {
            Self::SignedIn { email, .. } => Some(email.clone()),
            Self::NeedsReauth { last_email, .. } => last_email.clone(),
            _ => None,
        };
        Some(Self::NeedsReauth {
            last_email,
            reason: error.message().into(),
        })
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum RefreshOutcome {
    Complete(AuthState),
    Retry(AuthState),
}

/// User-facing errors deliberately omit request URLs, server bodies and headers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AuthError {
    Cancelled,
    Configuration,
    Service,
    Callback,
    Browser,
    Timeout,
    Denied,
    Verification,
    Refresh,
    Storage,
}

impl AuthError {
    pub(crate) const fn requires_reauth(self) -> bool {
        matches!(self, Self::Denied | Self::Verification | Self::Refresh)
    }

    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Cancelled => "Sign-in canceled.",
            Self::Configuration => "Team sign-in is configured incorrectly.",
            Self::Service => "Couldn't reach team sign-in. Try again.",
            Self::Callback => "Couldn't verify the browser response. Try again.",
            Self::Browser => "Couldn't open your browser.",
            Self::Timeout => "Sign-in timed out. Try again.",
            Self::Denied => "Sign-in was declined.",
            Self::Verification => "Couldn't verify your team account. Try again.",
            Self::Refresh => "Your team session expired. Sign in again.",
            Self::Storage => "Couldn't access the saved team session.",
        }
    }
}

pub(crate) struct Client {
    store: PathBuf,
    origin: Url,
    client_id: Option<String>,
    requests: OnceLock<ureq::Agent>,
    last_response: Mutex<Option<Instant>>,
    streams: OnceLock<ureq::Agent>,
}

impl Client {
    pub(crate) fn configured() -> Result<Self, AuthError> {
        let store = session::path().map_err(|_| AuthError::Storage)?;
        let origin = effective_origin();
        Self::new(
            store,
            &origin,
            std::env::var("HEX_TEAM_AUTH_CLIENT_ID").ok(),
        )
    }

    pub(crate) fn new(
        store: PathBuf,
        origin: &str,
        client_id: Option<String>,
    ) -> Result<Self, AuthError> {
        Ok(Self {
            store,
            origin: oauth::origin(origin)?,
            client_id: client_id.filter(|id| !id.is_empty()),
            requests: OnceLock::new(),
            last_response: Mutex::default(),
            streams: OnceLock::new(),
        })
    }

    pub(crate) fn is_loopback(&self) -> bool {
        oauth::is_loopback(&self.origin)
    }

    pub(crate) fn origin(&self) -> &str {
        self.origin.as_str()
    }

    /// A locally usable, previously verified session. No refresh or request
    /// runs on the recorder's thread.
    #[cfg(target_os = "macos")]
    pub(crate) fn stored_member_sub(&self) -> Option<String> {
        if let Some(session) = self.load().ok().flatten() {
            return (session.access_expires_at_ms.is_none_or(|at| at > now_ms())
                && !session.access_token.is_empty()
                && !session.member_sub.is_empty())
            .then_some(session.member_sub);
        }
        if self.is_loopback() {
            return cached_loopback_member(&self.origin);
        }
        None
    }

    pub(crate) fn sign_in(
        &self,
        cancelled: &AtomicBool,
        open: impl FnOnce(&Url) -> io::Result<()>,
    ) -> Result<AuthState, AuthError> {
        check_cancelled(cancelled)?;
        if self.is_loopback()
            && let Some(member) = oauth::whoami_local(&self.origin)?
        {
            cache_loopback_member(&self.origin, &member.sub);
            return Ok(AuthState::SignedIn {
                email: member.email,
                member_sub: member.sub,
                expires_at_ms: None,
            });
        }
        let cached = self.load()?;
        let session = oauth::sign_in(
            &self.origin,
            self.client_id.as_deref(),
            cached,
            cancelled,
            open,
            |session| {
                let _refresh = REFRESH.lock().map_err(|_| AuthError::Storage)?;
                self.save(session, cancelled)
            },
        )?;
        Ok(signed_in(session))
    }

    pub(crate) fn refresh_if_needed(
        &self,
        cancelled: &AtomicBool,
    ) -> Result<RefreshOutcome, AuthError> {
        check_cancelled(cancelled)?;
        let Some(mut session) = self.load()? else {
            if self.is_loopback() {
                if let Some(member) = oauth::whoami_local(&self.origin)? {
                    cache_loopback_member(&self.origin, &member.sub);
                    return Ok(RefreshOutcome::Complete(AuthState::SignedIn {
                        email: member.email,
                        member_sub: member.sub,
                        expires_at_ms: None,
                    }));
                }
                clear_loopback_member(&self.origin);
            }
            return Ok(RefreshOutcome::Complete(AuthState::SignedOut));
        };
        let result = self.whoami(&mut session, cancelled);
        check_cancelled(cancelled)?;
        let state = signed_in(session);
        match result {
            Ok(()) => Ok(RefreshOutcome::Complete(state)),
            Err(AuthError::Service) => {
                tracing::warn!(
                    target: "hex::team_auth",
                    error = ?AuthError::Service,
                    "Team auth check deferred; keeping saved session"
                );
                Ok(RefreshOutcome::Retry(state))
            }
            Err(error) => {
                if error != AuthError::Cancelled {
                    tracing::warn!(
                        target: "hex::team_auth",
                        error = ?error,
                        requires_reauth = error.requires_reauth(),
                        "Team auth check failed"
                    );
                }
                state
                    .reauth(error)
                    .map(RefreshOutcome::Complete)
                    .ok_or(error)
            }
        }
    }

    fn whoami(&self, session: &mut StoredSession, cancelled: &AtomicBool) -> Result<(), AuthError> {
        let member = if refresh_due(session) {
            None
        } else {
            check_cancelled(cancelled)?;
            oauth::whoami(&self.origin, &session.access_token)?
        };
        let member = match member {
            Some(member) => member,
            None => {
                *session = self.refresh(session, cancelled)?;
                check_cancelled(cancelled)?;
                oauth::whoami(&self.origin, &session.access_token)?.ok_or(AuthError::Refresh)?
            }
        };
        if member.sub != session.member_sub {
            return Err(AuthError::Verification);
        }
        if member.email != session.email {
            let _refresh = REFRESH.lock().map_err(|_| AuthError::Storage)?;
            let mut current = self.load_member(&session.member_sub)?;
            current.email = member.email;
            self.save(&current, cancelled)?;
            *session = current;
        }
        check_cancelled(cancelled)
    }

    /// Send a JSON POST or a GET to the configured team origin. The same
    /// serialized body is reused if Access rejects the first token.
    pub(crate) fn send_authorized(
        &self,
        member_sub: &str,
        path: &str,
        body: Option<&[u8]>,
        cancelled: &AtomicBool,
    ) -> Result<ureq::http::Response<ureq::Body>, AuthError> {
        self.send_authorized_with_content_type(
            member_sub,
            path,
            body.map(|bytes| ("application/json", bytes)),
            cancelled,
            None,
        )
    }

    /// Send a POST with a custom `Content-Type` (e.g. binary `multipart/form-data`)
    /// or a GET to the configured team origin.
    pub(crate) fn send_authorized_with_content_type(
        &self,
        member_sub: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
        cancelled: &AtomicBool,
        dispatch_cancel: Option<&AtomicBool>,
    ) -> Result<ureq::http::Response<ureq::Body>, AuthError> {
        let response = self.send_authorized_on_agent(
            self.agent(),
            member_sub,
            path,
            body.map(|(mime, data)| (ureq::http::Method::POST, mime, data)),
            cancelled,
            dispatch_cancel,
        )?;
        *self.last_response.lock().unwrap() = Some(Instant::now());
        Ok(response)
    }

    fn agent(&self) -> &ureq::Agent {
        self.requests.get_or_init(|| oauth::agent(&self.origin))
    }

    /// Best effort on a background worker. Rotation uses the same serialized
    /// compare-and-refresh as a foreground request.
    pub(crate) fn prewarm_if_idle(&self, member: &str, cancelled: &AtomicBool) {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        if let Ok(session) = self.load_member(member)
            && session
                .access_expires_at_ms
                .is_some_and(|at| at <= now_ms().saturating_add(90_000))
        {
            let _ = self.refresh(&session, cancelled);
        }
        if cancelled.load(Ordering::Acquire)
            || self
                .last_response
                .lock()
                .unwrap()
                .is_some_and(|at| at.elapsed() <= Duration::from_secs(30))
        {
            return;
        }
        let Ok(url) = self.origin.join("/__health") else {
            return;
        };
        if let Ok(mut response) = self
            .agent()
            .get(url.as_str())
            .config()
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .call()
            && response
                .body_mut()
                .with_config()
                .limit(64 * 1024)
                .read_to_vec()
                .is_ok()
        {
            *self.last_response.lock().unwrap() = Some(Instant::now());
        }
    }

    /// Open a long-lived authorized GET stream (SSE) without a global body timeout.
    pub(crate) fn send_authorized_stream(
        &self,
        member_sub: &str,
        path: &str,
        cancelled: &AtomicBool,
    ) -> Result<ureq::http::Response<ureq::Body>, AuthError> {
        let agent = self
            .streams
            .get_or_init(|| oauth::stream_agent(&self.origin));
        self.send_authorized_on_agent(agent, member_sub, path, None, cancelled, None)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn patch_authorized(
        &self,
        member: &str,
        path: &str,
        json: &[u8],
        cancel: &AtomicBool,
    ) -> Result<ureq::http::Response<ureq::Body>, AuthError> {
        self.send_authorized_on_agent(
            self.agent(),
            member,
            path,
            Some((ureq::http::Method::PATCH, "application/json", json)),
            cancel,
            None,
        )
    }

    fn send_authorized_on_agent(
        &self,
        agent: &ureq::Agent,
        member_sub: &str,
        path: &str,
        body: Option<(ureq::http::Method, &str, &[u8])>,
        cancelled: &AtomicBool,
        dispatch_cancel: Option<&AtomicBool>,
    ) -> Result<ureq::http::Response<ureq::Body>, AuthError> {
        let url = self
            .origin
            .join(path)
            .map_err(|_| AuthError::Configuration)?;
        if !path.starts_with('/') || self.origin.origin() != url.origin() {
            return Err(AuthError::Configuration);
        }
        // A queued submission can be cancelled while credentials load.
        // Once handed to HTTP, only account revocation discards a response.
        let before_dispatch = || {
            check_cancelled(cancelled)?;
            if let Some(flag) = dispatch_cancel {
                check_cancelled(flag)?;
            }
            Ok::<_, AuthError>(())
        };
        let send = |session: Option<&StoredSession>| {
            before_dispatch()?;
            let bearer = session.map(|session| format!("Bearer {}", session.access_token));
            match body {
                Some((ref method, content_type, body)) => {
                    let mut post = if method == ureq::http::Method::PATCH {
                        agent.patch(url.as_str())
                    } else {
                        agent.post(url.as_str())
                    }
                    .config()
                    .timeout_global(Some(Duration::from_secs(45)))
                    .build()
                    .header("Content-Type", content_type);
                    if let Some(token) = bearer {
                        post = post.header("Authorization", token);
                    }
                    post.send(body)
                }
                None => {
                    // The request agent defaults to 12 seconds. SSE has no global timeout.
                    let mut get = agent.get(url.as_str());
                    if let Some(token) = bearer {
                        get = get.header("Authorization", token);
                    }
                    get.call()
                }
            }
            .map_err(|_| {
                tracing::warn!(target: "hex::team_auth", "Team auth request failed");
                AuthError::Service
            })
        };
        before_dispatch()?;
        let mut session = match self.load_member(member_sub) {
            Ok(session) => session,
            Err(_)
                if self.is_loopback()
                    && self.load()?.is_none()
                    && cached_loopback_member(&self.origin).as_deref() == Some(member_sub) =>
            {
                let response = send(None)?;
                check_cancelled(cancelled)?;
                if oauth::access_rejected(&response) {
                    return Err(AuthError::Refresh);
                }
                return Ok(response);
            }
            Err(error) => return Err(error),
        };
        if refresh_due(&session) {
            session = self.refresh(&session, cancelled)?;
        }
        let response = send(Some(&session))?;
        if !oauth::access_rejected(&response) {
            check_cancelled(cancelled)?;
            return Ok(response);
        }
        drop(response);
        let response = send(Some(&self.refresh(&session, cancelled)?))?;
        check_cancelled(cancelled)?;
        if oauth::access_rejected(&response) {
            return Err(AuthError::Refresh);
        }
        Ok(response)
    }

    pub(crate) fn cursor_path(&self, member_sub: &str) -> PathBuf {
        self.store
            .with_extension(format!("{}.json", self.slippy_name(member_sub)))
    }

    /// The owner-only folder Slippy keeps `member_sub`'s attachments in,
    /// beside [`cursor_path`](Self::cursor_path).
    pub(crate) fn cache_dir(&self, member_sub: &str) -> PathBuf {
        self.store
            .with_extension(format!("{}.cache", self.slippy_name(member_sub)))
    }

    fn slippy_name(&self, member_sub: &str) -> String {
        use sha2::{Digest, Sha256};
        use std::fmt::Write;
        let digest = Sha256::digest(format!("{}\0{member_sub}", self.origin));
        let mut name = String::from("slippy-");
        for byte in digest.iter() {
            let _ = write!(name, "{byte:02x}");
        }
        name
    }

    fn load_member(&self, member_sub: &str) -> Result<StoredSession, AuthError> {
        self.load()?
            .filter(|session| session.member_sub == member_sub)
            .ok_or(AuthError::Refresh)
    }

    fn refresh(
        &self,
        observed: &StoredSession,
        cancelled: &AtomicBool,
    ) -> Result<StoredSession, AuthError> {
        let _refresh = REFRESH.lock().map_err(|_| AuthError::Storage)?;
        check_cancelled(cancelled)?;
        let mut current = self.load_member(&observed.member_sub)?;
        if current.access_token == observed.access_token {
            oauth::refresh(&self.origin, &mut current)?;
            // Rotation already happened at the server, even if the lab was
            // disabled while the token request was in flight.
            session::save(&self.store, &current).map_err(|_| AuthError::Storage)?;
        }
        check_cancelled(cancelled)?;
        Ok(current)
    }

    pub(crate) fn sign_out(&self) -> Result<AuthState, AuthError> {
        let _refresh = REFRESH.lock().map_err(|_| AuthError::Storage)?;
        clear_loopback_member(&self.origin);
        if !self.is_loopback() || self.load().ok().flatten().is_some() {
            session::clear_session(&self.store).map_err(|_| AuthError::Storage)?;
        }
        Ok(AuthState::SignedOut)
    }

    fn load(&self) -> Result<Option<StoredSession>, AuthError> {
        session::load(&self.store)
            .map(|stored| stored.filter(|stored| stored.origin == self.origin.as_str()))
            .map_err(|_| AuthError::Storage)
    }

    fn save(&self, session: &StoredSession, cancelled: &AtomicBool) -> Result<(), AuthError> {
        check_cancelled(cancelled)?;
        session::save(&self.store, session).map_err(|_| AuthError::Storage)
    }
}

/// A signed-in client for `member_sub` at a loopback `origin`, for the
/// Slippy tests' mock server.
#[cfg(test)]
pub(crate) fn test_client(store: PathBuf, origin: &str, member_sub: &str, access: &str) -> Client {
    let client = Client::new(store, origin, Some("hex-test".into())).unwrap();
    session::save(
        &client.store,
        &StoredSession {
            origin: client.origin.to_string(),
            client_id: "hex-test".into(),
            token_endpoint: format!("{}cdn-cgi/access/oauth/token", client.origin),
            access_token: access.into(),
            refresh_token: Some("refresh-0".into()),
            access_expires_at_ms: Some(now_ms() + 3_600_000),
            member_sub: member_sub.into(),
            email: "nick@dwa1.com".into(),
            redirect_port: None,
        },
    )
    .unwrap();
    client
}

fn refresh_due(session: &StoredSession) -> bool {
    session
        .access_expires_at_ms
        .is_some_and(|expires| expires <= now_ms().saturating_add(REFRESH_WINDOW_MS))
}

fn signed_in(session: StoredSession) -> AuthState {
    AuthState::SignedIn {
        email: session.email,
        member_sub: session.member_sub,
        expires_at_ms: session.access_expires_at_ms,
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), AuthError> {
    if cancelled.load(Ordering::Acquire) {
        Err(AuthError::Cancelled)
    } else {
        Ok(())
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            duration.as_millis().try_into().unwrap_or(u64::MAX)
        })
}
