use super::*;
use scrawl_capture::{
    model::RgbaFrame,
    visual::render::{Rect, RegionStamp},
};

fn view(id: u16, count: u16) -> View {
    let marks: Vec<_> = (0..count)
        .map(|i| RegionStamp {
            pin: Pin(id * 10 + i),
            region: Region::Box(Rect {
                x: 20 + i as u32 * 4,
                y: 20,
                w: 40,
                h: 20,
            }),
        })
        .collect();
    let source = RgbaFrame::new(100 * id as u64, 320, 180, vec![255; 320 * 180 * 4]);
    let images = encode::render(&source, &marks).unwrap();
    View {
        page: Some(Page {
            url: crate::slippy::evidence::scrub_url(
                "https://atlas.example.test/deals/D17?token=private",
            )
            .unwrap(),
            site: "crm:atlas".into(),
            revision: Some(7),
            entity: Some("deal:D17".into()),
        }),
        app: "Chrome".into(),
        details: marks
            .iter()
            .map(|s| {
                (
                    s.pin,
                    Detail {
                        start: s.pin.0 as u64 * 100,
                        end: s.pin.0 as u64 * 100 + 50,
                        element: Some(Element::Dom {
                            selector: "#valuation".into(),
                            text: "price\n\u{202e}label".into(),
                        }),
                    },
                )
            })
            .collect(),
        frame: PreparedFrame {
            view: ViewId(id),
            t_ms: source.t_ms,
            images,
            marks,
            size: [320, 180],
        },
    }
}

fn take(count: u16) -> Take {
    Take {
        mode: Mode::Hold,
        duration: 3400,
        views: vec![view(1, count)],
        omitted: vec![],
        speech: vec![Phrase {
            at: 920,
            view: Some(ViewId(1)),
            words: ["update", "this", "valuation", "🦊"]
                .map(String::from)
                .to_vec(),
            bindings: vec![Match {
                word: 1,
                binding: Binding::Bound(Pin(10)),
            }],
        }],
    }
}

#[test]
fn primary_overview_is_first_and_pins_stay_permanent() {
    let mut t = take(3);
    t.views.push(view(0, 0));
    let first = t.views[0].frame.images.overview.bytes.clone();
    let pack = t
        .build(SubmitDestination::Primary, "stable-key".into())
        .unwrap();
    assert_eq!(pack.tier, Tier::F3);
    let p = pack.payload;
    assert!(matches!(p.destination, SubmitDestination::Primary));
    assert_eq!(p.idempotency_key.as_deref(), Some("stable-key"));
    assert_eq!(
        p.files.iter().map(|f| f.name).collect::<Vec<_>>(),
        VISUAL_WEBP_NAMES
    );
    assert_eq!(p.files[0].raw, first);
    for expected in [
        "ctx 1",
        "V1 01.webp",
        "crm:atlas",
        "rev 7",
        "entity deal:D17",
        "[#10]",
        "[#12]",
        "-> 02.webp",
        "price label",
        "Omitted: V0 overview",
    ] {
        assert!(p.text.contains(expected), "missing {expected}");
    }
    assert!(!p.text.contains("private"));
    assert_eq!(p.text.matches("update this [#10] valuation 🦊").count(), 1);
}

#[test]
fn drops_covered_overviews_before_downgrading() {
    let mut t = take(1);
    t.views.push(view(2, 1));
    t.views.push(view(3, 1));
    let p = t
        .build(
            SubmitDestination::Explicit("1234567890.123456".into()),
            "key".into(),
        )
        .unwrap();
    assert!(matches!(
        p.payload.destination,
        SubmitDestination::Explicit(_)
    ));
    assert_eq!(p.tier, Tier::F3);
    assert_eq!(p.payload.files.len(), 4);
    assert!(p.payload.text.contains("V2 overview, V3 overview"));
    assert!(!p.payload.text.contains("selectors/labels"));
    assert_eq!(p.payload.text.matches("#valuation").count(), 3);
}

#[test]
fn sheet_is_chronological_and_single_slot_keeps_timeline() {
    let mut t = take(4);
    t.views[0].frame.images.crops.reverse();
    let p = t.build(SubmitDestination::Primary, "key".into()).unwrap();
    assert_eq!(p.tier, Tier::F2);
    assert!(p.payload.text.contains("#valuation"));
    assert_eq!(p.payload.files.len(), 2);
    assert!(p.payload.text.contains("1=V1[#10] · 2=V1[#11]"));
    let mut t = take(1);
    t.views.push(view(0, 0));
    t.views.push(view(2, 1));
    let p = t
        .build_with_cap(SubmitDestination::Primary, "key".into(), 1)
        .unwrap();
    assert_eq!(p.tier, Tier::F1);
    assert!(p.payload.text.contains("#valuation"));
    assert_eq!(p.payload.files.len(), 1);
    assert!(
        p.payload
            .text
            .contains("01.webp cells (row order) · 1=V1[#10] · 2=V2[#20]")
    );
    assert!(p.payload.text.contains("update this [#10] valuation"));
    assert!(p.payload.text.contains("#20 crop"));
}

