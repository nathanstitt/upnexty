use jiff::Zoned;
use upnext_calendar::{Event, Rsvp};

use super::*;
use crate::tests::row_shape;
use crate::testutil::{ev, mins, utc};

fn days(t: &Zoned, n: i64) -> Zoned {
    mins(t, n * 24 * 60)
}

fn cancelled(title: &str, start: Zoned, end: Zoned) -> Event {
    let mut e = ev(title, start, end);
    e.cancelled = true;
    e.status = Rsvp::Accepted;
    e
}

fn stacks(row: &CardRow) -> Vec<&Stack> {
    row.cards
        .iter()
        .filter_map(|c| match &c.kind {
            CardKind::Stack(s) => Some(s),
            _ => None,
        })
        .collect()
}

fn loose_events(row: &CardRow) -> Vec<&EventCard> {
    row.cards
        .iter()
        .filter_map(|c| match &c.kind {
            CardKind::Event(e) => Some(e.as_ref()),
            _ => None,
        })
        .collect()
}

fn gaps(row: &CardRow) -> Vec<&GapLabel> {
    row.cards
        .iter()
        .filter_map(|c| match &c.kind {
            CardKind::Gap(g) => Some(g),
            _ => None,
        })
        .collect()
}

/// The (only) stack card and its index.
fn the_stack(row: &CardRow) -> (&Card, &Stack) {
    row.cards
        .iter()
        .find_map(|c| match &c.kind {
            CardKind::Stack(s) => Some((c, s)),
            _ => None,
        })
        .expect("no stack in the row")
}

fn sep_text(c: &Card) -> Option<&str> {
    match &c.kind {
        CardKind::DaySep(t) => Some(t),
        _ => None,
    }
}

/// Overlapping current events are one slot, so the single NOW bar bisects
/// them all.
#[test]
fn stacks_simultaneous_events() {
    let now = utc(2026, 8, 28, 10, 30);
    let evs = [
        ev("A", mins(&now, -20), mins(&now, 40)),
        ev("B", mins(&now, -10), mins(&now, 20)),
    ];
    let row = build_agenda(&evs, &now, false);
    let s = stacks(&row);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].rows.len(), 2);
    assert!(loose_events(&row).is_empty());
}

/// The elapsed shade spans the slot, from the earliest start to the latest
/// end.
#[test]
fn stack_elapsed_spans_the_whole_slot() {
    let now = utc(2026, 8, 28, 10, 30);
    let evs = [
        ev("A", mins(&now, -30), mins(&now, 30)),
        ev("B", mins(&now, -10), mins(&now, 10)),
    ];
    let row = build_agenda(&evs, &now, false);
    let (_, s) = the_stack(&row);
    assert!((49.0..=51.0).contains(&s.elapsed_pct), "{}", s.elapsed_pct);
}

#[test]
fn emits_day_separator() {
    let now = utc(2026, 8, 28, 10, 0);
    let tomorrow = days(&now, 1);
    let evs = [
        ev("today", mins(&now, 60), mins(&now, 120)),
        ev("tomorrow", tomorrow.clone(), mins(&tomorrow, 60)),
    ];
    let row = build_agenda(&evs, &now, false);
    let sep = row.cards.iter().find_map(sep_text);
    assert_eq!(sep, Some("Tomorrow"));
}

/// A positive offset would open a blank strip at the left edge.
#[test]
fn never_shifts_right() {
    let now = utc(2026, 8, 28, 10, 0);
    let row = build_agenda(
        &[ev("later", mins(&now, 360), mins(&now, 420))],
        &now,
        false,
    );
    assert!(row.offset_px <= 0.0);
}

#[test]
fn marks_imminent_and_past() {
    let now = utc(2026, 8, 28, 10, 0);
    let evs = [
        ev("done", mins(&now, -120), mins(&now, -60)),
        ev("soon", mins(&now, 10), mins(&now, 40)),
        ev("later", mins(&now, 300), mins(&now, 360)),
    ];
    let row = build_agenda(&evs, &now, false);
    let states: Vec<_> = loose_events(&row)
        .iter()
        .map(|c| (c.event.title.as_str(), c.state))
        .collect();
    assert_eq!(
        states,
        [
            ("done", CardState::Past),
            ("soon", CardState::Soon),
            ("later", CardState::Future)
        ]
    );
    let soon = loose_events(&row)[1];
    assert_eq!(soon.badge, "IN 10m");
    assert_eq!(soon.duration_text(), "30M");
}

