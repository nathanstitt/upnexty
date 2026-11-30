package model

import (
	"fmt"
	"math"
	"strings"
	"time"

	"github.com/nathanstitt/upnexty/internal/calendar"
)

// Agenda geometry, ported from the pi-dashboard reference (app.js/style.css).
//
// The agenda is a departure board, not a proportional timeline: every card is a
// fixed width regardless of duration, laid out left to right in time order. The
// exception is the current slot, which IS duration-scaled so the NOW bar maps
// elapsed progress across it.
//
// This replaces an earlier proportional-timeline model, where card X and width
// came from the event's position in a time window. That put every event in a
// thin strip, merged short adjacent events into one shape, and needed floating
// labels with collision avoidance -- all of which the card layout removes by
// construction.
const (
	CardWidthPx = 196 // fixed width of a non-current card
	CardGapPx   = 14  // gap between cards, chips, and separators in the row
	CardPadPx   = 18  // blank rail before the first entry; included in Card.XPx

	// Vertical geometry of the agenda band, needed to hit-test a tap against a
	// card. These mirror style.css and are pinned to it by
	// TestStylesheetMatchesModelGeometry -- a card's rect is wrong in a way
	// nothing else notices if they drift.
	RibbonHeightPx  = 40 // .ad-ribbon, above the row
	AgendaHeightPx  = 240
	AgendaRowPadTop = 10 // #agenda-row padding-top
	AgendaRowPadBot = 12 // #agenda-row padding-bottom
	// CardHeightPx is a row entry's height: the band less the row's padding.
	CardHeightPx = AgendaHeightPx - AgendaRowPadTop - AgendaRowPadBot

	GapChipWidthPx = 86 // width of a free-time chip

	// Day heading widths: the dashed rule, 18px of padding, and the label.
	//
	// These are stated, not measured from the text by the renderer. The row
	// used to be a flex row in which a heading took the width of its label
	// while this file assumed 45px, so every heading left of the current slot
	// moved the cards right of where the NOW bar and the tap rects were
	// computed -- 294px on 2026-11-12, with two headings in front of a meeting.
	// A dated heading is set on two lines ("WEDNESDAY," / "NOV 11") so its
	// width is bounded by the longest weekday rather than by the whole string.
	// TestDayHeadingLabelsFitTheirBoxes checks the ink against these.
	DaySepTodayWidthPx    = 106
	DaySepTomorrowWidthPx = 164
	DaySepDateWidthPx     = 180

	// The current slot is duration-scaled so the NOW bar's position within it
	// tracks elapsed time. 6px/min makes a 1h meeting ~360px.
	AgendaPxPerMin = 6.0
	AgendaMinCurW  = 150.0 // floor so a 5-minute current event still reads

	// StackWidthPx is the width of a stack that does not contain now. Duration
	// scaling exists so the NOW bar can map elapsed progress across the current
	// slot; a future cluster has no bar to bisect, and scaling it would make a
	// 4h conflict 1440px wide and swallow the rest of the row.
	//
	// It is wider than a single card because a stacked row carries a full time
	// range rather than just a start ("10:30 - 11:00 AM"), and that line has to
	// fit on one line beside a title set at 21px.
	StackWidthPx = 300.0

	// StackMinCurW is the floor for a *stacked* current slot, where AgendaMinCurW
	// is too narrow to be the floor it is for a single card. A stack packs its
	// events vertically into the slot, so every row has to hold a two-line title,
	// a full time range, and a badge that overhangs the box by design
	// (.evt-badge, right: -18px) within whatever width the slot gets. Duration
	// scaling does not know that: a 30-minute conflict scales to 180px, under
	// even CardWidthPx, and the rows collide with each other and with the
	// neighbouring card. Observed on the panel with a 10:00-10:30 meeting and the
	// 10:20-10:30 one inside it.
	//
	// It matches StackWidthPx because the content is the same content, and a
	// current stack should not be narrower than the future stack it becomes the
	// past of. The cost is that the NOW bar inside a floored slot no longer maps
	// elapsed time to horizontal position -- see buildStack.
	StackMinCurW = StackWidthPx

	// MaxStackRows is how many events a stack shows before the last row becomes
	// a summary of the rest. Three is what fits: the band is 218px, and a
	// fourth row would leave each card too short for a title and a time.
	MaxStackRows = 3

	// StackRowGapPx is the vertical gap between a stack's rows. It is subtracted
	// when hit-testing, so a tap in the space between two rows misses both
	// rather than landing on whichever one absorbed it.
	StackRowGapPx = 8

	GapMinutes = 10 // free time shorter than this is not worth a chip
	// ImminentMinutes is the "soon" threshold, used for two things: the left
	// panel switches from FREE FOR to a countdown inside it (nowblock.go), and a
	// card gets the amber "IN 5M" badge. Lowering it widens the FREE FOR window
	// and narrows the countdown -- at 10, a gap only stops reading as free time
	// in the last ten minutes.
	ImminentMinutes = 10

	// AgendaViewportPx is the visible width of the agenda (panel minus the
	// left block). Layout is computed against this because the panel has no
	// client-side scrolling -- see CardRow.OffsetPx.
	AgendaViewportPx = PanelWidth - NowBlockW // 1540

	// CornerTapPx is the side of the square in the panel's top-left corner that
	// raises the device sheet. It sits over the clock, which has no other tap
	// behaviour, so nothing is displaced.
	//
	// 100px is a deliberate compromise: large enough to hit reliably with a
	// fingertip on glass (the digitizer reports ~5px of jitter), small enough
	// that it does not reach the weather widget below or the agenda to its
	// right. It is also not signposted -- this is a maintenance affordance, not
	// a feature, and a visible control would invite taps that raise a sheet
	// showing a password on a wall.
	CornerTapPx = 100.0

	// NowBarMarginPx keeps the sweeping bar off the right edge. The current
	// slot is duration-scaled at AgendaPxPerMin, so a long meeting is wider
	// than the viewport (4h is 1440px) and the bar would otherwise sweep off
	// the panel entirely partway through it.
	NowBarMarginPx = 24.0
)

