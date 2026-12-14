use super::*;
use crate::visual::motion::{Event, Kind, Sample, gestures};

fn signal(view: u16, pin: u16, start: u64, end: u64, rank: Rank) -> Candidate {
    Candidate {
        view: ViewId(view),
        pin: Pin(pin),
        start,
        end,
        rank,
    }
}
fn word(t0: u64, t1: u64, text: &str) -> WordTiming {
    WordTiming {
        t0,
        t1,
        text: text.into(),
    }
}

fn sample(t: u64, x: f32, y: f32) -> Sample {
    Sample {
        view: ViewId(1),
        t,
        point: [x, y],
        event: Event::Move,
    }
}

fn dwell(start: u64, end: u64, x: f32, y: f32) -> Vec<Sample> {
    (start..=end)
        .step_by(50)
        .map(|t| sample(t, x + 2. * (t as f32).sin(), y + 2. * (t as f32).cos()))
        .collect()
}

fn motion(track: &[Sample]) -> Vec<Candidate> {
    gestures(track)
        .into_iter()
        .enumerate()
        .map(|(i, g)| signal(1, i as u16 + 1, g.start, g.end, Rank::Motion))
        .collect()
}

// (clause start, cue, clause end, cue token, expected pin or zero for abstention)
type Clause = (u64, u64, u64, &'static str, u16);

fn evaluate(view: u16, pool: &[Candidate], clauses: &[Clause]) {
    let mut seed = 17_u32;
    for trial in 0..=200 {
        let mut words = Vec::new();
        for &(start, t, end, token, _) in clauses {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let t = if trial == 0 {
                t
            } else {
                t + (seed % 361) as u64 - 180
            };
            let (start, end) = (start.min(t), end.max(t));
            words.push(word(start, t, "and"));
            words.push(word(t, t, token));
            words.push(word(t, end, if trial % 2 == 0 { "one." } else { "one" }));
        }
        let result = align(ViewId(view), &words, trial > 0 && trial % 2 == 0, pool);
        assert_eq!(result.len(), clauses.len());
        for (m, &(_, _, _, _, expected)) in result.iter().zip(clauses) {
            assert_eq!(
                m.binding,
                if expected == 0 {
                    Binding::Unbound
                } else {
                    Binding::Bound(Pin(expected))
                },
                "trial {trial}, word {}",
                m.word
            );
        }
    }
}

#[test]
fn s1_two_crm_boxes() {
    evaluate(
        1,
        &[
            signal(1, 1, 430, 780, Rank::Mark),
            signal(1, 2, 2020, 2590, Rank::Mark),
        ],
        &[(420, 920, 1450, "this", 1), (1650, 2320, 2980, "this", 2)],
    );
}

#[test]
fn s2_circle_and_hover() {
    let mut track: Vec<_> = (0..=12)
        .map(|i| {
            let a = std::f32::consts::TAU * i as f32 / 12.;
            sample(400 + i * 40, 525. + 98. * a.cos(), 452. + 60. * a.sin())
        })
        .collect();
    track.extend([sample(1030, 748., 520.), sample(1230, 904., 612.)]);
    track.extend(dwell(1700, 2060, 1070., 680.));
    track.extend([sample(2200, 1117., 593.), sample(2450, 1190., 460.)]);
    let events = gestures(&track);
    assert_eq!(events[0].kind, Kind::Loop);
    assert!((events[0].anchor[0] - 525.).abs() < 10.);
    assert_eq!(events[1].kind, Kind::Dwell);
    evaluate(
        1,
        &motion(&track),
        &[(250, 1050, 1460, "this", 1), (1490, 2240, 2480, "here", 2)],
    );
}

#[test]
fn s3_four_rapid_drags_including_merged_clauses() {
    evaluate(
        1,
        &[
            signal(1, 1, 450, 720, Rank::Mark),
            signal(1, 2, 950, 1190, Rank::Mark),
            signal(1, 3, 1400, 1650, Rank::Mark),
            signal(1, 4, 2300, 2650, Rank::Mark),
        ],
        &[
            (300, 970, 1080, "this", 1),
            (1080, 1330, 1550, "this", 2),
            (1550, 1770, 2060, "this", 3),
            (2350, 3260, 3610, "this", 4),
        ],
    );
}

#[test]
fn s4_tap_shift_crm_slack_linear() {
    let pool = [
        signal(1, 1, 530, 870, Rank::Mark),
        signal(2, 2, 3760, 3760, Rank::Click),
        signal(3, 4, 6200, 6200, Rank::Click),
        signal(3, 3, 6600, 7180, Rank::Mark),
    ];
    evaluate(1, &pool, &[(350, 990, 1500, "this", 1)]);
    evaluate(2, &pool, &[(3020, 3910, 4510, "this", 2)]);
    evaluate(3, &pool, &[(6220, 6890, 7820, "this", 3)]);
    assert_eq!(
        align(ViewId(2), &[word(6890, 7000, "this")], false, &pool)[0].binding,
        Binding::Unbound
    );
}

#[test]
fn s5_static_screen_pointer_lead_and_conversational_negative() {
    let mut track = dwell(1130, 1630, 704., 485.);
    track.extend(dwell(2341, 2691, 917., 186.));
    evaluate(
        1,
        &motion(&track),
        &[
            (1030, 1880, 2100, "this", 1),
            (2250, 2941, 3250, "here", 2),
            (3800, 4010, 4170, "that", 0),
        ],
    );
}

#[test]
fn s6_dense_dashboard_table() {
    let mut track = dwell(550, 1000, 421., 319.);
    track.extend(dwell(1860, 2200, 1173., 630.));
    track.push(sample(2370, 1174., 658.));
    track.extend(dwell(3300, 3720, 1461., 838.));
    track.push(sample(5020, 1650., 80.));
    evaluate(
        1,
        &motion(&track),
        &[
            (280, 950, 1440, "this", 1),
            (1850, 2410, 2780, "this", 2),
            (3100, 3710, 4120, "this", 3),
            (4770, 5100, 5400, "that", 0),
        ],
    );
}

#[test]
fn ties_skips_and_recent_pins_are_explicit() {
    let candidates = [
        signal(1, 1, 650, 720, Rank::Click),
        signal(1, 2, 780, 780, Rank::Click),
    ];
    let result = align(
        ViewId(1),
        &[word(1000, 1100, "this"), word(3000, 3100, "these")],
        true,
        &candidates,
    );
    assert_eq!(result[0].binding, Binding::Either(Pin(1), Pin(2)));
    assert_eq!(result[1].binding, Binding::Unbound);
    let pin = [signal(1, 6, 0, 500, Rank::Mark)];
    for (time, expected) in [
        (450, Binding::Low(Pin(6))),
        (3500, Binding::Low(Pin(6))),
        (3501, Binding::Unbound),
    ] {
        assert_eq!(
            align(ViewId(1), &[word(time, time, "it")], false, &pin)[0].binding,
            expected
        );
    }
    let words = [word(200, 300, "aquí"), word(2100, 2200, "that")];
    let result = align(ViewId(1), &words, false, &pin);
    assert_eq!(result[0].binding, Binding::Bound(Pin(6)));
    assert_eq!(result[1].binding, Binding::Low(Pin(6)));
}

#[test]
fn weak_pronoun_can_refer_back_without_stealing_a_destination() {
    let pool = [
        signal(1, 1, 400, 880, Rank::Motion),
        signal(1, 2, 1700, 2050, Rank::Motion),
    ];
    let words = [
        word(1050, 1460, "this."),
        word(1800, 1960, "it"),
        word(2240, 2480, "here"),
    ];
    let matches = align(ViewId(1), &words, false, &pool);
    assert_eq!(
        matches.iter().map(|m| m.binding).collect::<Vec<_>>(),
        [
            Binding::Bound(Pin(1)),
            Binding::Low(Pin(1)),
            Binding::Bound(Pin(2))
        ]
    );
}

#[test]
fn global_assignment_skips_a_closer_click_to_keep_both_matches() {
    let pool = [
        signal(1, 1, 240, 250, Rank::Click),
        signal(1, 2, 720, 750, Rank::Click),
    ];
    let words = [word(1000, 1100, "this"), word(1500, 1600, "these")];
    let matches = align(ViewId(1), &words, true, &pool);
    assert_eq!(matches[0].binding, Binding::Bound(Pin(1)));
    assert_eq!(matches[1].binding, Binding::Bound(Pin(2)));
}
