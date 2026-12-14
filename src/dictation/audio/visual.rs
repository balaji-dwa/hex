//! A command-only endpoint. The recognition and event receivers stay with
//! DictationAudio. A lease always closes on the owner that granted it.
use super::*;

static INPUT: Mutex<Option<Sender<Command>>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);

pub(super) fn register(audio: &DictationAudio) {
    *INPUT.lock().unwrap() = Some(audio.commands.clone());
    invalidate();
}

pub(super) fn invalidate() {
    GENERATION.fetch_add(1, Ordering::Release);
}

pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

type Interval = (CaptureInstant, Option<CaptureInstant>);
#[derive(Clone, Default)]
pub(crate) struct Mask(Arc<Mutex<Vec<Interval>>>);

impl Mask {
    pub(super) fn begin(&self, at: CaptureInstant) {
        let mut spans = self.0.lock().unwrap();
        if spans.last().is_none_or(|(_, end)| end.is_some()) {
            spans.push((at, None));
        }
    }

    pub(super) fn end(&self, at: CaptureInstant) {
        if let Some((_, end)) = self.0.lock().unwrap().last_mut() {
            end.get_or_insert(at);
        }
    }

    #[cfg(test)]
    pub(crate) fn interval(&self, start: CaptureInstant, end: CaptureInstant) {
        self.begin(start);
        self.end(end);
    }
    pub(crate) fn spans(&self) -> Vec<Interval> {
        self.0.lock().unwrap().clone()
    }
}

pub(crate) struct Lease {
    owner: Sender<Command>,
    id: Option<CaptureLease>,
}

impl Lease {
    pub(crate) fn open(
        sink: SyncSender<CaptureAudio>,
        since: CaptureInstant,
        mask: Mask,
    ) -> Option<Self> {
        let owner = INPUT.lock().unwrap().clone()?;
        let (reply, rx) = mpsc::sync_channel(1);
        owner
            .send(Command::OpenCaptureSink {
                sink,
                since,
                history: true,
                mask: Some(mask),
                reply,
            })
            .ok()?;
        let id = rx.recv().ok()??;
        Some(Self {
            owner,
            id: Some(id),
        })
    }

    pub(crate) fn close(&mut self, through: CaptureInstant) -> Option<CaptureSinkClosed> {
        let lease = self.id.take()?;
        let (reply, rx) = mpsc::sync_channel(1);
        self.owner
            .send(Command::CloseCaptureSink {
                lease,
                through,
                reply,
            })
            .ok()?;
        rx.recv().ok()?
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.close(CaptureInstant::ZERO);
    }
}