// CardKind distinguishes the entry types in the agenda row.
type CardKind int

const (
	CardEvent  CardKind = iota // a single event
	CardGap                    // free time between events
	CardStack                  // one or more in-progress events sharing a slot
	CardDaySep                 // a rule marking the crossing into a new day
)

// CardState drives the card's visual treatment.
type CardState int

const (
	StateFuture CardState = iota
	StatePast
	StateCurrent
	StateSoon
)

// Card is one entry in the agenda row.
type Card struct {
	Kind  CardKind
	State CardState

	Event calendar.Event // zero for non-event kinds

	// XPx and WidthPx are position and width within the rail, before the row
	// is shifted by CardRow.OffsetPx. XPx includes the rail's leading
	// CardPadPx, so CardRow.ScreenX is the whole of the mapping to the panel.
	// The template places every entry from these two values; the stylesheet
	// does no horizontal layout in the row.
	XPx     float64
	WidthPx float64

	Ghost bool   // a tentative or unaccepted invite
	Badge string // "29M LEFT" on a current card, "IN 5M" when imminent

	GapText string // duration on a free-time chip, e.g. "20m"; empty when Overnight
	// Overnight marks a gap that runs to the next day. Such a span is labelled
	// rather than measured: "19h59m free" is arithmetic nobody reads, and the
	// useful fact is simply that the day is over.
	Overnight bool
	SepText   string // "Tomorrow", "Monday, Sep 1" on a day separator

	// Stacked holds the overlapping events when Kind is CardStack. They share
	// the slot's width and split its height, so one NOW bar bisects all of them
	// at the same elapsed boundary.
	Stacked []Card

	// Overflow marks a stacked child that stands for the events beyond the row
	// cap rather than for one event: its Event is zero and Title carries their
	// joined titles. Tapping it opens a sheet listing them, so capping the rows
	// hides the events from the row without making them unreachable.
	Overflow []calendar.Event

	// ElapsedPct is how much of a CardStack's span has passed. Zero unless the
	// stack contains now.
	ElapsedPct float64
	// ElapsedPx is ElapsedPct of WidthPx, rounded to the 0.1px the template
	// prints. It is both the width of the shade and the NOW bar's distance into
	// the slot, so the two cannot disagree.
	ElapsedPx float64

	startText string // start time in the configured clock format
	// rangeText is the row's own start and end, set only on a stacked child.
	// The rows of a stack share one slot and one NOW bar, so without it two
	// meetings of different lengths are indistinguishable.
	rangeText string
}

