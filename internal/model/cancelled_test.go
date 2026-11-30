package model

import (
	"strings"
	"testing"
	"time"

	"github.com/nathanstitt/upnexty/internal/calendar"
	"github.com/nathanstitt/upnexty/internal/config"
)

func cancelledEv(title string, start, end time.Time) calendar.Event {
	e := agEv(title, start, end)
	e.Cancelled = true
	e.Status = "accepted"
	return e
}

// rowShape names the row's entries in order, so a test can state the layout
// it expects in one line.
func rowShape(row CardRow) string {
	var parts []string
	for _, c := range row.Cards {
		switch {
		case c.Kind == CardGap && c.Overnight:
			parts = append(parts, "overnight")
		case c.Kind == CardGap:
			parts = append(parts, "free"+c.GapText)
		case c.Kind == CardDaySep:
			parts = append(parts, "["+c.SepText+"]")
		case c.Kind == CardStack:
			parts = append(parts, "stack")
		case c.Event.Cancelled:
			parts = append(parts, "x"+c.Event.Title)
		default:
			parts = append(parts, c.Event.Title)
		}
	}
	return strings.Join(parts, " ")
}

// The 2026-11-30 case. The cancelled 13:00 is on the row, but the free time
// after Greg is measured as if it were not there, and the headline counts
// down to Stella, not to it.
func TestCancelledEventIsShownButNotCounted(t *testing.T) {
	t.Parallel()
	at := func(h, m int) time.Time { return time.Date(2026, 11, 30, h, m, 0, 0, time.UTC) }
	now := at(12, 45)
	c := &config.Config{}
	c.Location.Timezone = "UTC"
	evs := []calendar.Event{
		agEv("Greg", at(12, 30), at(13, 0)),
		cancelledEv("Scott", at(13, 0), at(13, 25)),
		agEv("Stella", at(13, 30), at(14, 0)),
	}
	vm := Build(now, c, evs, nil, nil, nil)

	if got, want := rowShape(vm.Agenda), "stack xScott free30m Stella"; got != want {
		t.Errorf("row = %q, want %q", got, want)
	}
	if vm.NextEvent == nil || vm.NextEvent.Title != "Greg" {
		t.Errorf("NextEvent = %v, want Greg (in progress)", vm.NextEvent)
	}
	if !strings.Contains(vm.NowBlock.NextTitle, "Stella") {
		t.Errorf("headline next = %q, want Stella, not the cancelled meeting", vm.NowBlock.NextTitle)
	}

	// Once Greg ends, the time to Stella is free, not "Scott in 0m".
	vm = Build(at(13, 5), c, evs, nil, nil, nil)
	if vm.NowBlock.Mode != ModeFree {
		t.Errorf("at 13:05 mode = %v, want ModeFree", vm.NowBlock.Mode)
	}
	if vm.NextEvent == nil || vm.NextEvent.Title != "Stella" {
		t.Errorf("at 13:05 NextEvent = %v, want Stella", vm.NextEvent)
	}
	// The cancelled card started before now, so it is left of the bar, not
	// inside the free time still to come.
	if got, want := rowShape(vm.Agenda), "Greg xScott free25m Stella"; got != want {
		t.Errorf("at 13:05 row = %q, want %q", got, want)
	}
}

// A cancelled event later today, with the next live one tomorrow, stays on
// today's side of the overnight chip.
func TestCancelledEventStaysOnItsDay(t *testing.T) {
	t.Parallel()
	day := func(d, h int) time.Time { return time.Date(2026, 11, d, h, 0, 0, 0, time.UTC) }
	now := day(30, 9)
	evs := []calendar.Event{
		agEv("Standup", day(30, 8), day(30, 9)),
		cancelledEv("Review", day(30, 15), day(30, 16)),
		agEv("Planning", day(31, 10), day(31, 11)),
	}
	row := BuildAgenda(evs, now, false)
	if got, want := rowShape(row), "[Today] Standup xReview overnight [Tomorrow] Planning"; got != want {
		t.Errorf("row = %q, want %q", got, want)
	}
}

// A day whose only event was cancelled still gets its heading.
func TestCancelledOnlyDayIsLabelled(t *testing.T) {
	t.Parallel()
	day := func(d, h int) time.Time { return time.Date(2026, 12, d, h, 0, 0, 0, time.UTC) }
	now := day(1, 9)
	evs := []calendar.Event{
		agEv("Standup", day(1, 9), day(1, 10)),
		cancelledEv("Offsite", day(2, 10), day(2, 12)),
		agEv("Planning", day(3, 10), day(3, 11)),
	}
	row := BuildAgenda(evs, now, false)
	if got, want := rowShape(row), "stack overnight [Tomorrow] xOffsite [Thursday, Dec 3] Planning"; got != want {
		t.Errorf("row = %q, want %q", got, want)
	}
}

// A cancelled event that overlaps a live one does not make a stack: a
// conflict with a meeting that is not happening is not a conflict. At the
// same start the live card comes first.
func TestCancelledEventDoesNotStack(t *testing.T) {
	t.Parallel()
	at := func(h int) time.Time { return time.Date(2026, 11, 30, h, 0, 0, 0, time.UTC) }
	evs := []calendar.Event{
		agEv("Live", at(14), at(15)),
		cancelledEv("Gone", at(14), at(15)),
	}
	row := BuildAgenda(evs, at(9), false)
	if got, want := rowShape(row), "free5h Live xGone"; got != want {
		t.Errorf("row = %q, want %q", got, want)
	}
}

// Tapping a cancelled card says so.
func TestDialogMarksCancelled(t *testing.T) {
	t.Parallel()
	at := func(h int) time.Time { return time.Date(2026, 11, 30, h, 0, 0, 0, time.UTC) }
	d := EventDialog(cancelledEv("Gone", at(14), at(15)), false, false)
	for _, r := range d.Rows {
		if r.Label == "Status" && r.Value == "Cancelled" {
			return
		}
	}
	t.Errorf("dialog rows %+v have no Status: Cancelled", d.Rows)
}
