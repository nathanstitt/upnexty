// Package fb rasterizes HTML and writes it to the Linux framebuffer.
package fb

import (
	"context"
	"fmt"
	"image"
	"image/color"
	"image/draw"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/nathanstitt/omnidoc/pkg/omnidoc"
)

// Geometry reads the visible resolution from sysfs.
func Geometry(dev string) (int, int, error) {
	name := dev[strings.LastIndex(dev, "/")+1:]
	raw, err := os.ReadFile("/sys/class/graphics/" + name + "/virtual_size")
	if err != nil {
		return 0, 0, err
	}
	parts := strings.Split(strings.TrimSpace(string(raw)), ",")
	if len(parts) != 2 {
		return 0, 0, fmt.Errorf("unexpected virtual_size %q", raw)
	}
	w, err := strconv.Atoi(parts[0])
	if err != nil {
		return 0, 0, err
	}
	h, err := strconv.Atoi(parts[1])
	if err != nil {
		return 0, 0, err
	}
	return w, h, nil
}

// RenderHTML lays out and rasterizes an HTML document at exactly pageW x pageH.
//
// WithPageSize is required: without it the layout viewport defaults to 1280px,
// and omnidoc's fit-within sizing preserves aspect ratio, so the render
// comes back 1280x480 and is pillarboxed with white on a 1920x480 panel.
//
// Both halves take ctx: parse/layout is the half that can run long on a
// pathological document, so the non-context OpenHTMLBytes would leave a wedged
// render burning one of the board's three cores with no way to stop it.
func RenderHTML(ctx context.Context, html []byte, pageW, pageH int, opts ...omnidoc.HTMLOption) (image.Image, error) {
	img, _, err := RenderHTMLTimed(ctx, html, pageW, pageH, opts...)
	return img, err
}

// Bands is how many vertical strips RenderHTML paints in parallel. The paint
// is single-threaded inside omnidoc and is ~88% of a frame, so on the board's
// three cores the other two sit idle through it. A laid-out Document is safe
// for concurrent use and RasterizePageRegion returns pixels identical to the
// same crop of RasterizePage, so strips painted side by side assemble into
// the same image. 1 keeps the single RasterizePage call.
//
// The default is 1 because 3 is not proven on the board. Measured on
// upnext-h, 2026-11-12: three strips cut the paint from 3.9s to 2.3s and
// raised peak memory from 55MB to 101MB. That run crashed in the Go
// allocator, but the binary had the Green Tea collector, which crashes this
// board with one strip too, so the crash does not count against the strips.
// They have not been run on a build without Green Tea. See docs/TODO.md.
var Bands = 1

// Timing is where one RenderHTML call spent its time.
type Timing struct {
	Layout time.Duration // parse, cascade and layout (OpenHTMLBytes)
	Raster time.Duration // paint
}

// RenderHTMLTimed is RenderHTML that also reports the time each stage took.
func RenderHTMLTimed(ctx context.Context, html []byte, pageW, pageH int, opts ...omnidoc.HTMLOption) (image.Image, Timing, error) {
	var tm Timing
	all := append([]omnidoc.HTMLOption{
		omnidoc.WithPageSize(float64(pageW), float64(pageH)),
		// omnidoc's v1 surface (PR #173) dropped the *Context constructors and
		// carries the context as an option instead. Cancellation is unchanged;
		// only the spelling moved.
		omnidoc.WithContext(ctx),
	}, opts...)
	t0 := time.Now()
	doc, err := omnidoc.OpenHTMLBytes(html, all...)
	tm.Layout = time.Since(t0)
	if err != nil {
		return nil, tm, fmt.Errorf("layout: %w", err)
	}
	ro := omnidoc.RasterOptions{MaxWidthPx: pageW, MaxHeightPx: pageH, Background: color.White}
	t0 = time.Now()
	var img image.Image
	if Bands > 1 {
		img, err = rasterizeBands(ctx, doc, pageW, pageH, Bands, ro)
	} else {
		img, err = doc.RasterizePage(ctx, 0, ro)
	}
	tm.Raster = time.Since(t0)
	if err != nil {
		return nil, tm, fmt.Errorf("rasterize: %w", err)
	}
	return img, tm, nil
}