// CardRow is the laid-out agenda.
type CardRow struct {
	Cards []Card

	// OffsetPx is how far the row is scrolled left, as a negative number. It
	// reaches the page through ScreenX, reproducing the reference's scrollLeft
	// in a static render.
	OffsetPx float64

	// NowBarXPx is the centre of the NOW bar, in viewport coordinates. It is
	// not a constant: the bar sweeps across whichever entry contains now, and
	// the row shifts a whole entry at a time. See BuildAgenda.
	NowBarXPx float64
}

// ScreenX is an entry's left edge in the agenda viewport (#timeline-zone).
// The template, the tap rects and the NOW bar all go through it.
func (r CardRow) ScreenX(c Card) float64 {
	return c.XPx + r.OffsetPx + 0 // + 0 normalizes negative zero
}

// daySepWidth is the stated width of a day heading with this label.
func daySepWidth(text string) float64 {
	switch text {
	case "Today":
		return DaySepTodayWidthPx
	case "Tomorrow":
		return DaySepTomorrowWidthPx
	}
	return DaySepDateWidthPx
}

// daySep builds a day heading at x.
func daySep(x float64, text string) Card {
	return Card{Kind: CardDaySep, XPx: x, WidthPx: daySepWidth(text), SepText: text}
}

// SepLines is a day heading's label as the lines it is set on: one for
// "Today" and "Tomorrow", two for a dated heading, split after the weekday.
func (c Card) SepLines() []string {
	if day, date, ok := strings.Cut(c.SepText, ", "); ok {
		return []string{day + ",", date}
	}
	return []string{c.SepText}
}

