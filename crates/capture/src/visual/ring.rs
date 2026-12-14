use super::{
    FrameSource, Mode, ViewId,
    encode::{self, Images, MAX_EDGE},
    render::{Rect, RegionStamp, mask_secure_fields},
};
use crate::{
    keyframes::{THUMB_PIXELS, luma_thumbnail, thumbnail_diff},
    model::RgbaFrame,
};
use anyhow::{Context, Result, ensure};
use std::collections::VecDeque;

pub const SLOT_BYTES: usize = 17_000_000;
pub const CACHE_BYTES: usize = 16 << 20;
const HISTORY: usize = 600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Slot(u64);

struct Raw {
    slot: Slot,
    view: ViewId,
    frame: RgbaFrame,
    marks: Vec<RegionStamp>,
}

pub struct PreparedFrame {
    pub view: ViewId,
    pub t_ms: u64,
    pub images: Images,
    pub marks: Vec<RegionStamp>,
    pub size: [u32; 2],
}

impl Raw {
    fn prepare(self) -> Result<PreparedFrame> {
        Ok(PreparedFrame {
            view: self.view,
            t_ms: self.frame.t_ms,
            size: [self.frame.width, self.frame.height],
            images: encode::render(&self.frame, &self.marks)?,
            marks: self.marks,
        })
    }
}

/// Owns all frame storage. Only detached slots may be encoded in parallel.
pub struct FrameRing {
    capacity: usize,
    next: u64,
    raw: VecDeque<Raw>,
    history: VecDeque<(Slot, Box<[f32; THUMB_PIXELS]>)>,
    cache: VecDeque<(Slot, PreparedFrame)>,
    cached_bytes: usize,
}

impl FrameRing {
    pub fn new(mode: Mode) -> Self {
        Self {
            capacity: if mode == Mode::Hold { 6 } else { 8 },
            next: 0,
            raw: VecDeque::new(),
            history: VecDeque::new(),
            cache: VecDeque::new(),
            cached_bytes: 0,
        }
    }

    pub fn escalate(&mut self) {
        self.capacity = 8;
    }

    /// Assign the just-sampled frame to the boundary its pixels revealed.
    pub fn start_view(&mut self, slot: Slot, view: ViewId) {
        if let Some(raw) = self.raw.back_mut().filter(|r| r.slot == slot) {
            raw.view = view;
        }
    }

    /// An armed walkthrough only needs its latest preview. Never encode
    /// or evict idle previews into the active take's cache.
    pub fn retain_preview(&mut self, slot: Slot) {
        self.raw.retain(|r| r.slot == slot);
        self.history.retain(|(id, _)| *id == slot);
    }

    /// Unknown history is a boundary. Never assume an expired frame is safe.
    pub fn changed_since(&self, slot: Slot, threshold: f32) -> bool {
        let Some(i) = self.history.iter().position(|(id, _)| *id == slot) else {
            return true;
        };
        let reference = &self.history[i].1;
        self.history
            .iter()
            .skip(i + 1)
            .any(|(_, thumb)| thumbnail_diff(reference, thumb) >= threshold)
    }

    pub fn mark(&mut self, slot: Slot, stamp: RegionStamp) -> Result<()> {
        let raw = self
            .raw
            .iter_mut()
            .find(|r| r.slot == slot)
            .context("frame already sealed")?;
        raw.marks.push(stamp);
        self.invalidate(slot);
        Ok(())
    }

    fn invalidate(&mut self, slot: Slot) {
        if let Some(i) = self.cache.iter().position(|(id, _)| *id == slot) {
            self.cached_bytes -= self.cache.remove(i).unwrap().1.images.bytes();
        }
    }

    /// The tracker no longer needs these pixels, even for a late stop.
    /// Keep the small luma history for intervening-change checks.
    pub fn drop_slot(&mut self, slot: Slot) {
        self.raw.retain(|raw| raw.slot != slot);
        self.invalidate(slot);
    }

    /// Reuse a settled overview only for pixel-identical masked samples.
    /// The previous timestamp remains available for a late stop.
    pub fn reuse_overview(&mut self, old: Slot, new: Slot) -> bool {
        let Some((id, prepared)) = self.cache.iter_mut().find(|(id, _)| *id == old) else {
            return false;
        };
        let Some(before) = self.raw.iter().find(|r| r.slot == old) else {
            return false;
        };
        let Some(after) = self.raw.back().filter(|r| r.slot == new) else {
            return false;
        };
        if !prepared.marks.is_empty()
            || !after.marks.is_empty()
            || before.view != after.view
            || before.frame.width != after.frame.width
            || before.frame.height != after.frame.height
            || before.frame.rgba != after.frame.rgba
        {
            return false;
        }
        *id = new;
        prepared.t_ms = after.frame.t_ms;
        self.raw.back_mut().unwrap().frame.rgba = before.frame.rgba.clone();
        true
    }

