use std::io;
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};
use std::time::Duration;

use rune::{El, TextEdit, Tx, col, row, text};
use rune_kit::TextInput;
use url::Url;

use super::super::{
    Ui,
    controls::{self, ButtonKind, Paint},
};
use crate::app_settings::LOCAL_TEAM_AUTH_ORIGIN;
use crate::desktop::i18n::{tr, tr_fill};
use crate::team_auth::{
    AuthError, AuthState, Client, REFRESH_WINDOW_MS, RefreshOutcome, now_ms, valid_origin,
};

const RETRY_DELAY_MS: u64 = 15_000;

pub(in crate::rune_ui) struct Card {
    pub(in crate::rune_ui) state: AuthState,
    #[cfg(all(target_os = "macos", test))]
    pub(in crate::rune_ui) meeting_sign_in_fixture: bool,
    error: Option<AuthError>,
    reauth_email: Option<String>,
    pending_sign_in: Option<bool>,
    checked: bool,
    next_refresh: Option<u64>,
    job: Option<Job>,
    origin_draft: TextEdit,
    origin_synced: bool,
}

impl Default for Card {
    fn default() -> Self {
        Self {
            state: AuthState::SignedOut,
            #[cfg(all(target_os = "macos", test))]
            meeting_sign_in_fixture: false,
            error: None,
            reauth_email: None,
            pending_sign_in: None,
            checked: false,
            next_refresh: None,
            job: None,
            origin_draft: TextEdit::default(),
            origin_synced: false,
        }
    }
}

