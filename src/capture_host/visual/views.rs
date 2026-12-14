use super::{
    probe::{self, Job, Ready, Scene},
    *,
};
use crate::slippy::{
    evidence::Page,
    visual_pack::{Detail, Phrase, View},
};
use scrawl_capture::{
    model::TranscriptData,
    visual::{
        FrameSource, Pin, ViewId,
        align::{self, Candidate, Rank},
        render::{Rect, Region, RegionStamp},
        ring::{FrameRing, Slot},
    },
};
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(super) struct Geometry {
    pub bounds: [f64; 4],
    pub size: [u32; 2],
}
impl Geometry {
    fn scaled(self, x: f64, y: f64) -> [f64; 2] {
        let [l, t, w, h] = self.bounds;
        [
            ((x - l) / w).clamp(0., 1.) * self.size[0] as f64,
            ((y - t) / h).clamp(0., 1.) * self.size[1] as f64,
        ]
    }
    fn pixel(self, [x, y]: [f32; 2]) -> [u32; 2] {
        let [x, y] = self.scaled(x.into(), y.into());
        [
            (x as u32).min(self.size[0] - 1),
            (y as u32).min(self.size[1] - 1),
        ]
    }
    fn mask(self, [x, y, w, h]: [f64; 4]) -> Rect {
        let [l, t] = self.scaled(x, y);
        let [r, b] = self.scaled(x + w, y + h);
        Rect {
            x: l as u32,
            y: t as u32,
            w: (r.ceil() as u32).saturating_sub(l as u32),
            h: (b.ceil() as u32).saturating_sub(t as u32),
        }
    }
    fn masks(self, secure: &[[f64; 4]]) -> Vec<Rect> {
        secure.iter().map(|&r| self.mask(r)).collect()
    }
}

#[derive(Default)]
struct RegionRegistry {
    candidates: Vec<Candidate>,
    details: HashMap<Pin, Detail>,
    missed: usize,
}

struct Record {
    id: ViewId,
    start: u64,
    scene: Scene,
    page: Option<Page>,
    slot: Option<(Slot, u64)>,
    previous: Option<(Slot, u64)>,
    marked: bool,
}

impl Record {
    fn at_cutoff(&self, cutoff: u64) -> Option<Slot> {
        let (slot, t) = self.slot?;
        if t <= cutoff {
            return Some(slot);
        }
        // A periodic still can race delivery of the hardware stop event.
        // Prefer the preceding still, but never substitute an unstamped image.
        if !self.marked
            && let Some((previous, at)) = self.previous
            && at <= cutoff
        {
            return Some(previous);
        }
        (t - cutoff <= 500 && (self.id == ViewId(1) || self.start <= cutoff)).then_some(slot)
    }
}

pub(super) struct ViewTracker {
    geometry: Geometry,
    records: Vec<Record>,
    pub(super) generation: u64,
    registry: RegionRegistry,
    ring: FrameRing,
    pub private: bool,
    pub omitted_private: bool,
    dirty: Option<Slot>,
    closing: Vec<Slot>,
    armed: bool,
    secure: Vec<[f64; 4]>,
}

