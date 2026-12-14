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
        motion::{self, Sample},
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
    marked: bool,
}

pub(super) struct ViewTracker {
    geometry: Geometry,
    records: Vec<Record>,
    pub(super) generation: u64,
    registry: RegionRegistry,
    ring: FrameRing,
    trace: Vec<Sample>,
    pub private: bool,
    pub omitted_private: bool,
    dirty: Option<Slot>,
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
            trace: vec![],
            private: false,
            omitted_private: false,
            dirty: None,
            armed: mode == Mode::Walk,
            secure: vec![],
        }
    }
    pub fn escalate(&mut self) {
        self.ring.escalate();
    }
    pub fn marks(&self) -> usize {
        self.registry
            .candidates
            .iter()
            .filter(|c| c.rank == Rank::Mark)
            .count()
            + self.registry.missed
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
            marked: false,
        });
        self.trace.clear();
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
        let Ok(slot) = self.ring.sample(source, v.id, t, &masks) else {
            tracing::warn!(target: "hex::slippy", "Still unavailable, will retry");
            return false;
        };
        if self.armed {
            self.ring.retain_preview(slot);
        } else if v
            .slot
            .is_some_and(|(old, _)| self.ring.changed_since(old, 0.08))
        {
            let scene = v.scene.clone();
            self.boundary(t, scene);
            let next = self.records.last_mut().unwrap();
            self.ring.start_view(slot, next.id);
            next.slot = Some((slot, t));
            return true;
        }
        if !v.marked {
            v.slot = Some((slot, t));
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
        self.trace.clear();
        let job = self.register(start, end, anchor, region, Rank::Mark, pin);
        if job.is_none() {
            self.registry.missed += 1;
        }
        job
    }

    fn implicit_pin(&self) -> Pin {
        let count = self
            .registry
            .candidates
            .iter()
            .filter(|c| c.rank != Rank::Mark)
            .count();
        Pin((MAX_MARKS + count + 1) as u16)
    }

    fn register(
        &mut self,
        start: u64,
        end: u64,
        anchor: [f32; 2],
        region: Region,
        rank: Rank,
        pin: Pin,
    ) -> Option<Job> {
        if start > end
            || self.registry.candidates.len() >= MAX_MARKS
            || self.registry.details.contains_key(&pin)
        {
            return None;
        }
        let job = self.job(anchor, Some(pin), rank == Rank::Motion)?;
        let v = self.records.last_mut()?;
        let (slot, t) = v.slot?;
        if rank != Rank::Mark && (end < t || start < v.start && v.id.0 > 1) {
            return None;
        }
        self.ring.mark(slot, RegionStamp { pin, region }).ok()?;
        v.marked = true;
        if rank == Rank::Mark {
            self.dirty = Some(slot);
        }
        self.registry.candidates.push(Candidate {
            view: v.id,
            pin,
            start,
            end,
            rank,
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
        if let Some(slot) = self.dirty.take() {
            self.ring.preencode(slot);
        }
    }

    pub fn observe(&mut self, t: u64, input: TimedInput) -> Option<Job> {
        let view = self.records.last()?.id;
        let point = input.point;
        if input.event != Event::Move {
            self.trace.clear();
        }
        match input.event {
            Event::Click => self.register(
                t,
                t,
                point,
                Region::Point(self.geometry.pixel(point)),
                Rank::Click,
                self.implicit_pin(),
            ),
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
            Event::Move => {
                if self.trace.len() == 96 {
                    self.trace.remove(0);
                }
                self.trace.push(Sample {
                    view,
                    t,
                    point,
                    event: input.event,
                });
                let g = motion::gestures(&self.trace).pop()?;
                if self.registry.candidates.iter().any(|c| {
                    c.view == view
                        && (c.end >= g.start
                            || (c.rank == Rank::Motion && g.end.saturating_sub(c.end) < 1000))
                }) {
                    return None;
                }
                let p = self.geometry.pixel(g.anchor);
                let region = match g.kind {
                    motion::Kind::Dwell => Region::Dwell(p),
                    motion::Kind::Loop => Region::Loop(p),
                };
                self.trace.clear();
                self.register(
                    g.start,
                    g.end,
                    g.anchor,
                    region,
                    Rank::Motion,
                    self.implicit_pin(),
                )
            }
            _ => None,
        }
    }

    pub fn render(mut self, cutoff: u64) -> Rendered {
        let mut views = vec![];
        let mut timeline = vec![];
        let mut missed = self.registry.missed;
        let last_safe = self.records.iter().rposition(|r| r.slot.is_some());
        for (i, v) in self.records.into_iter().enumerate() {
            timeline.push((v.start, v.id));
            if !v.marked && i != 0 && Some(i) != last_safe {
                continue;
            }
            let Some((slot, t)) = v.slot else { continue };
            if t > cutoff {
                continue;
            }
            let Ok(frame) = self.ring.take(slot) else {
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
            views,
            timeline,
            candidates: self.registry.candidates,
            missed,
            private: self.omitted_private,
        }
    }
}

pub(super) struct Rendered {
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
                .map(|id| {
                    align::align(id, words, transcript.estimated, &self.candidates)
                        .into_iter()
                        .map(|m| m.binding)
                        .collect()
                })
                .unwrap_or_default();
            phrases.push(Phrase {
                at,
                view,
                text: crate::transcription::cjk_spacing::join_pieces(
                    words.iter().map(|w| w.text.as_str()),
                ),
                bindings,
            });
        }
        if phrases.len() <= 1 && !transcript.text.trim().is_empty() {
            if let Some(p) = phrases.first_mut() {
                p.text = transcript.text.clone();
            } else {
                phrases.push(Phrase {
                    at: 0,
                    view: (self.timeline.len() == 1).then_some(first.frame.view),
                    text: transcript.text.clone(),
                    bindings: vec![],
                });
            }
        }
        phrases
    }
}
