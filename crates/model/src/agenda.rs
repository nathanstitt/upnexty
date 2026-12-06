//! The agenda row: a departure board of cards, not a proportional timeline.
//!
//! Every card has a fixed width and the cards are laid out left to right in
//! time order. The exception is the current slot, which is duration-scaled so
//! that the NOW bar's position in it is the elapsed fraction. (An earlier
//! proportional model put every event in a thin strip, merged short adjacent
//! events, and needed floating labels with collision avoidance.)
//!
//! This module owns every x position in the row. The template places each
//! entry from [`Card::x_px`] and [`Card::width_px`] through
//! [`CardRow::screen_x`]; the stylesheet does no horizontal layout. The NOW
//! bar, the elapsed shade and the tap rects come from the same numbers.

use jiff::{SignedDuration, Zoned, civil::Date};
use upnext_calendar::{Event, Rsvp};

use crate::format::{format_clock, format_range, same_day, short_duration};
use crate::{NOW_BLOCK_W, PANEL_WIDTH};

/// Fixed width of a non-current card.
pub const CARD_WIDTH_PX: f64 = 196.0;
/// Gap between cards, chips and separators in the row.
pub const CARD_GAP_PX: f64 = 14.0;
/// Blank rail before the first entry; included in [`Card::x_px`].
pub const CARD_PAD_PX: f64 = 18.0;

// Vertical geometry of the agenda band, for hit-testing. These mirror
// style.css and the view crate pins them to it: a card rect that drifts is
// wrong in a way nothing else notices.
/// `.ad-ribbon`, above the row.
pub const RIBBON_HEIGHT_PX: f64 = 40.0;
pub const AGENDA_HEIGHT_PX: f64 = 240.0;
/// `#agenda-row` padding-top.
pub const AGENDA_ROW_PAD_TOP: f64 = 10.0;
/// `#agenda-row` padding-bottom.
pub const AGENDA_ROW_PAD_BOT: f64 = 12.0;
/// A row entry's height: the band less the row's padding.
pub const CARD_HEIGHT_PX: f64 = AGENDA_HEIGHT_PX - AGENDA_ROW_PAD_TOP - AGENDA_ROW_PAD_BOT;

/// Width of a free-time chip.
pub const GAP_CHIP_WIDTH_PX: f64 = 86.0;

// Day heading widths: the dashed rule, 18px of padding, and the label.
//
// Stated, not measured by the renderer. When the row was a flex row, a heading
// took the width of its label while the model assumed 45px, and every heading
// left of the current slot moved the cards away from the NOW bar and the tap
// rects: 294px on 2026-11-12. A dated heading is set on two lines
// ("WEDNESDAY," / "NOV 11"), so the longest weekday bounds it.
pub const DAY_SEP_TODAY_WIDTH_PX: f64 = 106.0;
pub const DAY_SEP_TOMORROW_WIDTH_PX: f64 = 164.0;
pub const DAY_SEP_DATE_WIDTH_PX: f64 = 180.0;

/// Scale of the current slot: 6px/min makes a 1h meeting 360px.
pub const AGENDA_PX_PER_MIN: f64 = 6.0;
/// Floor so a 5-minute current event still reads.
pub const AGENDA_MIN_CUR_W: f64 = 150.0;

/// Width of a stack that does not contain now. A future conflict has no bar
/// to bisect, and scaling it would make a 4h conflict 1440px wide. It is wider
/// than a card because a stacked row carries a full time range.
pub const STACK_WIDTH_PX: f64 = 300.0;

/// Floor for a current stack. Every row must hold a two-line title, a time
/// range and a badge that overhangs the box; a 30-minute conflict scaled to
/// 180px made the rows collide (seen on the panel with 10:00-10:30 and
/// 10:20-10:30). The cost: in a floored slot the bar is no longer
/// proportional to minutes across the row.
pub const STACK_MIN_CUR_W: f64 = STACK_WIDTH_PX;

/// Events a stack shows before its last row becomes a summary of the rest.
/// The band is 218px; a fourth row is too short for a title and a time.
pub const MAX_STACK_ROWS: usize = 3;

