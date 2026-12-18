use rune::El;

use super::super::Ui;
use super::super::controls::Paint;
use crate::desktop::i18n::{tr, tr_fill};

/// How long the microphone stays open after a dictation before it is
/// released. Five choices no longer fit a segmented control on a half-width
/// card, so the choice opens in a menu.
pub(super) fn keep_microphone_open_for(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    use crate::app_settings::KEEP_MICROPHONE_OPEN_SECONDS;
    let labels: Vec<String> = KEEP_MICROPHONE_OPEN_SECONDS
        .iter()
        .map(|seconds| match *seconds {
            0..=59 => tr_fill("{} s", &seconds.to_string()),
            _ => tr_fill("{} min", &(seconds / 60).to_string()),
        })
        .collect();
    let selected = KEEP_MICROPHONE_OPEN_SECONDS
        .iter()
        .position(|seconds| *seconds == ui.settings.labs.keep_microphone_open_seconds)
        .unwrap_or(1);
    super::super::general::quiet_select(
        ui,
        p,
        super::super::Menu::Pick("keep-microphone-open"),
        "keep-microphone-open-seconds".to_owned(),
        tr("Keep open for"),
        labels,
        selected,
        |ui, index| {
            let seconds = KEEP_MICROPHONE_OPEN_SECONDS[index];
            ui.update(|settings| settings.labs.keep_microphone_open_seconds = seconds);
        },
        layer,
    )
}