/// The packing is the model's alone: the first entry starts CARD_PAD_PX in,
/// each follows the last by CARD_GAP_PX, and now lands under the bar. (The
/// view crate checks the raster.)
#[test]
fn now_bar_lands_on_the_current_card() {
    let now = utc(2026, 8, 28, 14, 30);
    let cases: [(&str, Vec<Event>); 3] = [
        (
            "inside an event",
            vec![
                ev("Past", mins(&now, -90), mins(&now, -60)),
                ev("Current", mins(&now, -10), mins(&now, 20)),
                ev("Later", mins(&now, 90), mins(&now, 120)),
            ],
        ),
        (
            "inside a gap",
            vec![
                ev("Before", mins(&now, -60), mins(&now, -30)),
                ev("After", mins(&now, 30), mins(&now, 60)),
            ],
        ),
        (
            "first card of the day still ahead",
            vec![ev("Later", mins(&now, 120), mins(&now, 150))],
        ),
    ];
    for (name, evs) in cases {
        let row = build_agenda(&evs, &now, false);
        let mut x = CARD_PAD_PX;
        let mut now_x = None;
        for (i, c) in row.cards.iter().enumerate() {
            assert_eq!(c.x_px, x, "{name}: card {i} is not packed");
            let left = row.screen_x(c);
            match &c.kind {
                CardKind::Stack(s) => now_x = Some(left + s.elapsed_px),
                CardKind::Gap(_)
                    if now_x.is_none()
                        && row.now_bar_x_px >= left
                        && row.now_bar_x_px <= left + c.width_px =>
                {
                    now_x = Some(row.now_bar_x_px);
                }
                _ => {}
            }
            x += c.width_px + CARD_GAP_PX;
        }
        // The Go test skipped a fixture with no current card or gap.
        let Some(now_x) = now_x else { continue };
        assert!(
            (now_x - row.now_bar_x_px).abs() <= 1.5,
            "{name}: now at {now_x}, bar at {}",
            row.now_bar_x_px
        );
    }
}

/// The bar sweeps the entry that contains now, and the row shifts a whole
/// entry at a time. An earlier layout pinned the bar at 30% and needed 462px
/// of blank rail on a quiet morning.
#[test]
fn now_bar_sweeps_the_anchor_entry() {
    let base = utc(2026, 8, 28, 14, 0);
    let evs = [
        ev("Past", mins(&base, -90), mins(&base, -60)),
        ev("Current", base.clone(), mins(&base, 60)),
        ev("Later", mins(&base, 120), mins(&base, 150)),
    ];
    let mut prev: Option<(f64, f64)> = None;
    for frac in [0.25, 0.5, 0.75] {
        let now = mins(&base, (frac * 60.0) as i64);
        let row = build_agenda(&evs, &now, false);
        let (card, _) = the_stack(&row);
        let want = row.screen_x(card) + frac * card.width_px;
        assert!(
            (row.now_bar_x_px - want).abs() <= 1.5,
            "frac {frac}: bar at {}, want {want}",
            row.now_bar_x_px
        );
        if let Some((bar, offset)) = prev {
            assert!(row.now_bar_x_px > bar, "frac {frac}: bar did not advance");
            assert_eq!(row.offset_px, offset, "frac {frac}: row moved mid-sweep");
        }
        prev = Some((row.now_bar_x_px, row.offset_px));
    }
    let (bar, offset) = prev.expect("three frames");
    // After the meeting the row shifts left and the bar resets.
    let after = build_agenda(&evs, &mins(&base, 70), false);
    assert!(
        after.offset_px < offset,
        "row did not shift after the entry ended"
    );
    assert!(
        after.now_bar_x_px < bar,
        "bar did not reset after the entry ended"
    );
}

/// One event before the anchor stays for context; with none, the anchor is
/// flush left.
#[test]
fn shows_one_preceding_entry() {
    let now = utc(2026, 8, 28, 14, 30);

    // With history: the most recent event card is leftmost, not the nearest
    // entry (the entries between it and now are chips, and stopping at one
    // scrolled the event off the edge).
    let evs = [
        ev("Older", mins(&now, -300), mins(&now, -240)),
        ev("Past", mins(&now, -180), mins(&now, -120)),
        ev("Next", mins(&now, 120), mins(&now, 180)),
    ];
    let row = build_agenda(&evs, &now, false);
    let first = row
        .cards
        .iter()
        .find(|c| {
            matches!(c.kind, CardKind::Event(_) | CardKind::Stack(_)) && row.screen_x(c) >= 0.0
        })
        .expect("no visible event card");
    assert_eq!(row.screen_x(first), CARD_PAD_PX);
    let CardKind::Event(card) = &first.kind else {
        panic!("leftmost is not an event card");
    };
    assert!(
        card.event.end < now,
        "leftmost card {} has not finished",
        card.event.title
    );

    // Without history: flush left.
    let row = build_agenda(
        &[ev("First", mins(&now, 120), mins(&now, 180))],
        &now,
        false,
    );
    assert_eq!(row.offset_px, 0.0);
    assert_eq!(row.screen_x(&row.cards[0]), CARD_PAD_PX);
}