/// Vertical gap between a stack's rows. A tap in it misses both rows.
pub const STACK_ROW_GAP_PX: f64 = 8.0;

/// Free time shorter than this gets no chip.
pub const GAP_MINUTES: i64 = 10;

/// The "soon" threshold. The left panel changes from FREE FOR to a countdown
/// inside it, and a card gets the amber "IN 5M" badge.
pub const IMMINENT_MINUTES: i64 = 10;

/// Visible width of the agenda (panel less the left block). The panel cannot
/// scroll, so layout is computed against this; see [`CardRow::offset_px`].
pub const AGENDA_VIEWPORT_PX: f64 = (PANEL_WIDTH - NOW_BLOCK_W) as f64;

/// Side of the square in the panel's top-left corner that raises the device
/// sheet. It sits over the clock, which has no other tap behaviour. Large
/// enough for a fingertip (the digitizer has about 5px of jitter), small
/// enough not to reach the weather or the agenda. Not signposted on purpose:
/// the sheet shows a password.
pub const CORNER_TAP_PX: f64 = 100.0;

/// Keeps the NOW bar off the right edge. A long current slot is wider than
/// the viewport (4h is 1440px).
pub const NOW_BAR_MARGIN_PX: f64 = 24.0;

const GAP: SignedDuration = SignedDuration::from_mins(GAP_MINUTES);
const IMMINENT: SignedDuration = SignedDuration::from_mins(IMMINENT_MINUTES);

/// A card's visual treatment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardState {
    Future,
    Past,
    Current,
    Soon,
}

impl CardState {
    /// The CSS modifier, with a leading space so the template can append it.
    pub fn class(self) -> &'static str {
        match self {
            CardState::Past => " past",
            CardState::Current => " current",
            CardState::Soon => " soon",
            CardState::Future => "",
        }
    }

    /// The badge treatment: filled for an in-progress card, outlined for an
    /// imminent one.
    pub fn badge_class(self) -> &'static str {
        match self {
            CardState::Current => "live",
            _ => "soon",
        }
    }
}

/// One entry in the agenda row.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    /// Position in the rail, before the row's scroll. Includes the leading
    /// [`CARD_PAD_PX`], so [`CardRow::screen_x`] is the whole mapping.
    pub x_px: f64,
    pub width_px: f64,
    pub kind: CardKind,
}

/// What an entry in the row is.
#[derive(Debug, Clone, PartialEq)]
pub enum CardKind {
    /// A single event.
    Event(Box<EventCard>),
    /// Free time between events.
    Gap(GapLabel),
    /// One or more events sharing a slot: a conflict, or the current event.
    Stack(Stack),
    /// A heading for the crossing into a new day: "Today", "Tomorrow",
    /// "Monday, Sep 1".
    DaySep(String),
}

/// The text on a free-time chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GapLabel {
    /// The elapsed half of a gap that contains now. Bare on purpose: how long
    /// ago the last event ended is true but not useful, and a number there
    /// reads as something upcoming.
    Elapsed,
    /// Free time with its length, e.g. "20m".
    Free(String),
    /// A gap into the next day. Labelled, not measured: "19h59m free" is
    /// arithmetic nobody reads.
    Overnight,
}

/// An event card, or one row of a stack.
#[derive(Debug, Clone, PartialEq)]
pub struct EventCard {
    pub event: Event,
    pub state: CardState,
    /// A tentative or unanswered invite.
    pub ghost: bool,
    /// "29M LEFT" on a current row, "IN 5M" when imminent, else empty.
    pub badge: String,
    /// The start time in the panel's clock format.
    pub start_text: String,
    /// The row's own start and end ("10:30 – 11:00 AM"), set only on a row of
    /// a stack. The rows share one slot and one NOW bar, so without it two
    /// meetings of different lengths look the same.
    pub range_text: String,
}

impl EventCard {
    fn new(event: &Event, state: CardState, clock24: bool) -> EventCard {
        EventCard {
            ghost: is_ghost(event),
            start_text: format_clock(&event.start, clock24),
            event: event.clone(),
            state,
            badge: String::new(),
            range_text: String::new(),
        }
    }

