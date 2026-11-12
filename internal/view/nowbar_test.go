package view

import (
	"context"
	"image"
	"testing"
	"time"

	"github.com/nathanstitt/omnidoc/pkg/omnidoc"
	"github.com/nathanstitt/upnexty/internal/calendar"
	"github.com/nathanstitt/upnexty/internal/config"
	"github.com/nathanstitt/upnexty/internal/fb"
	"github.com/nathanstitt/upnexty/internal/model"
	"github.com/nathanstitt/upnexty/internal/weather"
)

// headingsVM is the row captured on the panel at 09:56 on 2026-11-12: a card
// from yesterday under its own day heading, a "Today" heading, then the
// meeting in progress. Two headings sit left of the current slot, which is the
// case where the NOW bar was drawn 294px left of the moment it stands for.
func headingsVM(t *testing.T) (model.ViewModel, time.Time) {
	t.Helper()
	now := time.Date(2026, 11, 12, 9, 56, 0, 0, time.UTC)
	c := &config.Config{}
	c.Location.Timezone = "UTC"

	day := func(d, h, m int) time.Time { return time.Date(2026, 11, d, h, m, 0, 0, time.UTC) }
	evs := []calendar.Event{
		{Title: "Board meeting", Color: "#4f9cff", Start: day(11, 17, 30), End: day(11, 19, 0)},
		{Title: "Current", Color: "#4f9cff", Start: day(12, 9, 0), End: day(12, 10, 0)},
		{Title: "Later", Color: "#4f9cff", Start: day(12, 12, 45), End: day(12, 14, 0)},
		{Title: "Next day", Color: "#4f9cff", Start: day(13, 9, 0), End: day(13, 10, 0)},
	}
	w := &weather.Weather{
		Current: weather.Conditions{TempF: 48, Code: 0, Time: now},
		Daily:   []weather.DayPoint{{Date: now, HiF: 50, LoF: 33, Code: 0}},
	}
	return model.Build(now, c, evs, w, nil, nil), now
}

func rasterize(t *testing.T, vm model.ViewModel) image.Image {
	t.Helper()
	html, err := Render(vm)
	if err != nil {
		t.Fatal(err)
	}
	img, err := fb.RenderHTML(context.Background(), []byte(html), 1920, 480,
		omnidoc.WithResourceLoader(FontLoader()))
	if err != nil {
		t.Fatal(err)
	}
	return img
}

func rgb8(img image.Image, x, y int) (int, int, int) {
	r, g, b, _ := img.At(x, y).RGBA()
	return int(r >> 8), int(g >> 8), int(b >> 8)
}

// paintedBarX is the centre of the NOW bar's amber column, read below the card
// band where nothing else is amber.
func paintedBarX(t *testing.T, img image.Image) float64 {
	t.Helper()
	const y = 284 // between the card band (ends 280) and the curve's labels
	lo, hi := -1, -1
	for x := leftZoneWidthPx; x < 1920; x++ {
		r, g, b := rgb8(img, x, y)
		if r > 200 && g > 120 && b < 90 {
			if lo < 0 {
				lo = x
			}
			hi = x
		}
	}
	if lo < 0 {
		t.Fatal("no NOW bar found in the raster")
	}
	return float64(lo+hi+1) / 2
}

// paintedLeftEdge finds a card's left border near where its rect says it is.
// The border is bluer than the band behind it. It reads low in the card, under
// the text.
func paintedLeftEdge(t *testing.T, img image.Image, rect model.Rect) (int, bool) {
	t.Helper()
	y := int(rect.Y + rect.H - 30)
	for x := int(rect.X) - 12; x < int(rect.X)+40; x++ {
		if x < leftZoneWidthPx || x >= 1920 {
			continue
		}
		r, g, b := rgb8(img, x, y)
		if b > r+20 && r+g+b > 100 {
			return x, true
		}
	}
	return 0, false
}

func rectFor(t *testing.T, vm model.ViewModel, title string) model.Rect {
	t.Helper()
	for _, cr := range vm.Agenda.CardRects() {
		if cr.Event.Title == title {
			return cr.Rect
		}
	}
	t.Fatalf("no card rect for %q", title)
	return model.Rect{}
}