/// In a long meeting the row scrolls on to keep the bar in view, and the bar
/// stays at the slot's elapsed point. A bar clamped at the edge parted from
/// the shade.
#[test]
fn now_bar_stays_on_panel_during_a_long_meeting() {
    let base = utc(2026, 8, 28, 9, 0);
    let evs = [ev("All morning", base.clone(), mins(&base, 240))];
    for frac in [0.1, 0.5, 0.9, 0.95, 0.99] {
        let now = mins(&base, (frac * 240.0) as i64);
        let row = build_agenda(&evs, &now, false);
        let limit = AGENDA_VIEWPORT_PX - NOW_BAR_MARGIN_PX;
        assert!(
            (0.0..=limit).contains(&row.now_bar_x_px),
            "frac {frac}: bar at {} is off the panel",
            row.now_bar_x_px
        );
        let (card, s) = the_stack(&row);
        let want = row.screen_x(card) + s.elapsed_px;
        assert!(
            (row.now_bar_x_px - want).abs() <= 0.01,
            "frac {frac}: bar at {}, shade ends at {want}",
            row.now_bar_x_px
        );
    }
}

/// An overnight span gets a chip and a heading. The parser drops events that
/// ended over an hour ago, so late in the day tomorrow's first meeting is
/// index 0; gating on i > 0 put it flush against the bar ("Exercise class
/// 08:30" read as imminent at 16:25, on hardware).
#[test]
fn overnight_gap_is_an_entry() {
    let now = utc(2026, 9, 1, 16, 25);
    let evs = [
        ev("Exercise class", mins(&now, 16 * 60), mins(&now, 17 * 60)),
        ev("Research", mins(&now, 17 * 60), mins(&now, 17 * 60 + 30)),
    ];
    let row = build_agenda(&evs, &now, false);
    assert_eq!(
        row_shape(&row),
        "[Today] overnight [Tomorrow] Exercise class Research"
    );
}

/// The bar sits in the overnight chip, not against the first event.
#[test]
fn overnight_now_bar_is_in_the_gap() {
    let now = utc(2026, 9, 1, 16, 25);
    let row = build_agenda(
        &[ev(
            "Exercise class",
            mins(&now, 16 * 60),
            mins(&now, 17 * 60),
        )],
        &now,
        false,
    );
    let gap = &row.cards[1];
    assert!(gap.is_gap());
    let left = row.screen_x(gap);
    assert!(
        (left..=left + gap.width_px).contains(&row.now_bar_x_px),
        "bar at {} is outside the chip",
        row.now_bar_x_px
    );
}

/// No chip in front of an event 2 minutes away.
#[test]
fn no_spurious_gap_when_an_event_is_imminent() {
    let now = utc(2026, 9, 1, 9, 0);
    let row = build_agenda(&[ev("Soon", mins(&now, 2), mins(&now, 30))], &now, false);
    assert!(!row.cards[0].is_gap(), "{}", row_shape(&row));
}

/// The upcoming half of a gap shows its length; the elapsed half does not.
/// Printing "3h30m free" for time spent invites reading it as upcoming.
#[test]
fn same_day_gap_keeps_its_duration() {
    let now = utc(2026, 9, 1, 12, 0);
    let evs = [
        ev("A", mins(&now, -180), mins(&now, -60)),
        ev("B", mins(&now, 60), mins(&now, 120)),
    ];
    let row = build_agenda(&evs, &now, false);
    assert_eq!(
        gaps(&row),
        [&GapLabel::Elapsed, &GapLabel::Free("1h".into())]
    );
}

/// The last finished event stays however long ago it ended, with the elapsed
/// free time beside it: without it, at 16:42 the row gave no sense of when
/// the day's work stopped.
#[test]
fn last_event_stays_with_elapsed_free_time() {
    let now = utc(2026, 9, 1, 16, 42);
    let evs = [
        ev("Office hours", mins(&now, -270), mins(&now, -210)),
        ev("Exercise class", mins(&now, 16 * 60), mins(&now, 17 * 60)),
    ];
    let row = build_agenda(&evs, &now, false);
    assert_eq!(
        row_shape(&row),
        "[Today] Office hours free overnight [Tomorrow] Exercise class"
    );
}