    /// See [`CardState::class`].
    pub fn state_class(&self) -> &'static str {
        self.state.class()
    }

    /// See [`CardState::badge_class`].
    pub fn badge_class(&self) -> &'static str {
        self.state.badge_class()
    }

    /// The event's length, e.g. "30M".
    pub fn duration_text(&self) -> String {
        short_duration(self.event.end.duration_since(&self.event.start)).to_uppercase()
    }

    /// The card's height, for drawing across it (the cancelled slash).
    pub fn height_px(&self) -> f64 {
        CARD_HEIGHT_PX
    }
}

/// Overlapping events in one slot. They share its width and split its
/// height, so one NOW bar bisects all of them at the same point.
#[derive(Debug, Clone, PartialEq)]
pub struct Stack {
    pub state: CardState,
    pub rows: Vec<StackRow>,
    /// How much of the slot's span has passed, 0–100. Zero unless the slot
    /// contains now.
    pub elapsed_pct: f64,
    /// `elapsed_pct` of the slot's width, rounded to the 0.1px the template
    /// prints. It is both the shade's width and the bar's distance into the
    /// slot, so the two cannot disagree.
    pub elapsed_px: f64,
}

impl Stack {
    /// See [`CardState::class`].
    pub fn state_class(&self) -> &'static str {
        self.state.class()
    }

    /// The row count as a class (" n2"). The engine has no `:has()` or
    /// container queries, so the stylesheet cannot count the rows itself.
    pub fn rows_class(&self) -> String {
        format!(" n{}", self.rows.len())
    }
}

/// One row of a stack.
#[derive(Debug, Clone, PartialEq)]
pub enum StackRow {
    Event(Box<EventCard>),
    /// The events past the row cap. A tap opens a sheet listing them, so the
    /// cap hides them from the row without making them unreachable.
    Overflow(Vec<Event>),
}

impl StackRow {
    /// The event this row stands for, if it is a single event.
    pub fn event(&self) -> Option<&EventCard> {
        match self {
            StackRow::Event(c) => Some(c.as_ref()),
            StackRow::Overflow(_) => None,
        }
    }

    /// The summary row's label: the hidden titles, joined. CSS clamps it to
    /// one line; a title says more than a count.
    pub fn overflow_text(&self) -> String {
        match self {
            StackRow::Overflow(evs) => evs
                .iter()
                .map(|e| e.title.as_str())
                .collect::<Vec<_>>()
                .join(" · "),
            StackRow::Event(_) => String::new(),
        }
    }
}

impl Card {
    pub fn is_gap(&self) -> bool {
        matches!(self.kind, CardKind::Gap(_))
    }

    pub fn is_stack(&self) -> bool {
        matches!(self.kind, CardKind::Stack(_))
    }

    pub fn is_day_sep(&self) -> bool {
        matches!(self.kind, CardKind::DaySep(_))
    }

    /// The card's state; `None` for a chip or a heading.
    pub fn state(&self) -> Option<CardState> {
        match &self.kind {
            CardKind::Event(c) => Some(c.state),
            CardKind::Stack(s) => Some(s.state),
            CardKind::Gap(_) | CardKind::DaySep(_) => None,
        }
    }

    /// A day heading's label as the lines it is set on: one for "Today" and
    /// "Tomorrow", two for a dated heading, split after the weekday. Empty for
    /// other kinds.
    pub fn sep_lines(&self) -> Vec<String> {
        let CardKind::DaySep(text) = &self.kind else {
            return Vec::new();
        };
        match text.split_once(", ") {
            Some((day, date)) => vec![format!("{day},"), date.to_owned()],
            None => vec![text.clone()],
        }
    }
}

/// The laid-out agenda.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CardRow {
    pub cards: Vec<Card>,
    /// How far the row is scrolled left, as a number <= 0. It reaches the page
    /// through [`screen_x`](Self::screen_x): a static render of the
    /// reference's `scrollLeft`.
    pub offset_px: f64,
    /// The centre of the NOW bar, in viewport coordinates. It sweeps across
    /// the entry that contains now; see [`build_agenda`].
    pub now_bar_x_px: f64,
}

