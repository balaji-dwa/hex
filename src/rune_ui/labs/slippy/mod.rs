pub(crate) mod capsule;
mod capture_view;
mod dictation_pill;
pub(crate) mod hud;
mod hud_gesture;
mod hud_insets;
mod hud_message;
mod hud_tasks_view;
mod hud_view;
mod pane;
mod shortcut;

#[cfg(test)]
mod tests;

pub(crate) use dictation_pill::offer_dictation;

pub(crate) fn install(app: &mut rune::App<Ui>) {
    dictation_pill::install(app);
    hud::install(app);
}
pub(in crate::rune_ui) use pane::{Data, open_link, poll, view};
pub(crate) use shortcut::{Key, key};

use std::sync::mpsc::{Receiver, TryRecvError};

use rune::{El, Tx, col};
use rune_kit::{Button, ButtonVariant, ControlSize};

use crate::desktop::i18n::tr;
use crate::history::{HistoryEntry, HistoryKind};
use crate::rune_ui::{
    Pane, Ui,
    controls::{self, ButtonKind, METRICS, Paint},
    lists,
};
use crate::slippy::{self, Error, Task};
use crate::team_auth::{AuthError, AuthState};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Access<'a> {
    Active(&'a str),
    NeedsSignIn,
    Hidden,
}

fn is_slippy_email(email: &str) -> bool {
    email
        .rsplit_once('@')
        .is_some_and(|(name, domain)| !name.is_empty() && domain.eq_ignore_ascii_case("dwa1.com"))
}

pub(super) fn access(ui: &Ui) -> Access<'_> {
    if ui.platform.caps.os != crate::rune_ui::platform::Os::Macos
        || !crate::labs::team_auth(&ui.settings)
    {
        return Access::Hidden;
    }
    match &ui.lab_store.team_auth.state {
        AuthState::SignedIn {
            member_sub, email, ..
        } if is_slippy_email(email) => Access::Active(member_sub),
        AuthState::SignedIn { .. } => Access::Hidden,
        _ if ui
            .lab_store
            .team_auth
            .reauth_email()
            .is_some_and(is_slippy_email) =>
        {
            Access::NeedsSignIn
        }
        _ => Access::Hidden,
    }
}

pub(in crate::rune_ui) fn member(ui: &Ui) -> Option<&str> {
    match access(ui) {
        Access::Active(member_sub) => Some(member_sub),
        Access::NeedsSignIn | Access::Hidden => None,
    }
}

pub(in crate::rune_ui) fn needs_sign_in(ui: &Ui) -> bool {
    matches!(access(ui), Access::NeedsSignIn)
}

pub(in crate::rune_ui) fn visible(ui: &Ui) -> bool {
    !matches!(access(ui), Access::Hidden)
}

pub(crate) fn open_pane(ui: &mut Ui, tx: &mut Tx) -> bool {
    if !visible(ui) {
        return false;
    }
    crate::rune_ui::show(ui, crate::rune_ui::Destination::Settings, tx);
    ui.select_pane(Pane::Slippy, tx);
    true
}

/// Whether the capture capsule and the screenshot editor offer Slippy: its
/// worker runs only for a signed-in team member with the lab on.
pub(crate) fn offered() -> bool {
    slippy::active()
}

pub(in crate::rune_ui) fn unread(ui: &Ui) -> bool {
    !ui.lab_store.slippy.snapshot.unread.is_empty()
}