// BuildAgenda lays out timed events as cards, scrolls the row so the entry
// containing the present moment is in view, and places the NOW bar within it.
//
// The bar is not pinned to a fixed fraction of the viewport. It sweeps
// left-to-right across whichever entry contains now -- the in-progress meeting
// or the free-time chip -- tracking elapsed time, and when that entry ends the
// row shifts by a whole entry and the bar resets to the left edge of the next
// one. So the bar's motion means something: its position within a card is how
// much of that card has passed.
//
// Exactly one entry before the anchor stays on screen for context. When the
// anchor is the day's first entry there is nothing to show, and it sits flush
// at the left edge rather than being pushed right by blank rail -- an earlier
// layout reserved a fixed 462px lead pad for that case, which rendered as dead
// space across nearly a third of the panel on a quiet morning.
//
// events must be sorted by start time and must exclude all-day entries (those
// render in the ribbon above the row). clock24 selects the card time format.
func BuildAgenda(events []calendar.Event, now time.Time, clock24 bool) CardRow {
	var row CardRow
	x := float64(CardPadPx)

	// The anchor is the entry containing now. anchorIdx indexes row.Cards;
	// anchorSweepPx is how far into that entry the bar sits. Both are resolved
	// while walking the cards, then turned into the row offset and bar
	// position once the whole row is laid out.
	anchorIdx := -1
	anchorSweepPx := 0.0

	// Cancelled events are shown but not counted: they take no part in
	// clustering, free time, or the NOW anchor, so the row's arithmetic is the
	// same as if they were absent. Each is slotted in as its own struck-through
	// card at its place in time -- see emitCancelled.
	var cancelled []calendar.Event
	live := make([]calendar.Event, 0, len(events))
	for _, e := range events {
		if e.Cancelled {
			cancelled = append(cancelled, e)
		} else {
			live = append(live, e)
		}
	}
	events = live

	// Overlapping events collapse into one stacked slot rather than sitting
	// side by side, which would read as a sequence when it is a conflict.
	clusters := clusterOverlapping(events)

	// Seed the walk from the present rather than from the first event, so the
	// span between now and whatever is next is an entry like any other.
	//
	// Gating on i > 0 meant the row opened flush against the first card
	// whenever today's events had all passed: the parser drops events that
	// ended over an hour ago, so tomorrow morning's 08:30 became index 0 and
	// the sixteen hours in front of it produced neither a gap chip nor a day
	// separator. At 16:25 the panel showed "Exercise class 08:30" hard against
	// the NOW bar, which reads as starting imminently.
	//
	// lastDay is seeded the same way, so the crossing into tomorrow is marked
	// even when nothing today survived.
	// prevEnd walks the boundary between entries. It starts at the first
	// event's end when that event is already finished -- the parser keeps the
	// last one however long ago it ended -- and at now otherwise, so a day with
	// no history still gets a chip for the span in front of it.
	prevEnd := now
	if len(events) > 0 && !events[0].End.After(now) {
		prevEnd = events[0].End
	}
	// Seeded from now, not prevEnd: the separator marks the crossing out of
	// today, and it must be emitted before the overnight chip rather than
	// after it.
	lastDay := now.Format("2006-01-02")

	// emitCancelled appends the pending cancelled cards, in start order, while
	// take accepts the next one. A card on a day the row has not reached yet
	// gets that day's heading first, so a day whose only event was cancelled
	// is still labelled.
	emitCancelled := func(take func(calendar.Event) bool) {
		for len(cancelled) > 0 && take(cancelled[0]) {
			e := cancelled[0]
			cancelled = cancelled[1:]
			if day := e.Start.Format("2006-01-02"); day != lastDay {
				sep := daySep(x, dayHeading(e.Start, now))
				row.Cards = append(row.Cards, sep)
				x += sep.WidthPx + CardGapPx
				lastDay = day
			}
			c := Card{Kind: CardEvent, Event: e, XPx: x, WidthPx: CardWidthPx, State: StateFuture}
			c.startText = formatClock(e.Start, clock24)
			if !e.End.After(now) {
				c.State = StatePast
			}
			row.Cards = append(row.Cards, c)
			x += c.WidthPx + CardGapPx
		}
	}

	// A day with nothing left in it gets its own heading. Without one the row
	// opens on the overnight chip with the NOW bar hard against it, and at
	// 09:38 that reads as evening: OVERNIGHT next to NOW says the day is
	// nearly over. "Today" in front of the row says the section is today's
	// and that it is empty, the same way "Tomorrow" labels the next one. Only
	// when nothing today remains -- with events still to come, the cards
	// themselves say what day it is.
	if len(clusters) > 0 && !anyRemainingToday(clusters, now) {
		sep := daySep(x, "Today")
		row.Cards = append(row.Cards, sep)
		x += sep.WidthPx + CardGapPx
	}
	for _, cluster := range clusters {
		// The cluster's first event is its earliest -- input is sorted by start
		// -- so it is what the gap and day-separator arithmetic reads. clusterEnd
		// is the hull's end, which is what the boundary advances to.
		e := cluster[0]
		clusterEnd := clusterHullEnd(cluster)
		isCurrent := !e.Start.After(now) && clusterEnd.After(now)

		// A cancelled card on the current day goes in front of the free-time
		// chip, so it stays with the day it belongs to when the chip runs
		// overnight. The exception is one still to come inside a gap that
		// contains now: in front of the chip it would sit left of the NOW bar
		// and read as past, so it waits for the chip (below).
		straddles := !isCurrent && e.Start.Sub(prevEnd) >= GapMinutes*time.Minute &&
			!now.Before(prevEnd) && now.Before(e.Start)
		emitCancelled(func(c calendar.Event) bool {
			return c.Start.Before(e.Start) && c.Start.Format("2006-01-02") == lastDay &&
				!(straddles && !c.Start.Before(now))
		})

		// Free-time chip between entries separated by more than GapMinutes.
		if !isCurrent {
			gap := e.Start.Sub(prevEnd)
			split := false
			if gap >= GapMinutes*time.Minute {
				// A gap straddling the present is two entries, not one: the
				// part already spent and the part still to come. Rendering it
				// as a single chip put the whole span on one side of the NOW
				// bar, so an event that finished hours ago appeared to have
				// just ended.
				if !now.Before(prevEnd) && now.Before(e.Start) {
					// The elapsed half only when there is something elapsed to
					// show. With no history prevEnd is now, and emitting it
					// anyway produced a "1m free" chip for a span of zero.
					//
					// Deliberately unlabelled. How long ago the last event
					// finished is true but not useful -- nobody acts on "3h30m
					// free" for time already spent, and printing it invites
					// reading the number as something upcoming. The striped box
					// alone says "nothing here", which is the whole message.
					if now.Sub(prevEnd) >= GapMinutes*time.Minute {
						row.Cards = append(row.Cards, Card{
							Kind: CardGap, XPx: x, WidthPx: GapChipWidthPx,
						})
						x += GapChipWidthPx + CardGapPx
					}

					// The bar sits between the two halves.
					anchorIdx = len(row.Cards)
					anchorSweepPx = 0

					// When the span ahead runs overnight, cancelled cards
					// still to come today go here, right of the bar and before
					// the overnight chip, so they stay on their own day. A
					// same-day span keeps them after its chip.
					if !sameDay(now, e.Start) {
						emitCancelled(func(c calendar.Event) bool {
							return c.Start.Before(e.Start) && c.Start.Format("2006-01-02") == lastDay
						})
					}

					ahead := Card{Kind: CardGap, XPx: x, WidthPx: GapChipWidthPx}
					if !sameDay(now, e.Start) {
						ahead.Overnight = true
					} else {
						ahead.GapText = shortDuration(e.Start.Sub(now))
					}
					row.Cards = append(row.Cards, ahead)
					x += GapChipWidthPx + CardGapPx
					split = true
				}

				if !split {
					chip := Card{Kind: CardGap, XPx: x, WidthPx: GapChipWidthPx}
					// A gap that crosses into another day reads as "overnight"
					// rather than as a duration: the span is long enough that
					// its exact length is not information anyone acts on.
					if !sameDay(prevEnd, e.Start) {
						chip.Overnight = true
					} else {
						chip.GapText = shortDuration(gap)
					}
					row.Cards = append(row.Cards, chip)
					x += GapChipWidthPx + CardGapPx
				}
			}
		}

		// The rest of the cancelled cards before this entry, after the chip:
		// later on the same day inside a gap that contains now, or on a later
		// day (emitCancelled adds that day's heading).
		emitCancelled(func(c calendar.Event) bool { return c.Start.Before(e.Start) })

		// Day separator when this event crosses into a new day. Emitted after
		// the free time leading up to it: the elapsed half of a straddling gap
		// belongs to today, so a label placed before it would put "Tomorrow"
		// ahead of hours that are still today's.
		day := e.Start.Format("2006-01-02")
		if day != lastDay {
			sep := daySep(x, dayHeading(e.Start, now))
			row.Cards = append(row.Cards, sep)
			x += sep.WidthPx + CardGapPx
		}
		lastDay = day
		// Advance to the hull's end, never backwards. Assigning e.End here let a
		// short event nested inside a longer one rewind the boundary, so the next
		// gap was measured from the wrong place and over-reported. Taking the
		// cluster's end makes prevEnd monotonic by construction.
		prevEnd = clusterEnd

		// More than one event in the cluster means they overlap: stack them in
		// one slot rather than laying them out as if they were consecutive.
		if len(cluster) > 1 {
			slot := buildStack(cluster, now, clock24)
			slot.XPx = x
			if isCurrent {
				anchorIdx = len(row.Cards)
				anchorSweepPx = slot.ElapsedPx
			} else if anchorIdx < 0 && e.Start.After(now) {
				anchorIdx = len(row.Cards)
				anchorSweepPx = 0
			}
			row.Cards = append(row.Cards, slot)
			x += slot.WidthPx + CardGapPx
			continue
		}

		if isCurrent {
			slot := buildStack(cluster, now, clock24)
			slot.XPx = x
			anchorIdx = len(row.Cards)
			anchorSweepPx = slot.ElapsedPx
			row.Cards = append(row.Cards, slot)
			x += slot.WidthPx + CardGapPx
			continue
		}

		c := Card{Kind: CardEvent, Event: e, XPx: x, WidthPx: CardWidthPx}
		c.Ghost = isGhost(e)
		c.startText = formatClock(e.Start, clock24)
		switch {
		case !e.End.After(now):
			c.State = StatePast
		case e.Start.Sub(now) <= ImminentMinutes*time.Minute:
			c.State = StateSoon
			c.Badge = fmt.Sprintf("IN %s", shortDuration(e.Start.Sub(now)))
		default:
			c.State = StateFuture
		}

		// The first upcoming card anchors "now" when it is not inside an event
		// or a gap chip (e.g. a day that has not started yet). There is nothing
		// to sweep, so the bar parks at that card's left edge.
		if anchorIdx < 0 && e.Start.After(now) {
			anchorIdx = len(row.Cards)
			anchorSweepPx = 0
		}

		row.Cards = append(row.Cards, c)
		x += c.WidthPx + CardGapPx
	}
	// Cancelled events after the last live one.
	emitCancelled(func(calendar.Event) bool { return true })

	// The bar may not pass this x: beyond it, it would leave the panel.
	const barLimit = AgendaViewportPx - NowBarMarginPx

	// Nothing ahead means the day is over: there is no entry to sweep, so show
	// the row's tail with the bar sitting just past the last card.
	if anchorIdx < 0 {
		railEnd := x - CardGapPx
		row.OffsetPx = min(0, barLimit-railEnd) + 0
		row.NowBarXPx = railEnd + row.OffsetPx
		return row
	}

	// Scroll so exactly one entry precedes the anchor, or so the anchor is
	// flush left when it is the day's first. Quantizing to an entry boundary
	// rather than tracking now continuously is what makes the row hold still
	// while the bar sweeps, then shift once when the entry ends.
	// Walk back to the last event card rather than a fixed one entry: the
	// entries before the anchor may be chips rather than cards, and keeping
	// only the nearest one scrolls the event itself off the left edge -- which
	// is the context the row is reaching back for. Stops at the first card
	// found, so at most one past event is shown.
	leftmost := row.Cards[anchorIdx]
	for i := anchorIdx - 1; i >= 0; i-- {
		leftmost = row.Cards[i]
		if row.Cards[i].Kind == CardEvent || row.Cards[i].Kind == CardStack {
			// A day separator belongs to the entries after it. Scrolling it
			// off would show today's finished card with no heading, which is
			// the one case the "Today" heading exists for.
			if i > 0 && row.Cards[i-1].Kind == CardDaySep {
				leftmost = row.Cards[i-1]
			}
			break
		}
	}
	// The leftmost entry sits CardPadPx in from the edge. Never shift right:
	// that would open a blank strip at the left edge. The + 0 normalizes
	// negative zero, which formats as "-0.0px" in the template -- valid CSS,
	// but it reads as a bug in the golden.
	row.OffsetPx = min(0, CardPadPx-leftmost.XPx) + 0

	// The bar is the anchor's left edge plus how far now is into it, through
	// the same mapping that places the cards.
	anchor := row.Cards[anchorIdx]
	row.NowBarXPx = row.ScreenX(anchor) + anchorSweepPx

	// The current slot is duration-scaled, so a long meeting is wider than the
	// panel and the sweep would carry the bar off the right edge partway
	// through it. Scroll the row on by the excess rather than stopping the
	// bar: a stopped bar parts from the elapsed shade, which keeps going, and
	// then points at a moment that is not now.
	if over := row.NowBarXPx - barLimit; over > 0 {
		row.OffsetPx -= over
		row.NowBarXPx = barLimit
	}
	return row
}