impl ViewTracker {
    pub fn new(geometry: Geometry, mode: Mode) -> Self {
        Self {
            geometry,
            records: vec![],
            generation: 0,
            registry: RegionRegistry::default(),
            ring: FrameRing::new(mode),
            private: false,
            omitted_private: false,
            dirty: None,
            closing: vec![],
            armed: mode == Mode::Walk,
            secure: vec![],
        }
    }
    pub fn escalate(&mut self) {
        self.ring.escalate();
    }
    pub fn marks(&self) -> usize {
        self.registry.candidates.len() + self.registry.missed
    }
    pub fn activate(&mut self) {
        self.armed = false;
        self.omitted_private = self.private;
    }
    pub fn needs_frame(&self) -> bool {
        !self.private && self.records.last().is_none_or(|r| r.slot.is_none())
    }
    pub fn change(&mut self, at: u64, scene: Option<Scene>) {
        let scene = scene.unwrap_or_else(|| Scene::screen(self.geometry.bounds));
        if self.records.last().is_some_and(|v| v.scene == scene) {
            return;
        }
        self.boundary(at, scene);
    }
    fn boundary(&mut self, at: u64, scene: Scene) {
        if let Some(current) = self.records.last_mut() {
            if let Some((previous, _)) = current.previous.take() {
                self.ring.drop_slot(previous);
            }
            if let Some((slot, _)) = current.slot {
                if self.armed {
                    self.ring.drop_slot(slot);
                } else {
                    // Boundary detection also runs during the final input drain.
                    // Only start speculative encodes from the recording loop.
                    self.closing.push(slot);
                }
            }
        }
        self.dirty = None;
        if self.armed {
            self.records.clear();
        }
        self.secure.clear();
        self.generation += 1;
        self.private = scene.private();
        self.omitted_private |= self.private;
        self.records.push(Record {
            id: ViewId(self.records.len() as u16 + 1),
            start: if self.armed { 0 } else { at },
            scene,
            page: None,
            slot: None,
            previous: None,
            marked: false,
        });
    }
    pub fn job(&self, point: [f32; 2], target: Option<Pin>, speculative: bool) -> Option<Job> {
        let v = self.records.last()?;
        let scene = &v.scene;
        if self.private || !probe::contains(self.geometry.bounds, point) {
            return None;
        }
        Some(Job {
            view: v.id,
            scene_gen: self.generation,
            scene: scene.clone(),
            point,
            target,
            speculative,
        })
    }

    pub fn accept(&mut self, ready: Ready, at: u64) -> bool {
        let Some(v) = self.records.last_mut() else {
            return false;
        };
        if ready.job.scene_gen != self.generation
            || ready.job.view != v.id
            || self.private
            || v.scene != ready.job.scene
        {
            return false;
        }
        if ready.changed {
            let scene = v.scene.clone();
            self.boundary(at, scene);
            return false;
        }
        for rect in ready.secure {
            if self.secure.len() < 64 && !self.secure.contains(&rect) {
                self.secure.push(rect);
            }
        }
        if ready.page.is_some() {
            v.page = ready.page;
        }
        if let Some(pin) = ready.job.target
            && let Some(detail) = self.registry.details.get_mut(&pin)
        {
            detail.element = ready.element;
        }
        true
    }

    pub fn sample(&mut self, source: &mut impl FrameSource, t: u64) -> bool {
        if self.records.is_empty() {
            self.change(t, None);
        }
        if self.private {
            return false;
        }
        let v = self.records.last_mut().unwrap();
        let masks = self.geometry.masks(&self.secure);
        let t = if self.armed { 0 } else { t };
        let Ok(slot) = self
            .ring
            .sample(source, v.id, t, &masks, v.slot.map(|(slot, _)| slot))
        else {
            tracing::warn!(target: "hex::slippy", "Still unavailable, will retry");
            return false;
        };
        if self.armed {
            self.ring.retain_preview(slot);
            v.slot = Some((slot, t));
            return true;
        }
        if v.slot
            .is_some_and(|(old, _)| self.ring.changed_since(old, 0.08))
        {
            let scene = v.scene.clone();
            self.boundary(t, scene);
            let next = self.records.last_mut().unwrap();
            self.ring.start_view(slot, next.id);
            next.slot = Some((slot, t));
            return true;
        }
        if v.marked {
            self.ring.drop_slot(slot);
        } else {
            if let Some((previous, _)) = v.previous.take() {
                self.ring.drop_slot(previous);
            }
            v.previous = v.slot.replace((slot, t));
            if let Some((old, _)) = v.previous {
                self.dirty = (!self.ring.reuse_overview(old, slot)).then_some(slot);
            }
        }
        true
    }

