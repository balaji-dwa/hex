//! The committed plan and its interactive checklist.
use super::{Paint, Planner, check_row, copy, inset_card, section_label};
use rune::{El, col, el, row, text};

pub(super) fn day_view(planner: &Planner, p: Paint) -> El {
    let day = planner.ledger.day_ref(planner.date);
    let steps = day.map(|d| d.steps.as_slice()).unwrap_or(&[]);
    let total = steps.len();
    let done = steps.iter().filter(|s| s.done).count();
    let all_done = total > 0 && done == total;

    let mut body = col().key("day-view").w_full().gap(16.);

    body = body.child(
        inset_card("day-commitment", p)
            .child(
                col()
                    .w_full()
                    .gap(3.)
                    .child(section_label("Focus", p))
                    .child(copy("day-focus", &planner.fields[1].text, p)),
            )
            .child(el().w_full().h(p.hair).fill(p.k.c.border_muted))
            .child(
                col()
                    .w_full()
                    .gap(3.)
                    .child(section_label("Deliverable", p))
                    .child(copy("day-deliverable", &planner.fields[2].text, p)),
            )
            .child(el().w_full().h(p.hair).fill(p.k.c.border_muted))
            .child(
                col()
                    .w_full()
                    .gap(3.)
                    .child(section_label("Done when", p))
                    .child(copy("day-criteria", &planner.fields[3].text, p)),
            ),
    );

    let mut step_section = col().key("day-steps").w_full().gap(10.).child(
        row()
            .w_full()
            .center_y()
            .child(
                text("Today’s steps")
                    .font(p.k.ty.ui_medium)
                    .color(p.text())
                    .grow(1.),
            )
            .child(
                text(if all_done {
                    "All done".into()
                } else {
                    format!("{done} of {total} done")
                })
                .font(p.k.ty.small_medium.features("'tnum' 1"))
                .color(if all_done { p.success() } else { p.muted() }),
            ),
    );

    if total > 0 {
        let ratio = (done as f32 / total as f32).clamp(0.0, 1.0);
        step_section = step_section.child(
            row()
                .key("day-progress")
                .w_full()
                .h(4.)
                .radius(999.)
                .fill(p.k.c.layer_02)
                .clip_soft(0.)
                .child(el().h_full().w_frac(ratio).radius(999.).fill(if all_done {
                    p.k.c.success.fg
                } else {
                    p.text()
                })),
        );
    }

    for (index, step) in steps.iter().enumerate() {
        step_section = step_section.child(check_row(
            format!("today-step-{index}"),
            &step.text,
            step.done,
            p,
            move |state, _| {
                state.toggle_today_step(index);
            },
        ));
    }

    body.child(step_section)
}
