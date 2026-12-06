//! Tap targets for the agenda row.

use upnext_calendar::Event;

use crate::agenda::{
    AGENDA_HEIGHT_PX, AGENDA_ROW_PAD_BOT, AGENDA_ROW_PAD_TOP, CardKind, CardRow, RIBBON_HEIGHT_PX,
    STACK_ROW_GAP_PX, StackRow,
};
use crate::dialog::Rect;
use crate::{NOW_BLOCK_W, PANEL_WIDTH};

/// What a tap on a card opens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CardTarget<'a> {
    /// One event's detail sheet.
    Event(&'a Event),
    /// A capped stack's summary row: the list of the events it stands for
    /// (see [`crate::conflict_dialog`]).
    Overflow(&'a [Event]),
}

/// Where a card is on the panel, in landscape coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardRect<'a> {
    pub rect: Rect,
    pub target: CardTarget<'a>,
}

impl CardRow {
    /// The tap rect of every event card in the row.
    ///
    /// Computed from the values that lay the row out, not measured from the
    /// rendered page: a tap must hit what the eye sees, and one source for
    /// both is how that holds without reading pixels back.
    ///
    /// Only event cards and stacks have rects; a chip or a heading has
    /// nothing to show in a sheet. Each row of a stack has its own rect, so
    /// two overlapping meetings can be tapped separately.
    pub fn card_rects<'a>(&'a self) -> Vec<CardRect<'a>> {
        let top = RIBBON_HEIGHT_PX + AGENDA_ROW_PAD_TOP;
        let height = AGENDA_HEIGHT_PX - AGENDA_ROW_PAD_TOP - AGENDA_ROW_PAD_BOT;

        let mut out = Vec::new();
        let push = |out: &mut Vec<CardRect<'a>>, rect: Rect, target: CardTarget<'a>| {
            if let Some(rect) = clip_to_agenda(rect) {
                out.push(CardRect { rect, target });
            }
        };
        for c in &self.cards {
            // The mapping the template places the card with, after the left
            // block.
            let x = NOW_BLOCK_W as f64 + self.screen_x(c);
            match &c.kind {
                CardKind::Event(card) => push(
                    &mut out,
                    Rect {
                        x,
                        y: top,
                        w: c.width_px,
                        h: height,
                    },
                    CardTarget::Event(&card.event),
                ),
                CardKind::Stack(stack) if !stack.rows.is_empty() => {
                    // The rows split the height evenly, as the .evt-stack.nN
                    // rules do. The gaps between rows belong to no row, as the
                    // 14px between cards belongs to no card. The view crate
                    // pins this against the render: a row painted somewhere
                    // other than its rect sends taps one row off.
                    let n = stack.rows.len() as f64;
                    let h = (height - (n - 1.0) * STACK_ROW_GAP_PX) / n;
                    for (i, row) in stack.rows.iter().enumerate() {
                        let target = match row {
                            StackRow::Event(card) => CardTarget::Event(&card.event),
                            StackRow::Overflow(evs) => CardTarget::Overflow(evs),
                        };
                        let rect = Rect {
                            x,
                            y: top + i as f64 * (h + STACK_ROW_GAP_PX),
                            w: c.width_px,
                            h,
                        };
                        push(&mut out, rect, target);
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// The event whose card contains the point.
    ///
    /// Cards do not overlap, so the first hit is the only one. A tap between
    /// two cards hits nothing rather than snapping to the nearer: with 14px
    /// gaps, snapping would fire the wrong card often enough to erode trust
    /// in every tap. A summary row is not an event: see
    /// [`overflow_at`](Self::overflow_at).
    pub fn event_at(&self, x: f64, y: f64) -> Option<&Event> {
        match self.target_at(x, y)? {
            CardTarget::Event(e) => Some(e),
            // Not a miss either: falling through to a card behind it would
            // open the wrong sheet.
            CardTarget::Overflow(_) => None,
        }
    }

    /// The events a capped stack's summary row stands for, when the point is
    /// on one. Separate from [`event_at`](Self::event_at) because the two
    /// open different sheets.
    pub fn overflow_at(&self, x: f64, y: f64) -> Option<&[Event]> {
        match self.target_at(x, y)? {
            CardTarget::Overflow(evs) => Some(evs),
            CardTarget::Event(_) => None,
        }
    }

    fn target_at(&self, x: f64, y: f64) -> Option<CardTarget<'_>> {
        self.card_rects()
            .into_iter()
            .find(|cr| cr.rect.contains(x, y))
            .map(|cr| cr.target)
    }
}

/// Trims a card rect to the agenda's visible viewport, or `None` if nothing
/// is left.
///
/// The row is scrolled by a negative offset, so a past card can sit under the
/// left panel. On screen `#timeline-zone` clips it; a rect does not know that,
/// and a tap on the clock opened a sheet for an event nobody could see.
fn clip_to_agenda(mut r: Rect) -> Option<Rect> {
    let left = NOW_BLOCK_W as f64;
    let right = PANEL_WIDTH as f64;
    if r.x + r.w <= left || r.x >= right {
        return None;
    }
    if r.x < left {
        r.w -= left - r.x;
        r.x = left;
    }
    if r.x + r.w > right {
        r.w = right - r.x;
    }
    (r.w > 0.0).then_some(r)
}

#[cfg(test)]
pub(crate) mod tests {
    use jiff::Zoned;

    use super::*;
    use crate::agenda::{AGENDA_HEIGHT_PX, MAX_STACK_ROWS, build_agenda};
    use crate::testutil::{ev, mins, utc};
    use crate::{NOW_BLOCK_W, PANEL_HEIGHT};

    fn with(title: &str, uid: &str, color: &str, start: Zoned, end: Zoned) -> Event {
        let mut e = ev(title, start, end);
        e.uid = uid.into();
        e.color = color.into();
        e
    }

    pub(crate) fn hit_events(now: &Zoned) -> Vec<Event> {
        vec![
            with("Standup", "a", "#4f9cff", mins(now, 30), mins(now, 45)),
            with(
                "Design Review",
                "b",
                "#ff7a59",
                mins(now, 90),
                mins(now, 150),
            ),
        ]
    }

    fn centre(r: &Rect) -> (f64, f64) {
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    }

    fn title(t: CardTarget<'_>) -> &str {
        match t {
            CardTarget::Event(e) => &e.title,
            CardTarget::Overflow(_) => "<overflow>",
        }
    }

    /// A tap at a card's centre returns that card's event.
    #[test]
    fn event_at_hits_the_card_under_the_tap() {
        let now = utc(2026, 8, 25, 9, 0);
        let row = build_agenda(&hit_events(&now), &now, false);
        let rects = row.card_rects();
        assert!(!rects.is_empty());
        for cr in &rects {
            let (cx, cy) = centre(&cr.rect);
            let got = row.event_at(cx, cy).expect("centre hit nothing");
            assert_eq!(got.title, title(cr.target));
        }
    }

    /// Above and below the band are the ribbon and the weather chart.
    #[test]
    fn event_at_ignores_taps_outside_the_band() {
        let now = utc(2026, 8, 25, 9, 0);
        let row = build_agenda(&hit_events(&now), &now, false);
        let (cx, _) = centre(&row.card_rects()[0].rect);
        for y in [10.0, RIBBON_HEIGHT_PX + AGENDA_HEIGHT_PX + 20.0] {
            assert!(row.event_at(cx, y).is_none(), "tap at y={y} hit a card");
        }
    }

    /// The left panel is the clock, not the agenda. The row scrolls left by a
    /// negative offset, so an error in the offset would put rects under it.
    #[test]
    fn event_at_ignores_the_left_panel() {
        let now = utc(2026, 8, 25, 15, 0);
        let evs: Vec<_> = (0..6)
            .map(|i| {
                let s = mins(&now, (i - 5) * 60);
                with("E", "u", "", s.clone(), mins(&s, 30))
            })
            .collect();
        let row = build_agenda(&evs, &now, false);
        assert!(row.offset_px < 0.0, "fixture does not scroll");
        for xi in 0..(NOW_BLOCK_W / 20) {
            for yi in 0..(PANEL_HEIGHT / 40) {
                let (x, y) = (f64::from(xi * 20), f64::from(yi * 40));
                assert!(
                    row.event_at(x, y).is_none(),
                    "left panel tap at ({x},{y}) hit"
                );
            }
        }
    }

    /// Each row of a stack is tappable on its own.
    #[test]
    fn event_at_hits_individual_stack_rows() {
        let now = utc(2026, 9, 2, 9, 0);
        let evs = [
            with(
                "JP office hours",
                "a",
                "#4f9cff",
                mins(&now, 120),
                mins(&now, 180),
            ),
            with(
                "Product leads",
                "b",
                "#ff7a59",
                mins(&now, 120),
                mins(&now, 180),
            ),
        ];
        let row = build_agenda(&evs, &now, false);
        let rects = row.card_rects();
        assert_eq!(rects.len(), 2, "one rect per stacked row");
        assert!(
            rects[0].rect.y + rects[0].rect.h <= rects[1].rect.y,
            "the rows overlap"
        );
        for cr in &rects {
            let (cx, cy) = centre(&cr.rect);
            let got = row.event_at(cx, cy).expect("row centre hit nothing");
            assert_eq!(got.title, title(cr.target));
        }
    }

    /// The summary row opens the conflict list, not one event's sheet.
    #[test]
    fn overflow_row_is_tappable_as_a_group() {
        let now = utc(2026, 9, 2, 9, 0);
        let (start, end) = (mins(&now, 120), mins(&now, 180));
        let evs: Vec<_> = ["One", "Two", "Three", "Four", "Five"]
            .iter()
            .map(|t| with(t, t, "#4f9cff", start.clone(), end.clone()))
            .collect();
        let row = build_agenda(&evs, &now, false);

        let rects = row.card_rects();
        assert_eq!(rects.len(), MAX_STACK_ROWS);
        let last = rects[MAX_STACK_ROWS - 1];
        let CardTarget::Overflow(hidden) = last.target else {
            panic!("the last rect is not the summary row");
        };
        assert_eq!(hidden.len(), 3);

        let (cx, cy) = centre(&last.rect);
        assert!(
            row.event_at(cx, cy).is_none(),
            "event_at claimed the summary row"
        );
        let got = row
            .overflow_at(cx, cy)
            .expect("overflow_at missed the summary");
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].title, "Three");

        let (_, y0) = centre(&rects[0].rect);
        assert!(
            row.overflow_at(cx, y0).is_none(),
            "overflow_at claimed an event row"
        );
    }

    #[test]
    fn clip_trims_to_the_viewport() {
        let left = NOW_BLOCK_W as f64;
        let r = Rect {
            x: left - 50.0,
            y: 0.0,
            w: 196.0,
            h: 10.0,
        };
        let c = clip_to_agenda(r).expect("partly visible");
        assert_eq!((c.x, c.w), (left, 146.0));
        assert!(
            clip_to_agenda(Rect {
                x: left - 196.0,
                ..r
            })
            .is_none()
        );
        let right = clip_to_agenda(Rect { x: 1900.0, ..r }).expect("partly visible");
        assert_eq!(right.w, 20.0);
    }
}