// clusterOverlapping groups events whose spans intersect into runs, chaining
// transitively: if A overlaps B and B overlaps C, all three land in one cluster
// even when A and C do not touch. Events that overlap are a conflict, and a
// conflict is one thing to show, not several.
//
// events must be sorted by start. The running end is the cluster's maximum, not
// the previous event's -- a short event nested inside a long one must not close
// the cluster, or the events after it would be split from the block they
// actually collide with.
func clusterOverlapping(events []calendar.Event) [][]calendar.Event {
	var out [][]calendar.Event
	for _, e := range events {
		if n := len(out); n > 0 && e.Start.Before(clusterHullEnd(out[n-1])) {
			out[n-1] = append(out[n-1], e)
			continue
		}
		out = append(out, []calendar.Event{e})
	}
	return out
}

// clusterHullEnd is the latest end in the cluster. A cluster is sorted by start
// but not by end, so the last event's end is not the hull's.
func clusterHullEnd(cluster []calendar.Event) time.Time {
	end := cluster[0].End
	for _, e := range cluster[1:] {
		if e.End.After(end) {
			end = e.End
		}
	}
	return end
}

// buildStack packs a cluster of overlapping events into one slot, stacked
// vertically so the conflict is visible as a conflict.
//
// The slot spans from the earliest start to the latest end. When it contains
// now, that hull is what the single NOW bar bisects -- overlapping meetings
// share one elapsed boundary rather than each carrying their own bar -- and the
// slot is duration-scaled so the bar's position across it means elapsed time.
// A slot that does not contain now has no bar to place, so it takes a fixed
// width instead; see StackWidthPx.
//
// Duration scaling holds only above StackMinCurW. Below it the slot is floored
// and the bar's position is no longer proportional to elapsed time -- a short
// conflict scales to a width its own rows do not fit in, and rows that collide
// are a worse lie than a bar that is approximate. ElapsedPct is computed from
// the clock either way, so the bar stays correct *within* the slot; it is the
// slot-to-minutes ratio that stops being constant across the row.
//
// Beyond MaxStackRows the last row becomes a summary of the remaining events
// rather than one of them. They stay reachable by tapping it.
func buildStack(evs []calendar.Event, now time.Time, clock24 bool) Card {
	slot := Card{Kind: CardStack}
	if len(evs) == 0 {
		return slot
	}
	start := evs[0].Start
	end := clusterHullEnd(evs)

	span := end.Sub(start)
	isCurrent := !start.After(now) && end.After(now)
	switch {
	case !end.After(now):
		slot.State = StatePast
	case isCurrent:
		slot.State = StateCurrent
	case start.Sub(now) <= ImminentMinutes*time.Minute:
		slot.State = StateSoon
	default:
		slot.State = StateFuture
	}

	if isCurrent {
		// The floor depends on how many rows share the slot. A single current
		// event is an ordinary card and AgendaMinCurW is the right floor for it;
		// only a real stack needs the wider one. buildStack serves both -- a
		// one-event cluster comes through here too -- so keying the floor off
		// isCurrent alone would widen every current card to 300px.
		floor := AgendaMinCurW
		if len(evs) > 1 {
			floor = StackMinCurW
		}
		slot.WidthPx = max(span.Minutes()*AgendaPxPerMin, floor)
		if span > 0 {
			slot.ElapsedPct = min(100, max(0, now.Sub(start).Seconds()/span.Seconds()*100))
			slot.ElapsedPx = math.Round(slot.ElapsedPct/100*slot.WidthPx*10) / 10
		}
	} else {
		slot.WidthPx = StackWidthPx
	}

	// With more events than rows, the last row is spent on the remainder, so
	// only MaxStackRows-1 of them get a row of their own.
	shown := evs
	var rest []calendar.Event
	if len(evs) > MaxStackRows {
		shown, rest = evs[:MaxStackRows-1], evs[MaxStackRows-1:]
	}

	for _, e := range shown {
		child := Card{
			Kind:      CardEvent,
			State:     slot.State,
			Event:     e,
			Ghost:     isGhost(e),
			startText: formatClock(e.Start, clock24),
		}
		// A stacked row states its own end, not just its start. The rows share
		// one slot and one NOW bar, which sweeps the hull -- so a 30-minute
		// meeting and the hour it overlaps look identical and the bar can only
		// be telling the truth about one of them. Drawing each row to its own
		// width was tried and is worse: at any slot width that keeps the
		// proportion legible, the narrow row's title wraps and truncates. The
		// times carry the duration instead, where they cannot be misread.
		child.rangeText = formatRange(e.Start, e.End, clock24)
		// The badge answers the question the card's state raises: how much is
		// left of something running, how long until something imminent starts.
		// A future or past row has neither question.
		switch {
		case isCurrent && e.End.After(now):
			child.Badge = fmt.Sprintf("%s LEFT", shortDuration(e.End.Sub(now)))
		case slot.State == StateSoon:
			child.Badge = fmt.Sprintf("IN %s", shortDuration(e.Start.Sub(now)))
		}
		slot.Stacked = append(slot.Stacked, child)
	}
	if len(rest) > 0 {
		// Full width: the summary stands for several events with several spans,
		// so there is no one duration for it to be drawn to.
		slot.Stacked = append(slot.Stacked, Card{
			Kind:     CardEvent,
			State:    slot.State,
			Overflow: rest,
			WidthPx:  100,
		})
	}
	return slot
}