// The NOW bar must cross the current card at the elapsed fraction of the
// meeting, in the pixels, not only in the model's own arithmetic.
//
// The model's tests rebuild the row from the constants the model used, so they
// pass whatever the renderer does with the row. This reads the raster: where
// the card was painted, and where the bar was painted.
func TestNowBarCrossesThePaintedCardAtTheElapsedPoint(t *testing.T) {
	vm, _ := headingsVM(t)
	img := rasterize(t, vm)

	rect := rectFor(t, vm, "Current")
	left, ok := paintedLeftEdge(t, img, rect)
	if !ok {
		t.Fatal("the current card's left border was not found")
	}
	if d := float64(left) - rect.X; d < -1 || d > 1 {
		t.Errorf("current card painted at x=%d, its rect says %.1f -- taps and the "+
			"NOW bar are computed from the rect", left, rect.X)
	}

	// 09:56 through a 09:00-10:00 meeting.
	want := float64(left) + rect.W*56/60
	if got := paintedBarX(t, img); got < want-1.5 || got > want+1.5 {
		t.Errorf("NOW bar painted at x=%.1f, want %.1f (56/60 through the card "+
			"painted at %d, width %.0f)", got, want, left, rect.W)
	}
}

// The elapsed shade must end where the NOW bar is: both say "now".
//
// Read in the card's empty middle, as mean brightness over 8px windows -- the
// band's 4px grain shows through the card, so single pixels are not comparable.
func TestElapsedShadeEndsAtTheNowBar(t *testing.T) {
	vm, _ := headingsVM(t)
	img := rasterize(t, vm)
	rect := rectFor(t, vm, "Current")
	bar := int(paintedBarX(t, img))
	y := int(rect.Y + rect.H/2)

	lum := func(x0 int) float64 {
		sum := 0
		for x := x0; x < x0+8; x++ {
			r, g, b := rgb8(img, x, y)
			sum += r + g + b
		}
		return float64(sum) / 8
	}
	// The bar's glow reaches ~22px, so the shaded window starts outside it.
	shadedNear := lum(bar - 40)
	// Past the bar the card is unshaded and must be brighter than the shade,
	// although the card's own gradient dims to the right. Sample near the
	// card's right border, inside it.
	right := int(rect.X+rect.W) - 12
	if right-bar < 4 {
		t.Fatalf("fixture leaves no unshaded card right of the bar (bar %d, card ends %d)", bar, right+12)
	}
	r, g, b := rgb8(img, right, y)
	if unshaded := float64(r + g + b); unshaded <= shadedNear {
		t.Errorf("card right of the bar (%.1f) is not brighter than the shade (%.1f): "+
			"the shade runs past the bar", unshaded, shadedNear)
	}
}

// A day heading's label must fit the width the model states for it. The model
// advances x by that width, so a label that overflows runs under the next
// entry, and nothing else measures it.
func TestDayHeadingLabelsFitTheirBoxes(t *testing.T) {
	now := time.Date(2026, 9, 20, 9, 0, 0, 0, time.UTC)
	c := &config.Config{}
	c.Location.Timezone = "UTC"

	// One event k days ahead: the row is [Today][overnight][heading][card].
	// k=1 is "Tomorrow"; 2..8 cover every weekday.
	for k := 1; k <= 8; k++ {
		start := now.AddDate(0, 0, k)
		evs := []calendar.Event{{Title: "E", Color: "#4f9cff", Start: start, End: start.Add(time.Hour)}}
		vm := model.Build(now, c, evs, nil, nil, nil)
		img := rasterize(t, vm)

		n := 0
		for _, card := range vm.Agenda.Cards {
			if !card.IsDaySep() {
				continue
			}
			n++
			left := leftZoneWidthPx + int(vm.Agenda.ScreenX(card))
			right := left + int(card.WidthPx)
			ink := -1
			// Up to the next entry, which starts CardGapPx past the box.
			for x := left + 4; x < right+model.CardGapPx-1; x++ {
				for y := 100; y < 220; y++ {
					// Grey label ink only: the NOW bar and its label can sit
					// just past the box, and they are amber.
					if r, g, b := rgb8(img, x, y); r+g+b > 200 && r-b < 40 {
						ink = x
					}
				}
			}
			if ink < 0 {
				t.Errorf("%q: no label ink found in its box at %d..%d", card.SepText, left, right)
			} else if ink >= right {
				t.Errorf("%q: label ink reaches x=%d, past its %0.fpx box ending at %d",
					card.SepText, ink, card.WidthPx, right)
			} else {
				t.Logf("%q: ink ends %dpx inside its %.0fpx box", card.SepText, right-ink, card.WidthPx)
			}
		}
		if n != 2 {
			t.Errorf("k=%d: %d day headings in the row, want 2", k, n)
		}
	}
}

// A card after a day heading must be painted where its tap rect is.
func TestCardRectsMatchThePaintedCards(t *testing.T) {
	vm, _ := headingsVM(t)
	img := rasterize(t, vm)

	rect := rectFor(t, vm, "Later")
	left, ok := paintedLeftEdge(t, img, rect)
	if !ok {
		t.Fatal("the card's left border was not found")
	}
	if d := float64(left) - rect.X; d < -1 || d > 1 {
		t.Errorf("card painted at x=%d, its tap rect starts at %.1f", left, rect.X)
	}
}