struct Job {
    action: Action,
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<RefreshOutcome, AuthError>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
enum Action {
    Check,
    SignIn,
    SignOut,
}

impl Action {
    fn run(self, cancel: &AtomicBool) -> Result<RefreshOutcome, AuthError> {
        if cancel.load(Ordering::Acquire) {
            return Err(AuthError::Cancelled);
        }
        let client = Client::configured()?;
        match self {
            Self::Check => client.refresh_if_needed(cancel),
            Self::SignIn => client
                .sign_in(cancel, open_browser)
                .map(RefreshOutcome::Complete),
            Self::SignOut => client.sign_out().map(RefreshOutcome::Complete),
        }
    }
}

impl Card {
    pub(in crate::rune_ui) fn disable(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Release);
        }
        self.state = AuthState::SignedOut;
        self.error = None;
        self.reauth_email = None;
        self.pending_sign_in = None;
        self.checked = false;
        self.next_refresh = None;
    }

    #[cfg(target_os = "macos")]
    pub(in crate::rune_ui) fn reauth_email(&self) -> Option<&str> {
        match &self.state {
            AuthState::NeedsReauth {
                last_email: Some(email),
                ..
            } => Some(email.as_str()),
            AuthState::SigningIn { .. }
            | AuthState::NeedsReauth {
                last_email: None, ..
            } => self.reauth_email.as_deref(),
            AuthState::SignedIn { .. } | AuthState::SignedOut => None,
        }
    }

    #[cfg(target_os = "macos")]
    pub(in crate::rune_ui) fn is_signing_in(&self) -> bool {
        matches!(self.state, AuthState::SigningIn { .. }) || self.pending_sign_in.is_some()
    }

    #[cfg(target_os = "macos")]
    pub(in crate::rune_ui) fn error(&self) -> Option<AuthError> {
        self.error
    }

    #[cfg(all(target_os = "macos", test))]
    pub(in crate::rune_ui) fn begin_reauth_for_test(&mut self) {
        if let Some(email) = self.reauth_email().map(str::to_owned) {
            self.reauth_email = Some(email);
        }
        self.state = AuthState::SigningIn { started_at_ms: 0 };
    }

    #[cfg(target_os = "macos")]
    pub(in crate::rune_ui) fn needs_reauth(&mut self, member: &str, error: AuthError) {
        if matches!(&self.state, AuthState::SignedIn { member_sub, .. } if member_sub == member)
            && let Some(state) = self.state.reauth(error)
        {
            self.state = state;
            self.next_refresh = None;
            if let Some(job) = &self.job {
                job.cancel.store(true, Ordering::Release);
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub(in crate::rune_ui) fn signed_out(&self) -> bool {
        self.checked && self.job.is_none() && !matches!(self.state, AuthState::SignedIn { .. })
    }

    fn start(&mut self, action: Action, live: bool) -> bool {
        if let Some(job) = &self.job {
            if matches!(action, Action::SignIn) && !matches!(job.action, Action::SignIn) {
                job.cancel.store(true, Ordering::Release);
                self.pending_sign_in = Some(live);
                return true;
            }
            return false;
        }
        self.pending_sign_in = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (sender, result) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("hex-team-auth".into())
            .spawn(move || {
                if live {
                    let _ = sender.send(action.run(&worker_cancel));
                }
            });
        self.error = None;
        if started.is_err() {
            self.complete(action, Err(AuthError::Service));
            return true;
        }
        self.job = Some(Job {
            action,
            cancel,
            result,
        });
        match action {
            Action::SignIn => {
                if let Some(email) = match &self.state {
                    AuthState::SignedIn { email, .. } => Some(email.clone()),
                    AuthState::NeedsReauth {
                        last_email: Some(email),
                        ..
                    } => Some(email.clone()),
                    _ => None,
                } {
                    self.reauth_email = Some(email);
                }
                self.state = AuthState::SigningIn {
                    started_at_ms: now_ms(),
                }
            }
            Action::SignOut => {
                self.state = AuthState::SignedOut;
                self.next_refresh = None;
                self.reauth_email = None;
                #[cfg(target_os = "macos")]
                {
                    crate::slippy::sign_out();
                    super::slippy::hud::set_reauth_available(false);
                    crate::slippy::meetings::pause_enrollment(true);
                    crate::slippy::meetings::stop();
                }
            }
            Action::Check => {}
        }
        true
    }

    /// A check starts at launch once the lab is on, whether or not the
    /// window is open, so Slippy's worker and notifications start too; then
    /// again when the access token is due.
    fn check_due(&self, enabled: bool) -> bool {
        enabled && (!self.checked || self.next_refresh.is_some_and(|at| now_ms() >= at))
    }

    fn complete(&mut self, action: Action, result: Result<RefreshOutcome, AuthError>) {
        let now = now_ms();
        match result {
            Ok(RefreshOutcome::Complete(state)) => {
                if matches!(state, AuthState::SignedIn { .. } | AuthState::SignedOut) {
                    self.reauth_email = None;
                }
                self.next_refresh = match state {
                    AuthState::SignedIn {
                        expires_at_ms: Some(expires),
                        ..
                    } => {
                        let early = expires.saturating_sub(REFRESH_WINDOW_MS);
                        Some(if early > now { early } else { expires })
                    }
                    _ => None,
                };
                self.state = state;
            }
            Ok(RefreshOutcome::Retry(state)) => {
                if matches!(state, AuthState::SignedIn { .. } | AuthState::SignedOut) {
                    self.reauth_email = None;
                }
                self.state = state;
                self.next_refresh = Some(now + RETRY_DELAY_MS);
            }
            Err(error) => {
                if let Some(mut state) = self.state.reauth(error) {
                    if let AuthState::NeedsReauth { last_email, .. } = &mut state
                        && last_email.is_none()
                    {
                        *last_email = self.reauth_email.clone();
                    }
                    self.state = state;
                    self.next_refresh = None;
                } else {
                    if matches!(self.state, AuthState::SigningIn { .. }) {
                        if let Some(email) = self.reauth_email.clone() {
                            let reason = if error == AuthError::Cancelled {
                                AuthError::Refresh.message()
                            } else {
                                error.message()
                            };
                            self.state = AuthState::NeedsReauth {
                                last_email: Some(email),
                                reason: reason.into(),
                            };
                        } else {
                            self.state = AuthState::SignedOut;
                        }
                    }
                    if error != AuthError::Cancelled {
                        self.error = Some(error);
                    }
                    if matches!(action, Action::Check) {
                        self.next_refresh = Some(now + RETRY_DELAY_MS);
                    }
                }
            }
        }
    }

    fn poll(&mut self, enabled: bool, tx: &mut Tx) -> bool {
        let mut changed = false;
        if let Some(job) = &self.job {
            let result = match job.result.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err(AuthError::Service),
                Err(TryRecvError::Empty) => {
                    tx.wake_after(Duration::from_millis(100));
                    return false;
                }
            };
            let action = job.action;
            let stale_check = matches!(action, Action::Check) && job.cancel.load(Ordering::Acquire);
            if enabled && self.checked && !stale_check {
                self.complete(action, result);
            }
            self.job = None;
            changed = true;
            if enabled
                && let Some(live) = self.pending_sign_in.take()
                && self.start(Action::SignIn, live)
            {
                tx.wake_after(Duration::from_millis(100));
            }
        }
        if self.check_due(enabled) {
            self.checked = true;
            self.next_refresh = None;
            changed |= self.start(Action::Check, true);
            tx.wake_after(Duration::from_millis(100));
        }
        if enabled && let Some(at) = self.next_refresh {
            tx.wake_after(Duration::from_millis(at.saturating_sub(now_ms())));
        }
        changed
    }
}

pub(in crate::rune_ui) fn poll(ui: &mut Ui, tx: &mut Tx) -> bool {
    let enabled = ui.live() && crate::labs::team_auth(&ui.settings);
    if !ui.lab_store.team_auth.origin_synced {
        let initial = if ui.settings.labs.team_auth_origin.trim().is_empty() {
            LOCAL_TEAM_AUTH_ORIGIN.to_owned()
        } else {
            ui.settings.labs.team_auth_origin.trim().to_owned()
        };
        ui.lab_store.team_auth.origin_draft = TextEdit::new(initial);
        ui.lab_store.team_auth.origin_synced = true;
    }
    let changed = ui.lab_store.team_auth.poll(enabled, tx);
    // Slippy follows the session: started, stopped, or its account changed.
    #[cfg(target_os = "macos")]
    let changed = super::slippy::poll(ui, tx) | changed;
    #[cfg(target_os = "macos")]
    let changed = poll_meeting_uploads(ui, enabled) | changed;
    #[cfg(target_os = "macos")]
    super::slippy::hud::set_reauth_available(ui.live() && super::slippy::needs_sign_in(ui));
    changed
}

fn switch_backend_origin(ui: &mut Ui, tx: &mut Tx, next_origin: String) {
    let trimmed = next_origin.trim().to_owned();
    if !valid_origin(&trimmed) {
        return;
    }
    let _ = ui.update(|settings| settings.labs.team_auth_origin = trimmed.clone());
    if !trimmed.is_empty() {
        ui.lab_store.team_auth.origin_draft = TextEdit::new(trimmed);
    }
    ui.lab_store.team_auth.origin_synced = true;
    ui.lab_store.team_auth.disable();
    #[cfg(target_os = "macos")]
    {
        crate::slippy::sign_out();
        super::slippy::hud::set_reauth_available(false);
        crate::slippy::meetings::stop();
    }
    start(ui, tx, Action::Check);
}

#[cfg(target_os = "macos")]
fn poll_meeting_uploads(ui: &mut Ui, enabled: bool) -> bool {
    use crate::slippy::meetings;

    if !ui.live() {
        return false;
    }
    let card = &mut ui.lab_store.team_auth;
    let member = match &card.state {
        AuthState::SignedIn { member_sub, .. } if enabled => Some(member_sub.clone()),
        _ => None,
    };
    if let Some(waker) = ui.modes.waker.clone()
        && let Some(error) = meetings::reconcile(member.as_deref(), waker)
        && let Some(member) = member
    {
        card.needs_reauth(&member, error);
        meetings::pause_enrollment(true);
        crate::slippy::sign_out();
        crate::rune_ui::leave_hidden_pane(ui);
        return true;
    }
    match card.state {
        AuthState::SignedIn { .. } if enabled => meetings::pause_enrollment(false),
        AuthState::NeedsReauth { .. } | AuthState::SigningIn { .. } => {
            meetings::pause_enrollment(true);
        }
        _ => {}
    }
    false
}

/// Turning the lab off cancels any work in progress; the saved session stays.
pub(in crate::rune_ui) fn settings_changed(ui: &mut Ui) {
    if !crate::labs::team_auth(&ui.settings) {
        ui.lab_store.team_auth.disable();
        #[cfg(target_os = "macos")]
        {
            crate::slippy::sign_out();
            super::slippy::hud::set_reauth_available(false);
            crate::slippy::meetings::pause_enrollment(true);
            crate::slippy::meetings::stop();
        }
    }
}

#[cfg(target_os = "macos")]
pub(in crate::rune_ui) fn meeting_sign_in_available(ui: &Ui) -> bool {
    let feature = crate::labs::Feature::TeamAuth;
    let card = &ui.lab_store.team_auth;
    let live = ui.live();
    #[cfg(test)]
    let live = live || card.meeting_sign_in_fixture;
    live && ui.platform.caps.os == crate::rune_ui::platform::Os::Macos
        && feature.shipped()
        && feature.managed().is_none()
        && card.job.is_none()
        && matches!(
            card.state,
            AuthState::SignedOut | AuthState::NeedsReauth { .. }
        )
}

#[cfg(target_os = "macos")]
pub(in crate::rune_ui) fn sign_in_from_meeting(ui: &mut Ui, tx: &mut Tx) {
    if meeting_sign_in_available(ui)
        && (ui.settings.labs.team_auth || ui.update(|settings| settings.labs.team_auth = true))
    {
        start(ui, tx, Action::SignIn);
    }
}

#[cfg(target_os = "macos")]
pub(in crate::rune_ui) fn sign_in(ui: &mut Ui, tx: &mut Tx) {
    start(ui, tx, Action::SignIn);
}

#[cfg(target_os = "macos")]
pub(in crate::rune_ui) fn cancel(ui: &mut Ui) {
    ui.lab_store.team_auth.pending_sign_in = None;
    if let Some(job) = &ui.lab_store.team_auth.job {
        job.cancel.store(true, Ordering::Release);
    }
}

fn start(ui: &mut Ui, tx: &mut Tx, action: Action) {
    let live = ui.live();
    let can_start = live;
    #[cfg(all(target_os = "macos", test))]
    let can_start = can_start
        || (ui.lab_store.team_auth.meeting_sign_in_fixture && matches!(action, Action::SignIn));
    if can_start
        && crate::labs::team_auth(&ui.settings)
        && ui.lab_store.team_auth.start(action, live)
    {
        ui.lab_store.team_auth.checked = true;
        tx.wake_after(Duration::from_millis(100));
    }
}

fn open_browser(url: &Url) -> io::Result<()> {
    let status = Command::new("/usr/bin/open")
        .arg(url.as_str())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other("could not open the browser"));
    }
    Ok(())
}