impl CardRow {
    /// An entry's left edge in the agenda viewport (`#timeline-zone`). The
    /// template, the tap rects and the NOW bar all use it.
    pub fn screen_x(&self, c: &Card) -> f64 {
        no_neg_zero(c.x_px + self.offset_px)
    }
}

/// -0.0 prints as "-0.0px": valid CSS, but it reads as a bug in the golden.
fn no_neg_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// The stated width of a day heading with this label.
fn day_sep_width(text: &str) -> f64 {
    match text {
        "Today" => DAY_SEP_TODAY_WIDTH_PX,
        "Tomorrow" => DAY_SEP_TOMORROW_WIDTH_PX,
        _ => DAY_SEP_DATE_WIDTH_PX,
    }
}

/// Appends entries left to right and keeps the walk's state.
struct RowBuilder<'a> {
    cards: Vec<Card>,
    x: f64,
    /// The date of the last entry placed, for day headings.
    last_day: Date,
    /// Cancelled events not yet placed, in start order.
    cancelled: std::collections::VecDeque<&'a Event>,
    now: &'a Zoned,
    clock24: bool,
}

impl RowBuilder<'_> {
    /// Appends an entry at the current x; returns its index.
    fn push(&mut self, width: f64, kind: CardKind) -> usize {
        self.cards.push(Card {
            x_px: self.x,
            width_px: width,
            kind,
        });
        self.x += width + CARD_GAP_PX;
        self.cards.len() - 1
    }

    fn day_sep(&mut self, text: String) {
        self.push(day_sep_width(&text), CardKind::DaySep(text));
    }

    /// Places the pending cancelled cards, in start order, while `take`
    /// accepts the next one (it gets the event and the current `last_day`).
    /// A card on a day the row has not reached gets that day's heading first,
    /// so a day whose only event was cancelled is still labelled.
    fn emit_cancelled(&mut self, take: impl Fn(&Event, Date) -> bool) {
        while let Some(&e) = self.cancelled.front() {
            if !take(e, self.last_day) {
                break;
            }
            self.cancelled.pop_front();
            let day = e.start.date();
            if day != self.last_day {
                self.day_sep(day_heading(&e.start, self.now));
                self.last_day = day;
            }
            let state = if e.end <= *self.now {
                CardState::Past
            } else {
                CardState::Future
            };
            let mut card = EventCard::new(e, state, self.clock24);
            card.ghost = false;
            self.push(CARD_WIDTH_PX, CardKind::Event(Box::new(card)));
        }
    }
}