/// The bar sits between the two halves of a gap that contains now.
#[test]
fn now_bar_sits_between_the_gap_halves() {
    let now = utc(2026, 9, 1, 16, 42);
    let evs = [
        ev("Past", mins(&now, -180), mins(&now, -120)),
        ev("Next", mins(&now, 120), mins(&now, 180)),
    ];
    let row = build_agenda(&evs, &now, false);
    let chips: Vec<_> = row.cards.iter().filter(|c| c.is_gap()).collect();
    assert_eq!(chips.len(), 2, "{}", row_shape(&row));
    let ahead = row.screen_x(chips[1]);
    assert!((row.now_bar_x_px - ahead).abs() <= 1.0);
}

/// With no history there is nothing elapsed to show.
#[test]
fn no_elapsed_chip_without_history() {
    let now = utc(2026, 9, 1, 16, 42);
    let row = build_agenda(
        &[ev("Exercise", mins(&now, 16 * 60), mins(&now, 17 * 60))],
        &now,
        false,
    );
    assert_eq!(row.cards[1].kind, CardKind::Gap(GapLabel::Overnight));
}

/// Plain gaps between upcoming events make chips. This regressed silently
/// once: the chip's width was added to x but the chip was never appended.
#[test]
fn gaps_between_upcoming_events_appear() {
    let now = utc(2026, 9, 2, 10, 15);
    let evs = [
        ev("Otter Team", mins(&now, -15), mins(&now, 15)),
        ev("JP office hours", mins(&now, 45), mins(&now, 75)),
        ev("SafeInsights", mins(&now, 240), mins(&now, 300)),
    ];
    let row = build_agenda(&evs, &now, false);
    assert_eq!(
        gaps(&row),
        [
            &GapLabel::Free("30m".into()),
            &GapLabel::Free("2h45m".into())
        ]
    );
    let mut prev_right = -1.0;
    for c in &row.cards {
        assert!(
            c.x_px >= prev_right,
            "card at {} overlaps the previous",
            c.x_px
        );
        prev_right = c.x_px + c.width_px;
    }
}

/// Two meetings at the same hour, both ahead. Side by side they would read
/// as one after the other.
#[test]
fn future_conflict_stacks() {
    let now = utc(2026, 9, 2, 9, 0);
    let evs = [
        ev("JP office hours", mins(&now, 120), mins(&now, 180)),
        ev("Product leads", mins(&now, 120), mins(&now, 180)),
    ];
    let row = build_agenda(&evs, &now, false);
    let s = stacks(&row);
    assert_eq!(s.len(), 1);
    assert!(loose_events(&row).is_empty());
    let (card, stack) = the_stack(&row);
    assert_eq!(stack.rows.len(), 2);
    assert_ne!(stack.state, CardState::Current);
    assert_eq!(
        stack.elapsed_pct, 0.0,
        "nothing elapsed in a future conflict"
    );
    assert_eq!(
        card.width_px, STACK_WIDTH_PX,
        "only the current slot is scaled"
    );
    let row0 = stack.rows[0].event().expect("event row");
    assert_eq!(row0.range_text, "11:00 AM – 12:00 PM");
}

/// A short call inside a long block is a conflict.
#[test]
fn partial_overlap_stacks() {
    let now = utc(2026, 9, 2, 9, 0);
    let evs = [
        ev("Deep work", mins(&now, 60), mins(&now, 180)),
        ev("Quick sync", mins(&now, 90), mins(&now, 120)),
    ];
    let row = build_agenda(&evs, &now, false);
    assert_eq!(the_stack(&row).1.rows.len(), 2);
}

/// A and C do not touch but both touch B: one conflict.
#[test]
fn overlap_chains_transitively() {
    let now = utc(2026, 9, 2, 9, 0);
    let evs = [
        ev("A", mins(&now, 60), mins(&now, 90)),
        ev("B", mins(&now, 75), mins(&now, 135)),
        ev("C", mins(&now, 120), mins(&now, 150)),
    ];
    let row = build_agenda(&evs, &now, false);
    assert_eq!(the_stack(&row).1.rows.len(), 3);
}

