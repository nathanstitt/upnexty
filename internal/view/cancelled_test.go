package view

import (
	"image/png"
	"os"
	"testing"
	"time"

	"github.com/nathanstitt/upnexty/internal/calendar"
	"github.com/nathanstitt/upnexty/internal/config"
	"github.com/nathanstitt/upnexty/internal/model"
)

// The panel on 2026-11-30 at 12:45: the 13:00 1:1 was cancelled after it was
// accepted. It must be on the row with a red slash across it.
func TestCancelledCardIsSlashedInRed(t *testing.T) {
	now := time.Date(2026, 11, 30, 12, 45, 0, 0, time.UTC)
	c := &config.Config{}
	c.Location.Timezone = "UTC"
	at := func(h, m int) time.Time { return time.Date(2026, 11, 30, h, m, 0, 0, time.UTC) }
	evs := []calendar.Event{
		{Title: "Greg & Nathan 1:1", Color: "#4f9cff", Start: at(12, 30), End: at(13, 0), Status: "accepted"},
		{Title: "Nathan / Scott Weekly 1:1", Color: "#4f9cff", Start: at(13, 0), End: at(13, 25), Status: "accepted", Cancelled: true},
		{Title: "Nathan/Stella 1:1", Color: "#4f9cff", Start: at(13, 30), End: at(14, 0), Status: "accepted"},
	}
	vm := model.Build(now, c, evs, nil, nil, nil)
	img := rasterize(t, vm)

	if out := os.Getenv("CANCELLED_PNG"); out != "" {
		f, err := os.Create(out)
		if err != nil {
			t.Fatal(err)
		}
		_ = png.Encode(f, img)
		f.Close()
	}

	var card model.Card
	found := false
	for _, cd := range vm.Agenda.Cards {
		if cd.Event.Cancelled {
			card, found = cd, true
		}
	}
	if !found {
		t.Fatal("the cancelled event has no card on the row")
	}

	// Sample the diagonal from bottom-left to top-right, inset from the
	// corners where the border radius is. Red is where red dominates.
	left := float64(model.NowBlockW) + vm.Agenda.ScreenX(card)
	top := float64(model.RibbonHeightPx + model.AgendaRowPadTop)
	w, h := card.WidthPx, card.HeightPx()
	red := 0
	const samples = 20
	for i := 2; i < samples-2; i++ {
		f := float64(i) / samples
		x, y := int(left+f*w), int(top+h-f*h)
		r, g, b := rgb8(img, x, y)
		if r > 2*g && r > 2*b && r > 60 {
			red++
		}
	}
	if red < (samples-4)*3/4 {
		t.Errorf("only %d of %d samples on the card's diagonal are red; the slash is missing", red, samples-4)
	}
}
