//! Match within a single verified view. The caller keeps the pin registry,
//! including deliberate marks that don't have a corresponding spoken cue.
use super::{Pin, ViewId};
use crate::{keyframes::spoken_cue, model::WordTiming, transcribe::SENTENCE_END};
use std::cmp::Reverse;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    Mark,
    Click,
    Motion,
}

#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub view: ViewId,
    pub start: u64,
    pub end: u64,
    pub pin: Pin,
    pub rank: Rank,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binding {
    Bound(Pin),
    Low(Pin),
    Either(Pin, Pin),
    Unbound,
}

#[derive(Clone, Copy, Debug)]
pub struct Match {
    pub word: usize,
    pub binding: Binding,
}

struct Cue {
    word: usize,
    at: u64,
    start: u64,
    end: u64,
    weak: bool,
}

fn clauses(words: &[WordTiming]) -> (Vec<Cue>, bool) {
    let mut cues = Vec::new();
    let mut start = 0;
    let mut merged = false;
    for (i, word) in words.iter().enumerate() {
        let text = word
            .text
            .trim_end_matches(['"', '\'', '”', '’', ')', ']', ' ']);
        if !text.ends_with(SENTENCE_END)
            && !text.ends_with([',', '，'])
            && words
                .get(i + 1)
                .is_some_and(|next| next.t0.saturating_sub(word.t1) < 1500)
        {
            continue;
        }
        let mut strong = 0;
        for (j, w) in words[start..=i].iter().enumerate() {
            let weak = w
                .text
                .trim_matches(|c: char| !c.is_alphanumeric())
                .eq_ignore_ascii_case("it");
            let token = spoken_cue(&w.text).map(|(token, _, _)| token);
            if !weak && matches!(token, None | Some("look" | "see" | "watch" | "now")) {
                continue;
            }
            let weak = weak || token == Some("that");
            strong += usize::from(!weak);
            cues.push(Cue {
                word: start + j,
                at: w.t0,
                start: words[start].t0,
                end: word.t1,
                weak,
            });
        }
        merged |= strong > 1;
        start = i + 1;
    }
    (cues, merged)
}