    /// Once a view closes no more marks can invalidate its prepared images.
    pub fn seal(&mut self, slot: Slot) {
        self.preencode(slot);
        if self.cache.iter().any(|(id, _)| *id == slot) {
            self.raw.retain(|raw| raw.slot != slot);
        }
    }

    /// Warm the bounded cache without closing the slot to later marks.
    /// RgbaFrame clones share their backing allocation.
    pub fn preencode(&mut self, slot: Slot) {
        if self.cache.iter().any(|(id, _)| *id == slot) {
            return;
        }
        let Some(raw) = self.raw.iter().find(|r| r.slot == slot) else {
            return;
        };
        let Ok(prepared) = (Raw {
            slot,
            view: raw.view,
            frame: raw.frame.clone(),
            marks: raw.marks.clone(),
        })
        .prepare() else {
            return;
        };
        let needed = prepared.images.bytes();
        if needed <= CACHE_BYTES - self.cached_bytes {
            self.cached_bytes += needed;
            self.cache.push_back((slot, prepared));
        }
    }

    /// Reserve before asking SCK for pixels. Never lose an existing mark to
    /// make room for speculative sampling, even on encoder/cache failure.
    fn reserve(&mut self, keep_raw: Option<Slot>) -> Result<()> {
        if self.raw.len() < self.capacity {
            return Ok(());
        }
        // Protect the original still only while it is actually retained.
        // After drop_slot, the front of the deque is an ordinary candidate.
        let index = (0..self.raw.len() - 1)
            .filter(|&i| self.raw[i].slot != Slot(0) && Some(self.raw[i].slot) != keep_raw)
            .min_by_key(|&i| !self.raw[i].marks.is_empty())
            .context("no evictable frame")?;
        let raw = self.raw.remove(index).unwrap();
        if self.cache.iter().any(|(slot, _)| *slot == raw.slot) {
            return Ok(());
        }
        let pinned = !raw.marks.is_empty();
        let slot = raw.slot;
        let backup = pinned.then(|| Raw {
            slot,
            view: raw.view,
            frame: raw.frame.clone(),
            marks: raw.marks.clone(),
        });
        let prepared = raw.prepare();
        let needed = prepared.as_ref().map_or(usize::MAX, |p| p.images.bytes());
        while needed > CACHE_BYTES - self.cached_bytes {
            let Some(i) = self.cache.iter().position(|(_, p)| p.marks.is_empty()) else {
                break;
            };
            self.cached_bytes -= self.cache.remove(i).unwrap().1.images.bytes();
        }
        if let Ok(frame) = prepared
            && needed <= CACHE_BYTES - self.cached_bytes
        {
            self.cached_bytes += needed;
            self.cache.push_back((slot, frame));
        } else if let Some(raw) = backup {
            self.raw.insert(index, raw);
            anyhow::bail!("marked frame cache full");
        }
        Ok(())
    }

    /// Masks and marks use the sampled source's native pixel coordinates.
    pub fn sample(
        &mut self,
        source: &mut impl FrameSource,
        view: ViewId,
        t_ms: u64,
        masks: &[Rect],
        keep_raw: Option<Slot>,
    ) -> Result<Slot> {
        self.reserve(keep_raw)?;
        let mut frame = source.frame(t_ms).context("display unavailable")?;
        ensure!(
            frame.width.min(frame.height) > 0
                && frame.width.max(frame.height) <= MAX_EDGE
                && frame.rgba.len() <= SLOT_BYTES
                && frame.rgba.len() == (frame.width * frame.height * 4) as usize,
            "source exceeded frame limits"
        );
        mask_secure_fields(&mut frame, masks);
        let slot = Slot(self.next);
        self.next += 1;
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history
            .push_back((slot, Box::new(luma_thumbnail(&frame))));
        self.raw.push_back(Raw {
            slot,
            view,
            frame,
            marks: Vec::new(),
        });
        Ok(slot)
    }

    /// Resolve hits immediately and encode misses in pairs. Each raw frame
    /// may itself have a crop worker. Keep output in timeline order.
    pub fn take_many(&mut self, slots: &[Slot]) -> (Vec<Result<PreparedFrame>>, usize) {
        let mut pending = VecDeque::new();
        let mut results = Vec::with_capacity(slots.len());
        let mut hits = 0;
        for &slot in slots {
            if self.cache.iter().any(|(id, _)| *id == slot) {
                hits += 1;
                results.push(Some(self.take(slot)));
            } else {
                if let Some(i) = self.raw.iter().position(|r| r.slot == slot) {
                    pending.push_back((results.len(), self.raw.remove(i).unwrap()));
                }
                results.push(None);
            }
        }
        while let Some((i, first)) = pending.pop_front() {
            if let Some((j, second)) = pending.pop_front() {
                std::thread::scope(|scope| {
                    let branch = scope.spawn(move || first.prepare());
                    results[j] = Some(second.prepare());
                    results[i] = Some(branch.join().unwrap());
                });
            } else {
                results[i] = Some(first.prepare());
            }
        }
        (
            results
                .into_iter()
                .map(|frame| frame.context("frame expired")?)
                .collect(),
            hits,
        )
    }