#[test]
fn utf16_budget_includes_escaping_and_rejects_essential_overflow() {
    let mut t = take(1);
    t.speech[0].words[0] = "😀".repeat(5700);
    let p = t.build(SubmitDestination::Primary, "key".into()).unwrap();
    assert!(p.payload.text.encode_utf16().count() <= MAX_TEXT);
    assert_eq!(p.payload.text.matches('😀').count(), 5700);
    assert!(p.payload.text.contains("deal:D17"));
    for speech in ["😀".repeat(6000), "\"".repeat(6000)] {
        let mut t = take(1);
        t.speech[0].words[0] = speech;
        assert!(matches!(
            t.build(SubmitDestination::Primary, "key".into()),
            Err(PackError::TextTooLong)
        ));
    }
}

#[test]
fn strict_dimensions_file_and_aggregate_limits() {
    let mut a = Image {
        width: 2560,
        height: 720,
        bytes: vec![0; MAX_BYTES],
        format: Format::Png,
    };
    assert_eq!(name(0, &a), "01.png");
    assert!(fits(&[&a, &a], 4));
    assert!(!fits(&[&a, &a, &a], 4));
    a.bytes.push(0);
    assert!(!fits(&[&a], 4));
    a.bytes.truncate(1);
    assert!(!fits(&[&a; 5], 5));
    a.width += 1;
    assert!(!fits(&[&a], 4));
    let mut t = take(2);
    for (_, image) in &mut t.views[0].frame.images.crops {
        image.bytes.resize(MAX_BYTES, 0);
    }
    let p = t.build(SubmitDestination::Primary, "key".into()).unwrap();
    assert_eq!(p.tier, Tier::F2);
    assert!(p.payload.text.contains("#valuation"));
    assert!(p.payload.files.iter().map(|a| a.raw.len()).sum::<usize>() <= MAX_TOTAL);
}

#[test]
fn rejects_cross_view_bindings_and_legacy_destinations() {
    let mut t = take(1);
    t.views.push(view(2, 1));
    t.speech[0].bindings[0].binding = Binding::Either(Pin(10), Pin(20));
    assert!(matches!(
        t.build(SubmitDestination::Primary, "key".into()),
        Err(PackError::InvalidEvidence)
    ));
    assert!(matches!(
        take(1).build(SubmitDestination::Recent(None), "key".into()),
        Err(PackError::InvalidDestination)
    ));
}

#[test]
fn one_file_single_view_keeps_original_primary_overview_even_without_crops() {
    for crops in [true, false] {
        let mut t = take(2);
        let images = &mut t.views[0].frame.images;
        if !crops {
            images.crops.clear();
        }
        let original = images.overview.bytes.clone();
        let p = t
            .build_with_cap(SubmitDestination::Primary, "key".into(), 1)
            .unwrap();
        assert_eq!(p.tier, Tier::F1);
        assert!(p.payload.text.contains("#valuation"));
        assert_eq!(p.payload.files.len(), 1);
        assert_eq!(p.payload.files[0].name, "01.webp");
        assert_eq!(p.payload.files[0].raw, original);
        assert!(!p.payload.text.contains("cells"));
    }
}

#[test]
fn one_file_png_overview_is_encoded_as_webp_without_a_sheet() {
    let mut t = take(1);
    let image = &mut t.views[0].frame.images.overview;
    image.bytes = scrawl_capture::render::encode_png(&image.decode().unwrap()).unwrap();
    image.format = Format::Png;
    let pack = t
        .build_with_cap(SubmitDestination::Primary, "key".into(), 1)
        .unwrap();
    let file = &pack.payload.files[0];
    assert_eq!(file.name, "01.webp");
    assert_eq!(&file.raw[8..12], b"WEBP");
    assert!(pack.payload.text.contains("V1 01.webp"));
    assert!(!pack.payload.text.contains("cells"));
}

#[test]
fn point_and_unbound_speech_are_concise_and_the_legend_tracks_attachments() {
    let mut t = take(1);
    t.views[0].frame.marks[0].region = Region::Point([160, 90]);
    t.speech[0].bindings.clear();
    let text = t
        .build(SubmitDestination::Primary, "key".into())
        .unwrap()
        .payload
        .text;
    assert!(text.contains("V1 \"update this valuation 🦊\""));
    assert!(text.contains(" @ 50.0,50.0 · DOM"));
    assert!(text.contains("Inspect the attached images before acting"));
    assert!(text.contains("01.webp shows the full-screen overview"));
    assert!(text.contains("red numbered badges matching [#n]"));
    assert!(text.contains("-> 02.webp) identify native-resolution close-up crops"));
}

#[test]
fn labels_are_removed_only_when_the_verbose_projection_overflows() {
    let mut t = take(1);
    t.views[0].details.get_mut(&Pin(10)).unwrap().element = Some(Element::Ax {
        role: "AXButton".into(),
        label: "value".repeat(16),
    });
    let full = t.plan(1).unwrap().1;
    assert!(full.contains("AXButton"));
    t.speech[0].words[0].push_str(&"a".repeat(MAX_TEXT - full.encode_utf16().count()));
    assert!(t.plan(1).unwrap().1.contains("AXButton"));
    t.speech[0].words[0].push('a');
    assert!(t.plan(1).unwrap().1.contains("selectors/labels"));
}