type Cost = (Rank, u64, u64);
fn cost(c: &Cue, p: &Candidate, global: bool) -> Option<Cost> {
    if global || c.weak {
        let active = p.start <= c.at && c.at <= p.end;
        if !active && !(c.at.saturating_sub(800)..=c.at.saturating_add(300)).contains(&p.end) {
            return None;
        }
        Some((p.rank, 0, p.end.abs_diff(c.at.saturating_sub(250))))
    } else {
        let before = c.start.saturating_sub(p.end);
        let after = p.start.saturating_sub(c.end);
        (before <= 700 && after <= 200).then(|| {
            (
                p.rank,
                before + after,
                p.end.abs_diff(c.start.midpoint(c.end)),
            )
        })
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Score {
    matches: usize,
    rank: Reverse<usize>,
    distance: Reverse<u64>,
}

/// Store one backtracking decision per cell and only two rows of scores.
fn ordered(cues: &[&Cue], pool: &[Candidate]) -> Vec<Option<usize>> {
    enum Step {
        SkipCue,
        SkipPin,
        Pair,
    }
    let n = pool.len();
    let mut steps = Vec::with_capacity(cues.len() * n);
    let mut prev = vec![Score::default(); n + 1];
    let mut row = prev.clone();
    for cue in cues {
        for (j, p) in pool.iter().enumerate() {
            let (mut best, mut step) = if prev[j + 1] >= row[j] {
                (prev[j + 1], Step::SkipCue)
            } else {
                (row[j], Step::SkipPin)
            };
            if let Some((rank, _, distance)) = cost(cue, p, true) {
                let mut score = prev[j];
                score.matches += 1;
                score.rank.0 += rank as usize;
                score.distance.0 += distance;
                if score > best {
                    best = score;
                    step = Step::Pair;
                }
            }
            row[j + 1] = best;
            steps.push(step);
        }
        std::mem::swap(&mut prev, &mut row);
    }
    let (mut i, mut j) = (cues.len(), n);
    let mut pairs = vec![None; i];
    while i > 0 && j > 0 {
        match steps[(i - 1) * n + j - 1] {
            Step::SkipCue => i -= 1,
            Step::SkipPin => j -= 1,
            Step::Pair => {
                i -= 1;
                j -= 1;
                pairs[i] = Some(j);
            }
        }
    }
    pairs
}

fn credible(cues: &[&Cue], pool: &[Candidate]) -> Vec<Option<usize>> {
    let mut from = 0;
    cues.iter()
        .map(|cue| {
            let pair = (from..pool.len())
                .filter_map(|i| cost(cue, &pool[i], false).map(|score| (score, i)))
                .min()?
                .1;
            from = pair + 1;
            Some(pair)
        })
        .collect()
}

fn resolve(
    cue: &Cue,
    pool: &[Candidate],
    index: usize,
    range: std::ops::Range<usize>,
    global: bool,
) -> Binding {
    let p = pool[index];
    let (rank, gap, delta) = cost(cue, &p, global).unwrap();
    if let Some((_, other)) = range
        .filter(|&j| j != index)
        .filter_map(|j| {
            let (r, g, d) = cost(cue, &pool[j], global)?;
            (r == rank && g.abs_diff(gap) <= 80 && d.abs_diff(delta) <= 80)
                .then_some((d.abs_diff(delta), pool[j].pin))
        })
        .min()
    {
        return Binding::Either(p.pin, other);
    }
    if cue.weak {
        Binding::Low(p.pin)
    } else {
        Binding::Bound(p.pin)
    }
}

/// Words must be the chronological slice belonging to this view. Pin IDs
/// are permanent. A weak pronoun cannot consume a later strong cue's target.
pub fn align(
    view: ViewId,
    words: &[WordTiming],
    estimated: bool,
    candidates: &[Candidate],
) -> Vec<Match> {
    let (cues, merged) = clauses(words);
    let mut pool: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|p| {
            p.view == view
                && p.start <= p.end
                && !(p.rank == Rank::Motion
                    && candidates.iter().any(|m| {
                        m.view == view
                            && m.rank == Rank::Mark
                            && m.start <= p.end
                            && m.end >= p.start
                    }))
        })
        .collect();
    pool.sort_by_key(|p| (p.end, p.start, p.pin));
    let rapid = pool.windows(2).any(|p| p[1].end - p[0].end < 700);
    let global = estimated || merged || rapid;
    let strong: Vec<_> = cues.iter().filter(|c| !c.weak).collect();
    let pairs = if global {
        ordered(&strong, &pool)
    } else {
        credible(&strong, &pool)
    };
    let mut used = vec![false; pool.len()];
    let mut matches = Vec::new();
    let mut from = 0;
    for (i, cue) in strong.iter().enumerate() {
        let binding = if let Some(j) = pairs[i] {
            let until = pairs[i + 1..]
                .iter()
                .flatten()
                .next()
                .copied()
                .unwrap_or(pool.len());
            let binding = resolve(cue, &pool, j, from..until, global);
            from = j + 1;
            used[j] = true;
            if let Binding::Either(_, b) = binding
                && let Some(k) = pool.iter().position(|p| p.pin == b)
            {
                used[k] = true;
            }
            binding
        } else {
            Binding::Unbound
        };
        matches.push(Match {
            word: cue.word,
            binding,
        });
    }
    let mut lower = 0;
    for cue in cues.iter().filter(|c| c.weak) {
        // Direct weak-gesture matches must also respect the global order.
        let mut upper = pool.len();
        for (strong, pair) in strong.iter().zip(&pairs) {
            if let Some(j) = *pair {
                if strong.word < cue.word {
                    lower = lower.max(j + 1);
                } else {
                    upper = j;
                    break;
                }
            }
        }
        let available: Vec<_> = pool
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(j, p)| (!used[j] && (lower..upper).contains(&j)).then_some(p))
            .collect();
        let gesture = available
            .iter()
            .enumerate()
            .filter_map(|(j, p)| cost(cue, p, true).map(|score| (score, j)))
            .min();
        let binding = if let Some((_, j)) = gesture {
            let binding = resolve(cue, &available, j, 0..available.len(), true);
            for (i, p) in pool.iter().enumerate() {
                if p.pin == available[j].pin
                    || matches!(binding, Binding::Either(_, b) if b == p.pin)
                {
                    lower = i + 1;
                    used[i] = true;
                }
            }
            binding
        } else {
            // An inferred target is a possible antecedent only when
            // it was the sole focus. Otherwise a stale hover can resolve a
            // conversational "that" just as another target ages out.
            let mut prior = matches.iter().filter_map(|m| match m.binding {
                Binding::Bound(pin) if m.word < cue.word => Some(pin),
                _ => None,
            });
            let focus = match (prior.next(), prior.next()) {
                (Some(pin), None) => Some(pin),
                _ => None,
            };
            let mut recent = pool.iter().filter(|p| {
                p.end <= cue.at
                    && cue.at - p.end <= 3000
                    && (p.rank == Rank::Mark || focus == Some(p.pin))
            });
            match (recent.next(), recent.next()) {
                (Some(p), None) => Binding::Low(p.pin),
                _ => Binding::Unbound,
            }
        };
        matches.push(Match {
            word: cue.word,
            binding,
        });
    }
    matches.sort_by_key(|m| m.word);
    matches
}

#[cfg(test)]
#[path = "align_tests.rs"]
mod tests;