    /// Consume exactly the requested slot, never a later substitute.
    pub fn take(&mut self, slot: Slot) -> Result<PreparedFrame> {
        if let Some(i) = self.cache.iter().position(|(id, _)| *id == slot) {
            self.raw.retain(|r| r.slot != slot);
            let frame = self.cache.remove(i).unwrap().1;
            self.cached_bytes -= frame.images.bytes();
            return Ok(frame);
        }
        let i = self
            .raw
            .iter()
            .position(|r| r.slot == slot)
            .context("frame expired")?;
        self.raw.remove(i).unwrap().prepare()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Pin, render::Region};
    use super::*;
    struct Fake;
    impl FrameSource for Fake {
        fn frame(&mut self, t: u64) -> Option<RgbaFrame> {
            Some(RgbaFrame::new(
                t,
                64,
                36,
                vec![if t == 2 { 255 } else { 0 }; 64 * 36 * 4],
            ))
        }
    }
    #[test]
    fn dropped_samples_never_enter_the_encoder_or_displace_live_frames() {
        let mut ring = FrameRing::new(Mode::Hold);
        let first = ring.sample(&mut Fake, ViewId(1), 0, &[], None).unwrap();
        ring.preencode(first);
        ring.drop_slot(first);
        assert_eq!(ring.cached_bytes, 0);
        for t in 1..30 {
            let slot = ring.sample(&mut Fake, ViewId(1), t, &[], None).unwrap();
            ring.drop_slot(slot);
            assert!(ring.raw.is_empty() && ring.cache.is_empty());
        }
        for t in 30..37 {
            ring.sample(&mut Fake, ViewId(2), t, &[], None).unwrap();
        }
        assert_eq!(ring.raw.front().unwrap().slot, Slot(31));
        assert!(ring.take(first).is_err());
    }

    #[test]
    fn parallel_misses_preserve_slot_order_among_hits() {
        let mut ring = FrameRing::new(Mode::Hold);
        let slots: Vec<_> = (1..=4)
            .map(|t| {
                ring.sample(&mut Fake, ViewId(t as u16), t, &[], None)
                    .unwrap()
            })
            .collect();
        ring.seal(slots[1]);
        let (frames, hits) = ring.take_many(&slots);
        assert_eq!(hits, 1);
        assert_eq!(
            frames
                .into_iter()
                .map(|f| f.unwrap().t_ms)
                .collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert!(ring.cache.is_empty() && ring.raw.is_empty());
    }

    #[test]
    fn full_ring_never_seals_the_active_marked_slot() {
        let mut ring = FrameRing::new(Mode::Hold);
        let stamp = |id| RegionStamp {
            pin: Pin(id),
            region: Region::Point([5, 5]),
        };
        for t in 0..6 {
            let slot = ring.sample(&mut Fake, ViewId(1), t, &[], None).unwrap();
            ring.mark(slot, stamp(t as u16 + 1)).unwrap();
        }
        let active = Slot(1);
        ring.preencode(active);
        for t in 6..20 {
            ring.sample(&mut Fake, ViewId(1), t, &[], Some(active))
                .unwrap();
            assert_eq!(ring.raw.len(), 6);
        }
        ring.mark(active, stamp(7)).unwrap();
        assert_eq!(ring.take(active).unwrap().marks.len(), 2);
    }

    #[test]
    fn bounded_history_retains_initial_latest_marks_and_intervening_change() {
        let mut ring = FrameRing::new(Mode::Hold);
        for t in 0..605 {
            if t == 10 {
                ring.escalate();
            }
            let slot = ring.sample(&mut Fake, ViewId(1), t, &[], None).unwrap();
            if (1..12).contains(&t) {
                ring.mark(
                    slot,
                    RegionStamp {
                        pin: Pin(t as u16),
                        region: Region::Point([5, 5]),
                    },
                )
                .unwrap();
            }
            assert!(ring.raw.len() <= if t < 10 { 6 } else { 8 });
            if t == 1 {
                assert!(!ring.changed_since(Slot(0), 0.08));
            }
            if t == 3 {
                assert!(ring.changed_since(Slot(0), 0.08));
            }
        }
        assert_eq!(ring.history.len(), 600);
        assert!(ring.cached_bytes <= CACHE_BYTES);
        assert_eq!(ring.raw.front().unwrap().slot, Slot(0));
        assert_eq!(ring.raw.back().unwrap().slot, Slot(604));
        let pinned = ring.take(Slot(1)).unwrap();
        assert_eq!(pinned.images.crops[0].0, [Pin(1)]);
        assert!(ring.take(Slot(1)).is_err());
        for size in [(5120, 2880), (4096, 4096), (1440, 3200)] {
            let (w, h) = encode::fit(size.0, size.1, MAX_EDGE, SLOT_BYTES);
            assert!(w.max(h) <= 2560 && w * h * 4 <= 17_000_000);
        }
    }
}