/// Lays out timed events as cards, scrolls the row so that the entry
/// containing now is in view, and places the NOW bar in it.
///
/// The bar sweeps left to right across the entry that contains now (the
/// current meeting or the free-time chip); when that entry ends the row
/// shifts by a whole entry and the bar starts again at the next one's left
/// edge. So the bar's position in a card is how much of it has passed.
///
/// One event before the anchor stays on screen for context. When there is
/// none, the anchor is flush left: an earlier layout kept a fixed 462px lead
/// pad, dead space across a third of the panel on a quiet morning.
///
/// `events` must be sorted by start and contain no all-day events (those are
/// in the ribbon). `now` must be in the panel's zone: day headings ask a
/// wall-clock question.
pub fn build_agenda(events: &[Event], now: &Zoned, clock24: bool) -> CardRow {
    // Cancelled events are shown but not counted: no clustering, free time or
    // NOW anchor, so the row's arithmetic is as if they were absent. Each is
    // slotted in as its own card at its place in time.
    let (cancelled, live): (Vec<&Event>, Vec<&Event>) = events.iter().partition(|e| e.cancelled);

    // Overlapping events collapse into one slot: side by side they would read
    // as a sequence when they are a conflict.
    let clusters = cluster_overlapping(&live);

    let mut b = RowBuilder {
        cards: Vec::new(),
        x: CARD_PAD_PX,
        // Seeded from now, so the crossing out of today is marked before the
        // overnight chip, and even when nothing today survived.
        last_day: now.date(),
        cancelled: cancelled.into(),
        now,
        clock24,
    };

    // The anchor is the entry containing now, and how far into it the bar
    // sits.
    let mut anchor: Option<(usize, f64)> = None;

    // The boundary between entries. It starts at now, so the span before the
    // first event is an entry like any other: when it started at the first
    // event, at 16:25 tomorrow's 08:30 sat flush against the NOW bar with no
    // chip or heading, and read as imminent. If the first event is already
    // over (the parser keeps the last one however long ago it ended), it
    // starts at that event's end.
    let mut prev_end = match live.first() {
        Some(e) if e.end <= *now => e.end.clone(),
        _ => now.clone(),
    };

    // A day with nothing left in it gets its own heading. Without it the row
    // opens on the overnight chip beside the bar, which at 09:38 read as
    // evening.
    if !clusters.is_empty() && !any_remaining_today(&clusters, now) {
        b.day_sep("Today".to_owned());
    }

    for cluster in &clusters {
        // The first event is the earliest (input is sorted); the hull's end is
        // what the boundary advances to.
        let e = cluster[0];
        let cluster_end = cluster_hull_end(cluster);
        let is_current = e.start <= *now && *cluster_end > *now;
        let now_in_gap = *now >= prev_end && *now < e.start;

        // A cancelled card on the current day goes before the free-time chip,
        // so it stays with its day when the chip runs overnight. Except one
        // still to come inside a gap that contains now: before the chip it
        // would sit left of the bar and read as past, so it waits.
        let straddles = !is_current && e.start.duration_since(&prev_end) >= GAP && now_in_gap;
        b.emit_cancelled(|c, last_day| {
            c.start < e.start && c.start.date() == last_day && !(straddles && c.start >= *now)
        });

        if !is_current {
            let gap = e.start.duration_since(&prev_end);
            if gap >= GAP {
                if now_in_gap {
                    // A gap that contains now is two entries: the part spent
                    // and the part to come. As one chip, an event that ended
                    // hours ago looked as if it had just ended.
                    //
                    // The elapsed half only when there is something elapsed:
                    // with no history prev_end is now, and the chip was "1m".
                    if now.duration_since(&prev_end) >= GAP {
                        b.push(GAP_CHIP_WIDTH_PX, CardKind::Gap(GapLabel::Elapsed));
                    }

                    // The bar sits between the two halves.
                    anchor = Some((b.cards.len(), 0.0));

                    let overnight = !same_day(now, &e.start);
                    // When the span ahead runs overnight, cancelled cards
                    // still to come today go here, right of the bar and
                    // before the overnight chip, on their own day.
                    if overnight {
                        b.emit_cancelled(|c, last_day| {
                            c.start < e.start && c.start.date() == last_day
                        });
                    }
                    let label = if overnight {
                        GapLabel::Overnight
                    } else {
                        GapLabel::Free(short_duration(e.start.duration_since(now)))
                    };
                    b.push(GAP_CHIP_WIDTH_PX, CardKind::Gap(label));
                } else {
                    // A gap into another day is long enough that its length
                    // is not information anyone acts on.
                    let label = if same_day(&prev_end, &e.start) {
                        GapLabel::Free(short_duration(gap))
                    } else {
                        GapLabel::Overnight
                    };
                    b.push(GAP_CHIP_WIDTH_PX, CardKind::Gap(label));
                }
            }
        }

        // The other cancelled cards before this entry, after the chip: later
        // today inside a gap that contains now, or on a later day.
        b.emit_cancelled(|c, _| c.start < e.start);

        // The day heading comes after the free time before it: the elapsed
        // half of a straddling gap is today's, and "Tomorrow" in front of it
        // would mislabel those hours.
        let day = e.start.date();
        if day != b.last_day {
            b.day_sep(day_heading(&e.start, now));
        }
        b.last_day = day;
        // The hull's end, never backwards: taking each event's own end let an
        // event nested inside a longer one rewind the boundary, and the next
        // gap over-reported.
        prev_end = cluster_end.clone();

        // A conflict, or the current event: one slot. A single current event
        // goes through the stack too, so the bar can sweep it.
        if cluster.len() > 1 || is_current {
            let (stack, width) = build_stack(cluster, now, clock24);
            let elapsed = stack.elapsed_px;
            let idx = b.push(width, CardKind::Stack(stack));
            if is_current {
                anchor = Some((idx, elapsed));
            } else if anchor.is_none() && e.start > *now {
                anchor = Some((idx, 0.0));
            }
            continue;
        }

        let until = e.start.duration_since(now);
        let state = if e.end <= *now {
            CardState::Past
        } else if until <= IMMINENT {
            CardState::Soon
        } else {
            CardState::Future
        };
        let mut card = EventCard::new(e, state, clock24);
        if state == CardState::Soon {
            card.badge = format!("IN {}", short_duration(until));
        }
        let idx = b.push(CARD_WIDTH_PX, CardKind::Event(Box::new(card)));
        // The first upcoming card anchors now when now is in no event or
        // chip (a day that has not started). The bar parks at its left edge.
        if anchor.is_none() && e.start > *now {
            anchor = Some((idx, 0.0));
        }
    }
    // Cancelled events after the last live one.
    b.emit_cancelled(|_, _| true);

    let mut row = CardRow {
        cards: b.cards,
        ..CardRow::default()
    };

    // The bar may not pass this x: beyond it, it would leave the panel.
    const BAR_LIMIT: f64 = AGENDA_VIEWPORT_PX - NOW_BAR_MARGIN_PX;

    let Some((anchor_idx, sweep_px)) = anchor else {
        // Nothing ahead: the day is over. Show the row's tail, with the bar
        // just past the last card.
        let rail_end = b.x - CARD_GAP_PX;
        row.offset_px = no_neg_zero((BAR_LIMIT - rail_end).min(0.0));
        row.now_bar_x_px = rail_end + row.offset_px;
        return row;
    };

    // Scroll so the last event card before the anchor is leftmost, or the
    // anchor is flush left when nothing precedes it. Back to an event card,
    // not one entry: the entries just before the anchor may be chips, and
    // stopping at one scrolled the event, the context, off the left edge.
    // Shifting by whole entries is what holds the row still while the bar
    // sweeps.
    let mut leftmost = anchor_idx;
    for i in (0..anchor_idx).rev() {
        leftmost = i;
        if matches!(row.cards[i].kind, CardKind::Event(_) | CardKind::Stack(_)) {
            // A day heading belongs to the entries after it: without it a
            // finished card shows with no "Today" label, the one case that
            // heading is for.
            if i > 0 && row.cards[i - 1].is_day_sep() {
                leftmost = i - 1;
            }
            break;
        }
    }
    // Never shift right: that would open a blank strip at the left edge.
    row.offset_px = no_neg_zero((CARD_PAD_PX - row.cards[leftmost].x_px).min(0.0));

    // The bar: the anchor's left edge plus how far now is into it, through
    // the mapping that places the cards.
    row.now_bar_x_px = row.screen_x(&row.cards[anchor_idx]) + sweep_px;

    // A long current slot is wider than the panel, and the sweep would carry
    // the bar off the edge. Scroll on by the excess instead of stopping the
    // bar: a stopped bar parts from the shade, which keeps going.
    let over = row.now_bar_x_px - BAR_LIMIT;
    if over > 0.0 {
        row.offset_px -= over;
        row.now_bar_x_px = BAR_LIMIT;
    }
    row
}