// rasterizeBands paints the page as n vertical strips, one goroutine each, and
// assembles them. Vertical rather than horizontal because the page is 1920
// wide and 480 tall: the content is spread along x, so strips of x divide the
// work more evenly than strips of y would.
func rasterizeBands(ctx context.Context, doc *omnidoc.Document, pageW, pageH, n int, ro omnidoc.RasterOptions) (image.Image, error) {
	out := image.NewRGBA(image.Rect(0, 0, pageW, pageH))
	errs := make([]error, n)
	var wg sync.WaitGroup
	for i := 0; i < n; i++ {
		region := image.Rect(pageW*i/n, 0, pageW*(i+1)/n, pageH)
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			// A panic on another goroutine cannot be recovered by the caller,
			// and the render loop depends on recovering from a bad frame.
			defer func() {
				if r := recover(); r != nil {
					errs[i] = fmt.Errorf("band %d: panic: %v", i, r)
				}
			}()
			band, err := doc.RasterizePageRegion(ctx, 0, region, ro)
			if err != nil {
				errs[i] = err
				return
			}
			// The strips do not overlap, so the concurrent draws into out
			// touch disjoint pixels.
			draw.Draw(out, region, band, region.Min, draw.Src)
		}(i)
	}
	wg.Wait()
	for _, err := range errs {
		if err != nil {
			return nil, err
		}
	}
	return out, nil
}

// Pack converts an image to XR24 bytes for a fbW x fbH framebuffer, rotating
// clockwise by the given angle. Pixel format is B,G,R,X little-endian.
//
// Preconditions (enforced by panic for contract violations):
//   - For rotate 90 or 270: fbW must equal pageH and fbH must equal pageW.
//   - For rotate 0 or 180: fbW must equal pageW and fbH must equal pageH.
//
// Silently cropping mismatched dimensions would produce undiagnosed wrong images
// on deployed hardware, so dimension violations panic immediately.
func Pack(img image.Image, fbW, fbH, rotate int) []byte {
	b := img.Bounds()
	pageW, pageH := b.Dx(), b.Dy()

	// Enforce preconditions to prevent silent data loss.
	switch rotate {
	case 90, 270:
		if fbW != pageH || fbH != pageW {
			panic(fmt.Sprintf("Pack: rotate %d requires fbW=%d, fbH=%d to match pageH=%d, pageW=%d", rotate, fbW, fbH, pageH, pageW))
		}
	case 0, 180:
		if fbW != pageW || fbH != pageH {
			panic(fmt.Sprintf("Pack: rotate %d requires fbW=%d, fbH=%d to match pageW=%d, pageH=%d", rotate, fbW, fbH, pageW, pageH))
		}
	default:
		panic(fmt.Sprintf("Pack: unsupported rotate angle %d", rotate))
	}

	canvas := image.NewRGBA(image.Rect(0, 0, pageW, pageH))
	draw.Draw(canvas, canvas.Bounds(), image.NewUniform(color.White), image.Point{}, draw.Src)
	draw.Draw(canvas, canvas.Bounds(), img, b.Min, draw.Src)

	buf := make([]byte, fbW*fbH*4)
	for y := 0; y < fbH; y++ {
		row := y * fbW * 4
		for x := 0; x < fbW; x++ {
			var sx, sy int
			switch rotate {
			case 90:
				sx, sy = y, pageH-1-x
			case 180:
				sx, sy = pageW-1-x, pageH-1-y
			case 270:
				sx, sy = pageW-1-y, x
			default:
				sx, sy = x, y
			}
			if sx < 0 || sy < 0 || sx >= pageW || sy >= pageH {
				continue
			}
			s := sy*canvas.Stride + sx*4
			d := row + x*4
			buf[d+0] = canvas.Pix[s+2] // B
			buf[d+1] = canvas.Pix[s+1] // G
			buf[d+2] = canvas.Pix[s+0] // R
			buf[d+3] = 0               // X
		}
	}
	return buf
}

// Write writes a packed buffer to the framebuffer device.
func Write(dev string, buf []byte) error {
	f, err := os.OpenFile(dev, os.O_RDWR, 0)
	if err != nil {
		return err
	}
	defer f.Close()
	_, err = f.WriteAt(buf, 0)
	return err
}