/// Back to back is not a conflict.
#[test]
fn adjacent_events_do_not_stack() {
    let now = utc(2026, 9, 2, 9, 0);
    let evs = [
        ev("First", mins(&now, 60), mins(&now, 120)),
        ev("Second", mins(&now, 120), mins(&now, 180)),
    ];
    let row = build_agenda(&evs, &now, false);
    assert!(stacks(&row).is_empty());
    assert_eq!(loose_events(&row).len(), 2);
}

/// Past the cap the last row summarizes the rest, so five conflicting events
/// fit three rows without two of them dropped silently.
#[test]
fn stack_caps_rows_and_summarizes_the_rest() {
    let now = utc(2026, 9, 2, 9, 0);
    let evs: Vec<_> = ["One", "Two", "Three", "Four", "Five"]
        .iter()
        .map(|t| ev(t, mins(&now, 120), mins(&now, 180)))
        .collect();
    let row = build_agenda(&evs, &now, false);
    let (_, stack) = the_stack(&row);
    assert_eq!(stack.rows.len(), MAX_STACK_ROWS);
    assert_eq!(stack.rows_class(), " n3");
    for (i, want) in ["One", "Two"].iter().enumerate() {
        let r = stack.rows[i].event().expect("an event row");
        assert_eq!(r.event.title, *want);
    }
    let last = &stack.rows[MAX_STACK_ROWS - 1];
    let StackRow::Overflow(rest) = last else {
        panic!("the last row is an event, want the summary");
    };
    assert_eq!(rest.len(), 3);
    assert_eq!(last.overflow_text(), "Three · Four · Five");
}

/// An event nested in a long one must not rewind the boundary the next gap
/// is measured from.
#[test]
fn nested_event_does_not_rewind_the_gap() {
    let now = utc(2026, 9, 2, 9, 0);
    let evs = [
        ev("Otter Team", mins(&now, -15), mins(&now, 15)),
        ev("Deep work", mins(&now, 60), mins(&now, 180)),
        ev("Quick sync", mins(&now, 90), mins(&now, 120)),
        ev("Retro", mins(&now, 240), mins(&now, 300)),
    ];
    let row = build_agenda(&evs, &now, false);
    assert_eq!(
        gaps(&row),
        [&GapLabel::Free("45m".into()), &GapLabel::Free("1h".into())]
    );
}

/// A short current conflict is floored: 10:00-10:30 with 10:20-10:30 inside
/// scaled to 180px, and the rows collided on the panel.
#[test]
fn short_current_stack_is_floored() {
    let now = utc(2026, 9, 14, 10, 26);
    let start = utc(2026, 9, 14, 10, 0);
    let end = utc(2026, 9, 14, 10, 30);
    let evs = [
        ev("Otter Team Weekly Kick-Off", start.clone(), end.clone()),
        ev("Post weekly checkin", mins(&start, 20), end),
    ];
    let row = build_agenda(&evs, &now, false);
    let (card, stack) = the_stack(&row);
    assert!(card.width_px >= STACK_MIN_CUR_W);
    assert!(card.width_px >= CARD_WIDTH_PX);
    let row0 = stack.rows[0].event().expect("event row");
    assert_eq!(row0.badge, "4m LEFT");
    assert_eq!(row0.badge_class(), "live");
}

/// The wider floor is for stacks. A single current event keeps the card
/// floor.
#[test]
fn single_current_event_keeps_the_narrow_floor() {
    let now = utc(2026, 9, 14, 10, 2);
    let start = utc(2026, 9, 14, 10, 0);
    let row = build_agenda(
        &[ev("Standup", start.clone(), mins(&start, 5))],
        &now,
        false,
    );
    let card = row
        .cards
        .iter()
        .find(|c| c.state() == Some(CardState::Current))
        .expect("no current card");
    assert_eq!(card.width_px, AGENDA_MIN_CUR_W);
}