func isGhost(e calendar.Event) bool {
	return e.Status == "tentative" || e.Status == "needs-action"
}

// anyRemainingToday reports whether some cluster is still to come, or still
// running, today. A cluster that started yesterday and has not ended counts:
// it is on the panel as the current entry, and a "Today" heading in front of
// a running meeting would be noise.
func anyRemainingToday(clusters [][]calendar.Event, now time.Time) bool {
	for _, c := range clusters {
		if !clusterHullEnd(c).After(now) {
			continue
		}
		if sameDay(c[0].Start, now) || !c[0].Start.After(now) {
			return true
		}
	}
	return false
}

// dayHeading labels a day separator: "Today", "Tomorrow", or "Monday, Sep 1".
func dayHeading(d, now time.Time) string {
	if sameDay(d, now) {
		return "Today"
	}
	if sameDay(d, now.AddDate(0, 0, 1)) {
		return "Tomorrow"
	}
	return d.Format("Monday, Jan 2")
}

// shortDuration renders a duration the way the panel shows it: "45m", "2h",
// "1h30m". Durations under a minute read as "1m" rather than "0m", since a
// badge saying "0M LEFT" looks broken.
func shortDuration(d time.Duration) string {
	m := int(d.Minutes())
	if m < 1 {
		m = 1
	}
	if m < 60 {
		return fmt.Sprintf("%dm", m)
	}
	h, rem := m/60, m%60
	if rem == 0 {
		return fmt.Sprintf("%dh", h)
	}
	return fmt.Sprintf("%dh%dm", h, rem)
}

