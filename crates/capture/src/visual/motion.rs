//! Fresh pointer observations in display points. The host inserts a boundary
//! for every non-motion event, including the start and end of deliberate ink.
use super::ViewId;
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Move,
    Drag,
    Click,
    Draw,
    Typing,
    Scroll,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub view: ViewId,
    pub t: u64,
    pub point: [f32; 2],
    pub event: Event,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dwell,
    Loop,
}

#[derive(Clone, Copy, Debug)]
pub struct Gesture {
    pub view: ViewId,
    pub start: u64,
    pub end: u64,
    pub anchor: [f32; 2],
    pub kind: Kind,
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn center(run: &[Sample]) -> [f32; 2] {
    let mut sum = [0_f64; 2];
    for s in run {
        sum[0] += s.point[0] as f64;
        sum[1] += s.point[1] as f64;
    }
    sum.map(|x| (x / run.len() as f64) as f32)
}

fn circle(run: &[Sample]) -> Option<[f32; 2]> {
    let anchor = center(run);
    let radius = run
        .iter()
        .map(|s| distance(s.point, anchor))
        .fold(0., f32::max);
    if !(35.0..=160.0).contains(&radius) || distance(run[0].point, run.last()?.point) > radius * 0.5
    {
        return None;
    }
    let angle = |s: &Sample| (s.point[1] - anchor[1]).atan2(s.point[0] - anchor[0]);
    let turn = run
        .windows(2)
        .map(|p| (angle(&p[1]) - angle(&p[0]) + PI).rem_euclid(TAU) - PI)
        .sum::<f32>();
    (turn.abs() > 5.5).then_some(anchor)
}

fn detect(mut trace: &[Sample], out: &mut Vec<Gesture>) {
    while let Some(first) = trace.first() {
        let mut dwell = None;
        let mut looped = None;
        let mut farthest = 0_f32;
        for (i, s) in trace.iter().enumerate().skip(1) {
            // Keep the prototype's 900 ms search window for a turn. A
            // sustained dwell can continue indefinitely with fresh samples.
            if s.t - first.t > 900 && i >= 8 {
                break;
            }
            let run = &trace[..=i];
            let d = distance(first.point, s.point);
            farthest = farthest.max(d);
            if farthest > 320. {
                break;
            }
            if farthest <= 42. && s.t - first.t >= 150 {
                let anchor = center(run);
                if run.iter().all(|s| distance(s.point, anchor) <= 21.) {
                    dwell = Some((i, anchor, Kind::Dwell));
                }
            }
            if i >= 7
                && farthest >= 35.
                && d <= 80.
                && let Some(anchor) = circle(run)
            {
                looped = Some((i, anchor, Kind::Loop));
                break;
            }
        }
        if let Some((mut i, anchor, kind)) = looped.or(dwell) {
            if kind == Kind::Dwell {
                while trace
                    .get(i + 1)
                    .is_some_and(|p| distance(anchor, p.point) <= 21.)
                {
                    i += 1;
                }
            }
            out.push(Gesture {
                view: first.view,
                start: first.t,
                end: trace[i].t,
                anchor,
                kind,
            });
            trace = &trace[i + 1..];
        } else {
            trace = &trace[1..];
        }
    }
}

pub fn gestures(samples: &[Sample]) -> Vec<Gesture> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, s) in samples.iter().enumerate() {
        let split = s.event != Event::Move || !s.point.iter().all(|x| x.is_finite());
        if split
            || (i > start
                && (samples[i - 1].view != s.view
                    || !matches!(s.t.checked_sub(samples[i - 1].t), Some(0..=230))))
        {
            detect(&samples[start..i], &mut out);
            start = i + usize::from(split);
        }
    }
    detect(&samples[start..], &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_samples_drags_drawing_and_views_never_form_dwells() {
        let sample = |t, event| Sample {
            t,
            point: [10., 20.],
            event,
            view: ViewId(1),
        };
        let a = sample(0, Event::Move);
        let b = sample(150, Event::Move);
        assert_eq!(gestures(&[a, b]).len(), 1);
        for boundary in [
            Event::Drag,
            Event::Click,
            Event::Draw,
            Event::Typing,
            Event::Scroll,
        ] {
            assert!(gestures(&[a, sample(75, boundary), b]).is_empty());
        }
        assert!(gestures(&[a, sample(231, Event::Move)]).is_empty());
        assert!(
            gestures(&[
                a,
                Sample {
                    view: ViewId(2),
                    ..b
                }
            ])
            .is_empty()
        );
    }
}