/// A day with nothing left is labelled, so the row does not open on the
/// overnight chip, which at 09:38 read as evening.
#[test]
fn today_heading_when_nothing_remains_today() {
    let now = utc(2026, 9, 24, 9, 38);
    let tomorrow = ev(
        "tomorrow",
        mins(&now, 24 * 60 - 70),
        mins(&now, 24 * 60 - 10),
    );

    // No events today at all.
    let row = build_agenda(std::slice::from_ref(&tomorrow), &now, false);
    assert_eq!(row_shape(&row), "[Today] overnight [Tomorrow] tomorrow");
    assert_eq!(row.screen_x(&row.cards[0]), CARD_PAD_PX);

    // Today's only event is over: the scroll keeps the heading with the card.
    let past = ev("exercise", mins(&now, -68), mins(&now, -8));
    let row = build_agenda(&[past, tomorrow.clone()], &now, false);
    assert_eq!(sep_text(&row.cards[0]), Some("Today"));
    assert!(matches!(row.cards[1].kind, CardKind::Event(_)));
    assert_eq!(row.screen_x(&row.cards[0]), CARD_PAD_PX);

    // An event still to come today needs no heading.
    let later = ev("later", mins(&now, 120), mins(&now, 180));
    let row = build_agenda(&[later, tomorrow.clone()], &now, false);
    assert!(!row.cards[0].is_day_sep(), "{}", row_shape(&row));

    // A meeting running since yesterday needs none either.
    let running = ev("all-nighter", mins(&now, -12 * 60), mins(&now, 60));
    let row = build_agenda(&[running, tomorrow], &now, false);
    assert!(
        !row.cards.iter().any(|c| sep_text(c) == Some("Today")),
        "{}",
        row_shape(&row)
    );
}

#[test]
fn dated_heading_is_two_lines() {
    let c = Card {
        x_px: 0.0,
        width_px: DAY_SEP_DATE_WIDTH_PX,
        kind: CardKind::DaySep("Thursday, Dec 3".into()),
    };
    assert_eq!(c.sep_lines(), ["Thursday,", "Dec 3"]);
    let t = Card {
        kind: CardKind::DaySep("Tomorrow".into()),
        ..c
    };
    assert_eq!(t.sep_lines(), ["Tomorrow"]);
}

/// A cancelled event later today, with the next live one tomorrow, stays on
/// today's side of the overnight chip.
#[test]
fn cancelled_event_stays_on_its_day() {
    let day = |d, h| utc(2026, 11, d, h, 0);
    let evs = [
        ev("Standup", day(30, 8), day(30, 9)),
        cancelled("Review", day(30, 15), day(30, 16)),
        ev("Planning", utc(2026, 12, 1, 10, 0), utc(2026, 12, 1, 11, 0)),
    ];
    let row = build_agenda(&evs, &day(30, 9), false);
    assert_eq!(
        row_shape(&row),
        "[Today] Standup xReview overnight [Tomorrow] Planning"
    );
}

/// A day whose only event was cancelled still gets its heading.
#[test]
fn cancelled_only_day_is_labelled() {
    let day = |d, h| utc(2026, 12, d, h, 0);
    let evs = [
        ev("Standup", day(1, 9), day(1, 10)),
        cancelled("Offsite", day(2, 10), day(2, 12)),
        ev("Planning", day(3, 10), day(3, 11)),
    ];
    let row = build_agenda(&evs, &day(1, 9), false);
    assert_eq!(
        row_shape(&row),
        "stack overnight [Tomorrow] xOffsite [Thursday, Dec 3] Planning"
    );
}

/// A conflict with a meeting that is not happening is not a conflict. At the
/// same start the live card comes first.
#[test]
fn cancelled_event_does_not_stack() {
    let at = |h| utc(2026, 11, 30, h, 0);
    let evs = [
        ev("Live", at(14), at(15)),
        cancelled("Gone", at(14), at(15)),
    ];
    let row = build_agenda(&evs, &at(9), false);
    assert_eq!(row_shape(&row), "free5h Live xGone");
}

#[test]
fn ghost_marks_unanswered_invites() {
    let now = utc(2026, 9, 2, 9, 0);
    let mut maybe = ev("Maybe", mins(&now, 60), mins(&now, 90));
    maybe.status = Rsvp::Tentative;
    let mut yes = ev("Yes", mins(&now, 120), mins(&now, 150));
    yes.status = Rsvp::Accepted;
    let row = build_agenda(&[maybe, yes], &now, false);
    let ghosts: Vec<_> = loose_events(&row).iter().map(|c| c.ghost).collect();
    assert_eq!(ghosts, [true, false]);
}

/// Day is over: the bar sits just past the last card.
#[test]
fn day_over_parks_the_bar_after_the_tail() {
    let now = utc(2026, 9, 2, 18, 0);
    let row = build_agenda(
        &[ev("Done", mins(&now, -120), mins(&now, -60))],
        &now,
        false,
    );
    let last = row.cards.last().expect("cards");
    assert_eq!(row.now_bar_x_px, row.screen_x(last) + last.width_px);
    assert_eq!(row.offset_px, 0.0);
    assert!(!row.offset_px.is_sign_negative(), "negative zero");
}