// IsGap reports whether this entry is a free-time chip.
func (c Card) IsGap() bool { return c.Kind == CardGap }

// IsStack reports whether this entry is a stack of overlapping events.
func (c Card) IsStack() bool { return c.Kind == CardStack }

// IsOverflow reports whether this stacked child summarizes the events past the
// row cap rather than standing for one event.
func (c Card) IsOverflow() bool { return len(c.Overflow) > 0 }

// OverflowText is the summary row's label: the hidden events' titles, joined.
// The row is one line, so CSS clamps this -- the count is not spelled out
// because a title the user recognizes says more than a number.
func (c Card) OverflowText() string {
	titles := make([]string, 0, len(c.Overflow))
	for _, e := range c.Overflow {
		titles = append(titles, e.Title)
	}
	return strings.Join(titles, " · ")
}

// RowsClass sizes the type inside a stack by how many rows share its height.
// The engine has neither :has() nor container queries, and child combinators
// parse but are silently ignored, so the count has to reach the stylesheet as a
// class rather than being derived there.
func (c Card) RowsClass() string {
	return fmt.Sprintf(" n%d", len(c.Stacked))
}

// IsDaySep reports whether this entry is a day separator.
func (c Card) IsDaySep() bool { return c.Kind == CardDaySep }

// StateClass is the CSS modifier for the card's state, with a leading space so
// the template can concatenate it directly.
// HeightPx is the card's height, for drawing across it (the cancelled slash).
func (c Card) HeightPx() float64 { return CardHeightPx }

func (c Card) StateClass() string {
	switch c.State {
	case StatePast:
		return " past"
	case StateCurrent:
		return " current"
	case StateSoon:
		return " soon"
	default:
		return ""
	}
}

// BadgeClass selects the badge treatment: filled for an in-progress card,
// outlined for an imminent one.
func (c Card) BadgeClass() string {
	if c.State == StateCurrent {
		return "live"
	}
	return "soon"
}

// StartText is the card's start time in the panel's clock format.
func (c Card) StartText() string { return c.startText }

// RangeText is a stacked row's own start and end, e.g. "10:30 – 11:00 AM".
// Empty on any card that is not a row of a stack.
func (c Card) RangeText() string { return c.rangeText }

// DurationText is the card's length, e.g. "30M".
func (c Card) DurationText() string {
	return strings.ToUpper(shortDuration(c.Event.End.Sub(c.Event.Start)))
}