    pub fn mark(
        &mut self,
        source: &mut impl FrameSource,
        pin: Pin,
        start: u64,
        end: u64,
        shape: Shape,
    ) -> Option<Job> {
        if self.needs_frame() {
            self.sample(source, end);
        }
        let (anchor, region) = match shape {
            Shape::Box(a, b) => {
                let [x, y] = self.geometry.pixel(a);
                let [u, v] = self.geometry.pixel(b);
                let anchor = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
                (
                    anchor,
                    Region::Box(Rect {
                        x: x.min(u),
                        y: y.min(v),
                        w: x.abs_diff(u).max(1),
                        h: y.abs_diff(v).max(1),
                    }),
                )
            }
            Shape::Point(p) => (p, Region::Point(self.geometry.pixel(p))),
            Shape::Ink(points) => {
                let mut lo = [f32::INFINITY; 2];
                let mut hi = [f32::NEG_INFINITY; 2];
                for p in &points {
                    for i in 0..2 {
                        lo[i] = lo[i].min(p[i]);
                        hi[i] = hi[i].max(p[i]);
                    }
                }
                let anchor = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5];
                (
                    anchor,
                    Region::Ink(points.into_iter().map(|p| self.geometry.pixel(p)).collect()),
                )
            }
        };
        let job = self.register(start, end, anchor, region, pin);
        if job.is_none() {
            self.registry.missed += 1;
        }
        job
    }

    fn register(
        &mut self,
        start: u64,
        end: u64,
        anchor: [f32; 2],
        region: Region,
        pin: Pin,
    ) -> Option<Job> {
        if start > end
            || self.registry.candidates.len() >= MAX_MARKS
            || self.registry.details.contains_key(&pin)
        {
            return None;
        }
        let job = self.job(anchor, Some(pin), false)?;
        let v = self.records.last_mut()?;
        let (slot, _) = v.slot?;
        self.ring.mark(slot, RegionStamp { pin, region }).ok()?;
        if let Some((previous, _)) = v.previous.take() {
            self.ring.drop_slot(previous);
        }
        v.marked = true;
        self.dirty = Some(slot);
        self.registry.candidates.push(Candidate {
            view: v.id,
            pin,
            start,
            end,
            rank: Rank::Mark,
        });
        self.registry.details.insert(
            pin,
            Detail {
                start,
                end,
                element: None,
            },
        );
        Some(job)
    }

    pub fn warm(&mut self) {
        for slot in self.closing.drain(..) {
            self.ring.seal(slot);
        }
        if let Some(slot) = self.dirty.take() {
            self.ring.preencode(slot);
        }
    }

    pub fn observe(&mut self, t: u64, input: TimedInput) -> Option<Job> {
        // Only explicit marks have pin IDs. A click can refresh page
        // metadata, but must never freeze the current still or bind speech.
        match input.event {
            Event::Click => self.job(input.point, None, true),
            Event::Scroll | Event::Typing => {
                let current = self.records.last_mut()?;
                if current.slot.is_some() {
                    let scene = current.scene.clone();
                    self.boundary(t, scene);
                } else {
                    // Invalidate an outstanding first probe without adding
                    // an empty timeline entry for every scroll event.
                    self.generation += 1;
                    current.page = None;
                }
                None
            }
            _ => None,
        }
    }

    pub fn render(mut self, cutoff: u64) -> Rendered {
        let mut views = vec![];
        let mut selected = Vec::new();
        let mut timeline = vec![];
        let mut missed = self.registry.missed;
        let last_safe = self
            .records
            .iter()
            .rposition(|r| r.at_cutoff(cutoff).is_some());
        for (i, v) in self.records.into_iter().enumerate() {
            timeline.push((v.start, v.id));
            if !v.marked && i != 0 && Some(i) != last_safe {
                continue;
            }
            let Some(slot) = v.at_cutoff(cutoff) else {
                continue;
            };
            selected.push((v, slot));
        }
        let slots = selected.iter().map(|(_, slot)| *slot).collect::<Vec<_>>();
        let (frames, encode_hits) = self.ring.take_many(&slots);
        for ((v, _), frame) in selected.into_iter().zip(frames) {
            let Ok(frame) = frame else {
                missed += usize::from(v.marked);
                continue;
            };
            let details = frame
                .marks
                .iter()
                .filter_map(|m| self.registry.details.remove(&m.pin).map(|d| (m.pin, d)))
                .collect();
            views.push(View {
                frame,
                app: v.scene.app,
                page: v.page,
                details,
            });
        }
        Rendered {
            encode_hits,
            encode_misses: slots.len() - encode_hits,
            views,
            timeline,
            candidates: self.registry.candidates,
            missed,
            private: self.omitted_private,
        }
    }
}