pub(super) fn reauth_view(ui: &Ui, p: Paint) -> El {
    let signing_in = ui.lab_store.team_auth.is_signing_in();
    let reason = if signing_in {
        tr("Finish sign-in in your browser…")
    } else if let AuthState::NeedsReauth { reason, .. } = &ui.lab_store.team_auth.state
        && !reason.is_empty()
    {
        tr(reason)
    } else if let Some(error) = ui.lab_store.team_auth.error() {
        tr(error.message())
    } else {
        tr(AuthError::Refresh.message())
    };
    let action = if signing_in {
        controls::button(
            p,
            "slippy-sign-in-cancel",
            tr("Cancel"),
            ButtonKind::Secondary,
            |ui, _| super::team_auth::cancel(ui),
        )
    } else {
        controls::button(
            p,
            "slippy-sign-in",
            tr("Sign in with Google"),
            ButtonKind::Primary,
            super::team_auth::sign_in,
        )
    };
    col()
        .key("slippy-reauth")
        .grow(1.0)
        .shrink()
        .px(METRICS.gutter)
        .center()
        .pb(METRICS.section_gap * 2.0)
        .child(
            col()
                .key("column")
                .w_full()
                .max_w(METRICS.setup_w)
                .gap(METRICS.section_gap)
                .items_center()
                .child(lists::setup_header(
                    p,
                    Pane::Slippy.icon(),
                    "Slippy",
                    reason,
                ))
                .child(action),
        )
}

pub(crate) const SEND: &str = "Send to Slippy";
pub(crate) const SENT: &str = "Sent to Slippy";
pub(crate) const SENDING: &str = "Sending to Slippy…";
pub(crate) const TRANSCRIPT: &str = "Sends this transcript to Slippy";

/// The screenshot editor's send: `png` and `words`, waiting on Slippy's
/// answer. Runs on the editor's export thread.
pub(crate) fn send_image(origin: slippy::Origin, png: Vec<u8>, words: &str) -> anyhow::Result<()> {
    slippy::send_image(origin, png, words.to_owned())
        .map(|_| ())
        .map_err(|error| anyhow::anyhow!(error.message()))
}

pub(crate) fn result(receiver: &Receiver<Result<Task, Error>>) -> Option<Result<Task, Error>> {
    match receiver.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Disconnected) => Some(Err(Error::Unavailable)),
        Err(TryRecvError::Empty) => None,
    }
}

pub(in crate::rune_ui) fn history_action(ui: &Ui, p: Paint, entry: &HistoryEntry) -> Option<El> {
    if member(ui).is_none()
        || !matches!(
            entry.kind,
            HistoryKind::Dictation | HistoryKind::Send | HistoryKind::Raw
        )
        || entry.final_text.trim().is_empty()
    {
        return None;
    }
    let id = entry.id;
    let words = entry.final_text.clone();
    let progress = ui
        .lab_store
        .slippy
        .history
        .as_ref()
        .filter(|(row, _)| *row == id)
        .map(|(_, status)| status);
    let label = match progress {
        Some(Progress::Pending(_)) => SENDING,
        Some(Progress::Finished(Ok(_), _)) => SENT,
        Some(Progress::Finished(Err(error), _)) => error.message(),
        None => SEND,
    };
    Some(
        Button::new(tr(label))
            .help(tr(TRANSCRIPT))
            .on_press(move |ui: &mut Ui, tx: &mut Tx| {
                if member(ui).is_none()
                    || ui
                        .lab_store
                        .slippy
                        .history
                        .as_ref()
                        .is_some_and(|(_, status)| status.pending())
                {
                    return;
                }
                ui.lab_store.slippy.history = Some((
                    id,
                    Progress::start(
                        slippy::handle().and_then(|handle| handle.dictation(words.clone())),
                    ),
                ));
                tx.wake_after(pane::RESULT_TICK);
            })
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .disabled(progress.is_some_and(Progress::pending))
            .build(p.k)
            .key("row-send-slippy"),
    )
}

enum Progress {
    Pending(Receiver<Result<Task, Error>>),
    Finished(Result<Task, Error>, std::time::Instant),
}

impl Progress {
    fn start(response: Result<Receiver<Result<Task, Error>>, Error>) -> Self {
        match response {
            Ok(receiver) => Self::Pending(receiver),
            Err(error) => Self::Finished(Err(error), std::time::Instant::now()),
        }
    }

    fn pending(&self) -> bool {
        matches!(self, Self::Pending(_))
    }
}

pub(in crate::rune_ui) fn parse_link(url: &url::Url) -> Result<String, String> {
    url.path()
        .strip_prefix('/')
        .filter(|ts| {
            slippy::valid_ts(ts)
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.port().is_none()
        })
        .map(str::to_owned)
        .ok_or_else(|| "the link names no valid Slippy task".into())
}
