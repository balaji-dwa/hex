use super::*;

/// Windows: the recording capsule's window is only as large as what it
/// draws, so it follows the capsule: the open panel while the pointer or Stop
/// holds it, and the resting pill once the closing surface has landed.
impl Capsule {
    /// Asks for the window what the capsule shows now needs. A shrink waits
    /// for the surface; growth is taken at once.
    pub(crate) fn fit_recording_window(&mut self) {
        self.ask_recording_window(false);
    }

    /// The surface has landed: a window still larger than what is drawn can
    /// shrink to it now.
    pub(crate) fn settle_recording_window(&mut self) {
        self.ask_recording_window(true);
    }

    fn ask_recording_window(&mut self, at_rest: bool) {
        // A recording an offer opened keeps that window while it records;
        // once capture ends the finished panel sizes its own.
        if matches!(self.state, State::Recording { .. })
            && self.presentation.inherits_offer_window()
        {
            return;
        }
        let Some(want) = self.recording_window_want() else {
            return;
        };
        let Some(resize) = &self.resize else {
            return;
        };
        if let Some(size) = self.recording_window.next(want, at_rest) {
            resize(size);
        }
    }

    /// The window this capsule's surface needs: the pill, the open panel,
    /// the finalizing panel, or the ready panel.
    fn recording_window_want(&self) -> Option<(f32, f32)> {
        match &self.state {
            State::Recording {
                recording: shown,
                hovered,
                stopping,
                ..
            } => Some(recording_window_size(
                (*hovered || *stopping).then(|| foot_height(self)),
                Some(shown),
            )),
            State::Finalizing { .. } => Some(finalizing_window_size()),
            State::Ready { manifest, .. } => Some(ready_window_size(manifest)),
            _ => None,
        }
    }
}