pub(super) struct Rendered {
    pub encode_hits: usize,
    pub encode_misses: usize,
    pub views: Vec<View>,
    timeline: Vec<(u64, ViewId)>,
    candidates: Vec<Candidate>,
    pub missed: usize,
    pub private: bool,
}
impl Rendered {
    pub fn phrases(&self, transcript: &TranscriptData) -> Vec<Phrase> {
        let Some(first) = self.views.first() else {
            return vec![];
        };
        let view_at = |t| {
            self.timeline
                .iter()
                .rev()
                .find(|(at, _)| *at <= t)
                .map(|(_, id)| *id)
        };
        let mut phrases = vec![];
        for words in transcript
            .words
            .chunk_by(|a, b| view_at(a.t0) == view_at(b.t0))
        {
            let at = words[0].t0;
            let view = view_at(at).filter(|id| self.views.iter().any(|v| v.frame.view == *id));
            let bindings = view
                .map(|id| align::align(id, words, transcript.estimated, &self.candidates))
                .unwrap_or_default();
            phrases.push(Phrase {
                at,
                view,
                words: words.iter().map(|w| w.text.trim().to_owned()).collect(),
                bindings,
            });
        }
        if phrases.len() <= 1 && !transcript.text.trim().is_empty() {
            if let Some(p) = phrases.first_mut() {
                if p.bindings.is_empty() {
                    p.words = vec![transcript.text.clone()];
                }
            } else {
                phrases.push(Phrase {
                    at: 0,
                    view: (self.timeline.len() == 1).then_some(first.frame.view),
                    words: vec![transcript.text.clone()],
                    bindings: vec![],
                });
            }
        }
        phrases
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scrawl_capture::model::RgbaFrame;

    struct Still;
    impl FrameSource for Still {
        fn frame(&mut self, ms: u64) -> Option<RgbaFrame> {
            Some(RgbaFrame::new(ms, 64, 36, vec![255; 64 * 36 * 4]))
        }
    }

    #[test]
    fn stable_views_are_warm_and_uncached_views_render_in_order() {
        let geometry = Geometry {
            bounds: [0., 0., 64., 36.],
            size: [64, 36],
        };
        let mut tracker = ViewTracker::new(geometry, Mode::Hold);
        for ms in [1, 351, 701] {
            tracker.sample(&mut Still, ms);
            tracker.warm();
        }
        tracker.change(800, Some(super::super::tests::scene("Next")));
        tracker.warm();
        let result = tracker.render(801);
        assert_eq!((result.encode_hits, result.encode_misses), (1, 0));
        assert_eq!(result.views[0].frame.t_ms, 701);

        let mut tracker = ViewTracker::new(geometry, Mode::Hold);
        for (index, ms) in [10, 20, 30].into_iter().enumerate() {
            tracker.change(
                ms,
                Some(super::super::tests::scene(&format!("App {index}"))),
            );
            tracker.sample(&mut Still, ms);
            tracker
                .mark(
                    &mut Still,
                    Pin(index as u16 + 1),
                    ms,
                    ms,
                    Shape::Point([8., 8.]),
                )
                .unwrap();
        }
        let result = tracker.render(50);
        assert_eq!((result.encode_hits, result.encode_misses), (0, 3));
        assert_eq!(
            result
                .views
                .iter()
                .map(|v| v.frame.t_ms)
                .collect::<Vec<_>>(),
            [10, 20, 30]
        );
    }

    #[test]
    fn late_periodic_still_prefers_the_last_frame_before_key_up_and_bounds_the_fallback() {
        let tracker = || {
            ViewTracker::new(
                Geometry {
                    bounds: [0., 0., 64., 36.],
                    size: [64, 36],
                },
                Mode::Hold,
            )
        };
        let mut views = tracker();
        for t in [40, 650, 1005] {
            assert!(views.sample(&mut Still, t));
        }
        assert_eq!(views.render(1000).views[0].frame.t_ms, 650);
        for (ms, expected) in [(1005, 1), (1500, 1), (1501, 0)] {
            let mut views = tracker();
            assert!(views.sample(&mut Still, ms));
            assert_eq!(views.render(1000).views.len(), expected);
        }
    }
}