pub(super) fn body(ui: &Ui, p: Paint) -> El {
    let status = |message: &str| {
        text(message)
            .key("team-auth-status")
            .font(controls::DESCRIPTION)
            .color(p.muted())
    };
    let mut strip = row().key("team-auth").gap(8.0).center_y().flex_wrap();
    if ui.lab_store.team_auth.job.is_some()
        && !matches!(ui.lab_store.team_auth.state, AuthState::SigningIn { .. })
    {
        strip = strip.child(status(tr("Checking team session…")));
    } else {
        let sign_in = || {
            controls::button(
                p,
                "team-auth-sign-in",
                tr("Sign in with Google"),
                ButtonKind::Secondary,
                |ui, tx| start(ui, tx, Action::SignIn),
            )
        };
        match &ui.lab_store.team_auth.state {
            AuthState::SignedOut => {
                if let Some(error) = ui.lab_store.team_auth.error {
                    strip = strip.child(status(tr(error.message())));
                }
                strip = strip.child(sign_in());
            }
            AuthState::SigningIn { .. } => {
                strip = strip
                    .child(status(tr("Finish sign-in in your browser…")))
                    .child(controls::button(
                        p,
                        "team-auth-cancel",
                        tr("Cancel"),
                        ButtonKind::Secondary,
                        |ui, _| {
                            if let Some(job) = &ui.lab_store.team_auth.job {
                                job.cancel.store(true, Ordering::Release);
                            }
                        },
                    ));
            }
            AuthState::SignedIn { email, .. } => {
                strip = strip
                    .child(status(&tr_fill("Signed in as {}", email)))
                    .child(controls::button(
                        p,
                        "team-auth-sign-out",
                        tr("Sign out"),
                        ButtonKind::Secondary,
                        |ui, tx| start(ui, tx, Action::SignOut),
                    ));
            }
            AuthState::NeedsReauth { reason, .. } => {
                strip = strip.child(status(tr(reason))).child(sign_in());
            }
        }
    }
    let env_origin = std::env::var("HEX_TEAM_AUTH_ORIGIN")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let saved_origin = ui.settings.labs.team_auth_origin.trim();
    let is_local = !saved_origin.is_empty();
    let mut backend = row()
        .key("team-auth-backend")
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(
            text("Backend")
                .key("team-auth-backend-label")
                .font(controls::DESCRIPTION)
                .color(p.muted()),
        )
        .child(controls::button(
            p,
            "team-auth-backend-prod",
            "Production",
            if is_local {
                ButtonKind::Secondary
            } else {
                ButtonKind::Primary
            },
            |ui, tx| switch_backend_origin(ui, tx, String::new()),
        ))
        .child(controls::button(
            p,
            "team-auth-backend-local",
            "Local",
            if is_local {
                ButtonKind::Primary
            } else {
                ButtonKind::Secondary
            },
            |ui, tx| {
                let target = {
                    let draft = ui.lab_store.team_auth.origin_draft.text.trim();
                    if !draft.is_empty() && valid_origin(draft) {
                        draft.to_owned()
                    } else {
                        LOCAL_TEAM_AUTH_ORIGIN.to_owned()
                    }
                };
                switch_backend_origin(ui, tx, target);
            },
        ));
    if is_local {
        let draft_trimmed = ui.lab_store.team_auth.origin_draft.text.trim();
        let draft_valid = !draft_trimmed.is_empty() && valid_origin(draft_trimmed);
        let draft_changed = draft_trimmed != saved_origin;
        backend = backend.child(
            TextInput::new(&ui.lab_store.team_auth.origin_draft)
                .placeholder(LOCAL_TEAM_AUTH_ORIGIN)
                .width(Some(190.0))
                .invalid(!draft_valid)
                .on_edit(|ui: &mut Ui| &mut ui.lab_store.team_auth.origin_draft)
                .build(p.k)
                .key("team-auth-origin-input"),
        );
        if draft_valid && draft_changed {
            backend = backend.child(controls::button(
                p,
                "team-auth-origin-apply",
                "Apply",
                ButtonKind::Secondary,
                |ui, tx| {
                    let target = ui.lab_store.team_auth.origin_draft.text.trim().to_owned();
                    switch_backend_origin(ui, tx, target);
                },
            ));
        }
    }
    let mut stack = col()
        .key("team-auth-stack")
        .gap(8.0)
        .child(strip)
        .child(backend);
    if let Some(origin) = env_origin {
        stack = stack.child(
            text(format!("HEX_TEAM_AUTH_ORIGIN={origin}"))
                .key("team-auth-env-note")
                .font(controls::DESCRIPTION)
                .color(p.muted()),
        );
    }
    stack
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default_means_no_worker_even_with_the_card_visible() {
        let settings = crate::app_settings::AppSettings::default();
        assert!(!settings.labs.team_auth);
        let mut card = Card::default();
        assert!(!card.poll(crate::labs::team_auth(&settings), &mut Tx::default()));
        assert!(card.job.is_none());
        assert!(!card.checked);
    }

    #[test]
    fn the_session_is_checked_at_launch_without_the_window() {
        let mut card = Card::default();
        // Nothing about the window or Labs being open decides it.
        assert!(card.check_due(true));
        assert!(!card.check_due(false));
        card.checked = true;
        assert!(!card.check_due(true));
        card.next_refresh = Some(now_ms().saturating_sub(1));
        assert!(card.check_due(true));
        card.next_refresh = Some(now_ms() + 60_000);
        assert!(!card.check_due(true));
    }

    #[cfg(target_os = "macos")]
    fn signed_in() -> AuthState {
        AuthState::SignedIn {
            email: "nick@dwa1.com".into(),
            member_sub: "member".into(),
            expires_at_ms: Some(0),
        }
    }

    fn finish(card: &mut Card, action: Action, result: Result<RefreshOutcome, AuthError>) {
        assert!(card.job.is_none());
        let (sender, result_rx) = mpsc::channel();
        sender.send(result).unwrap();
        card.checked = true;
        card.job = Some(Job {
            action,
            cancel: Arc::new(AtomicBool::new(false)),
            result: result_rx,
        });
        assert!(card.poll(true, &mut Tx::default()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn retry_keeps_the_slippy_member_and_backs_off_even_with_an_expired_token() {
        use crate::rune_ui::{Service, Ui};

        let mut settings = crate::app_settings::AppSettings::default();
        settings.labs.team_auth = true;
        let mut ui = Ui::with(settings, Service::Fixture(Vec::new()));
        let before = now_ms();
        finish(
            &mut ui.lab_store.team_auth,
            Action::Check,
            Ok(RefreshOutcome::Retry(signed_in())),
        );
        let card = &mut ui.lab_store.team_auth;
        let retry = card.next_refresh.unwrap();
        assert!((before + RETRY_DELAY_MS..=now_ms() + RETRY_DELAY_MS).contains(&retry));
        assert!(!card.check_due(true));
        assert!(!card.signed_out());
        assert_eq!(super::super::slippy::member(&ui), Some("member"));

        let card = &mut ui.lab_store.team_auth;
        finish(card, Action::Check, Err(AuthError::Cancelled));
        assert_eq!(card.state, signed_in());
        assert!(!card.check_due(true));
        card.needs_reauth("member", AuthError::Service);
        assert_eq!(card.state, signed_in());
        assert!(card.next_refresh.is_some());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_rejected_member_stops_slippy_and_a_stale_check_cannot_restore_it() {
        let mut card = Card {
            state: signed_in(),
            checked: true,
            ..Card::default()
        };
        let (sender, result) = mpsc::channel();
        sender.send(Ok(RefreshOutcome::Retry(signed_in()))).unwrap();
        card.job = Some(Job {
            action: Action::Check,
            cancel: Arc::new(AtomicBool::new(false)),
            result,
        });

        card.needs_reauth("someone-else", AuthError::Refresh);
        assert!(matches!(card.state, AuthState::SignedIn { .. }));
        card.needs_reauth("member", AuthError::Refresh);
        assert!(card.poll(true, &mut Tx::default()));
        assert!(matches!(card.state, AuthState::NeedsReauth { .. }));
        assert!(card.signed_out());
        assert!(card.next_refresh.is_none());
    }

    #[test]
    fn explicit_sign_in_distinguishes_a_denial_from_an_outage() {
        let mut card = Card {
            state: AuthState::SigningIn { started_at_ms: 0 },
            ..Card::default()
        };
        finish(&mut card, Action::SignIn, Err(AuthError::Service));
        assert_eq!(card.state, AuthState::SignedOut);
        assert_eq!(card.error, Some(AuthError::Service));
        assert!(card.next_refresh.is_none());

        card.state = AuthState::SigningIn { started_at_ms: 0 };
        finish(&mut card, Action::SignIn, Err(AuthError::Denied));
        assert!(matches!(card.state, AuthState::NeedsReauth { .. }));
        assert!(card.next_refresh.is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reauth_preserves_state_on_cancel_and_queues_sign_in_behind_a_draining_check() {
        let mut card = Card {
            state: AuthState::NeedsReauth {
                last_email: Some("elias@dwa1.com".into()),
                reason: AuthError::Refresh.message().into(),
            },
            checked: true,
            ..Card::default()
        };
        card.begin_reauth_for_test();
        finish(&mut card, Action::SignIn, Err(AuthError::Cancelled));
        assert_eq!(
            card.state,
            AuthState::NeedsReauth {
                last_email: Some("elias@dwa1.com".into()),
                reason: AuthError::Refresh.message().into(),
            }
        );

        // Clicking sign-in while a cancelled check job is still draining queues it.
        let (sender, result) = mpsc::channel();
        card.job = Some(Job {
            action: Action::Check,
            cancel: Arc::new(AtomicBool::new(true)),
            result,
        });
        assert!(card.start(Action::SignIn, false));
        assert!(card.is_signing_in());
        sender.send(Err(AuthError::Cancelled)).unwrap();
        assert!(card.poll(true, &mut Tx::default()));
        assert!(card.pending_sign_in.is_none());
        assert!(matches!(card.state, AuthState::SigningIn { .. }));
    }
}