/// Groups events whose spans intersect, transitively: if A overlaps B and B
/// overlaps C, all three are one conflict even when A and C do not touch.
///
/// `events` must be sorted by start. The running end is the cluster's
/// maximum: a short event nested in a long one must not close the cluster.
fn cluster_overlapping<'a>(events: &[&'a Event]) -> Vec<Vec<&'a Event>> {
    let mut out: Vec<Vec<&Event>> = Vec::new();
    for &e in events {
        if let Some(last) = out.last_mut()
            && e.start < *cluster_hull_end(last)
        {
            last.push(e);
            continue;
        }
        out.push(vec![e]);
    }
    out
}

/// The latest end in a non-empty cluster. A cluster is sorted by start, not
/// by end.
fn cluster_hull_end<'a>(cluster: &[&'a Event]) -> &'a Zoned {
    cluster
        .iter()
        .map(|e| &e.end)
        .max()
        .expect("a cluster always holds at least one event")
}

/// Packs a cluster into one slot, rows stacked vertically so the conflict
/// reads as a conflict. Returns the stack and its width.
///
/// The slot spans the earliest start to the latest end. When it contains now
/// it is duration-scaled, so the one NOW bar's position across it is elapsed
/// time, down to a floor: below [`STACK_MIN_CUR_W`] rows collide, which is a
/// worse lie than an approximate bar. Elsewhere it has [`STACK_WIDTH_PX`].
///
/// Past [`MAX_STACK_ROWS`] the last row summarizes the rest.
fn build_stack(evs: &[&Event], now: &Zoned, clock24: bool) -> (Stack, f64) {
    let start = &evs[0].start;
    let end = cluster_hull_end(evs);
    let span = end.duration_since(start);
    let is_current = start <= now && end > now;

    let state = if end <= now {
        CardState::Past
    } else if is_current {
        CardState::Current
    } else if start.duration_since(now) <= IMMINENT {
        CardState::Soon
    } else {
        CardState::Future
    };

    let mut stack = Stack {
        state,
        rows: Vec::new(),
        elapsed_pct: 0.0,
        elapsed_px: 0.0,
    };

    let width = if is_current {
        // A single current event is an ordinary card and takes the card
        // floor; only a real stack needs the wider one, or every current card
        // would be 300px.
        let floor = if evs.len() > 1 {
            STACK_MIN_CUR_W
        } else {
            AGENDA_MIN_CUR_W
        };
        let width = (span.as_secs_f64() / 60.0 * AGENDA_PX_PER_MIN).max(floor);
        if span > SignedDuration::ZERO {
            let pct = now.duration_since(start).as_secs_f64() / span.as_secs_f64() * 100.0;
            stack.elapsed_pct = pct.clamp(0.0, 100.0);
            stack.elapsed_px = (stack.elapsed_pct / 100.0 * width * 10.0).round() / 10.0;
        }
        width
    } else {
        STACK_WIDTH_PX
    };

    // With more events than rows, the last row is the remainder.
    let (shown, rest) = if evs.len() > MAX_STACK_ROWS {
        evs.split_at(MAX_STACK_ROWS - 1)
    } else {
        (evs, &[][..])
    };

    for e in shown {
        let mut row = EventCard::new(e, state, clock24);
        // Each row states its own end. Drawing each row to its own width was
        // tried and is worse: the narrow row's title wraps and truncates.
        row.range_text = format_range(&e.start, &e.end, clock24);
        // How much is left of something running, or how long until something
        // imminent starts.
        if is_current && e.end > *now {
            row.badge = format!("{} LEFT", short_duration(e.end.duration_since(now)));
        } else if state == CardState::Soon {
            row.badge = format!("IN {}", short_duration(e.start.duration_since(now)));
        }
        stack.rows.push(StackRow::Event(Box::new(row)));
    }
    if !rest.is_empty() {
        stack.rows.push(StackRow::Overflow(
            rest.iter().map(|&e| e.clone()).collect(),
        ));
    }
    (stack, width)
}

fn is_ghost(e: &Event) -> bool {
    matches!(e.status, Rsvp::Tentative | Rsvp::NeedsAction)
}

/// Whether some cluster is still to come, or still running, today. One that
/// started yesterday and is still running counts: a "Today" heading in front
/// of a running meeting is noise.
fn any_remaining_today(clusters: &[Vec<&Event>], now: &Zoned) -> bool {
    clusters
        .iter()
        .any(|c| *cluster_hull_end(c) > *now && (same_day(&c[0].start, now) || c[0].start <= *now))
}

/// A day heading's label: "Today", "Tomorrow", or "Monday, Sep 1".
fn day_heading(d: &Zoned, now: &Zoned) -> String {
    if same_day(d, now) {
        return "Today".to_owned();
    }
    if now.date().tomorrow().is_ok_and(|t| t == d.date()) {
        return "Tomorrow".to_owned();
    }
    d.strftime("%A, %b %-d").to_string()
}

#[cfg(test)]
#[path = "agenda_tests.rs"]
mod tests;
