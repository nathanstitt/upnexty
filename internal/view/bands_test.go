package view

import (
	"image"
	"image/draw"
	"testing"

	"github.com/nathanstitt/upnexty/internal/fb"
)

// fb paints the page as parallel vertical strips. That is only safe if the
// assembled strips are the page: a seam, a glyph cut at a strip edge, or a
// shadow that stops at one would show on the panel as a vertical line.
//
// Not parallel: it changes the package-level fb.Bands.
func TestBandedRasterMatchesTheWholePage(t *testing.T) {
	vm, _ := headingsVM(t)

	saved := fb.Bands
	defer func() { fb.Bands = saved }()

	fb.Bands = 1
	whole := toRGBA(rasterize(t, vm))

	// 3 is the board; 4 is the cap, and does not divide 1920 the same way.
	for _, n := range []int{2, 3, 4} {
		fb.Bands = n
		banded := toRGBA(rasterize(t, vm))
		if banded.Bounds() != whole.Bounds() {
			t.Fatalf("bands=%d: bounds %v, want %v", n, banded.Bounds(), whole.Bounds())
		}
		for i := range whole.Pix {
			if whole.Pix[i] != banded.Pix[i] {
				p := i / 4
				t.Fatalf("bands=%d: first differing pixel at (%d,%d): whole %v, banded %v",
					n, p%whole.Rect.Dx(), p/whole.Rect.Dx(), whole.Pix[i-i%4:i-i%4+4], banded.Pix[i-i%4:i-i%4+4])
			}
		}
	}
}

func toRGBA(img image.Image) *image.RGBA {
	b := img.Bounds()
	out := image.NewRGBA(image.Rect(0, 0, b.Dx(), b.Dy()))
	draw.Draw(out, out.Bounds(), img, b.Min, draw.Src)
	return out
}
