//! Tests that rasterize the document and read the pixels. The model's own
//! tests rebuild the row from its constants and pass whatever the renderer
//! does; these check where things were painted.
//!
//! `VIEW_PNG_DIR=<dir>` writes each rendered fixture there as a PNG, to look
//! at by eye.

use std::path::Path;

use upnext_calendar::Rsvp;
use upnext_fb::{Size, render_html};
use upnext_model::{CardKind, MAX_STACK_ROWS, NOW_BLOCK_W, Quote, Rect, ViewModel, event_dialog};
use upnext_weather::Weather;

use super::*;

/// The left panel's width. Nothing of the agenda may paint left of it.
const LEFT_ZONE: u32 = NOW_BLOCK_W;
const PANEL: Size = Size::new(1920, 480);

/// An opaque RGB raster.
struct Raster {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl Raster {
    fn rgb(&self, x: u32, y: u32) -> (i32, i32, i32) {
        assert!(
            x < self.width && y < self.height,
            "({x},{y}) is off the raster"
        );
        let i = (y as usize * self.width as usize + x as usize) * 4;
        let p = &self.data[i..i + 3];
        (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]))
    }
}

fn rasterize_html(name: &str, html: &str) -> Raster {
    let rendered = render_html(html.as_bytes(), PANEL, Some(font_loader())).unwrap();
    let p = rendered.pixmap;
    assert_eq!((p.width, p.height), (PANEL.width, PANEL.height));
    if let Some(dir) = std::env::var_os("VIEW_PNG_DIR") {
        write_png(
            &Path::new(&dir).join(format!("{name}.png")),
            p.width,
            p.height,
            &p.data,
        );
    }
    // Rendered over an opaque white background, so straight and
    // premultiplied alpha are the same bytes.
    Raster {
        width: p.width,
        height: p.height,
        data: p.data,
    }
}

fn rasterize(name: &str, vm: &ViewModel) -> Raster {
    rasterize_html(name, &render(vm).unwrap())
}

fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) {
    let file = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(rgba).unwrap();
}

/// The row captured on the panel at 09:56 on 2026-11-12: a card from
/// yesterday under its own heading, a "Today" heading, then the meeting in
/// progress. Two headings left of the current slot is the case where the NOW
/// bar was drawn 294px left of the moment it stands for.
fn headings_vm() -> ViewModel {
    let now = utc(2026, 11, 12, 9, 56);
    let evs = [
        ev(
            "Board meeting",
            "#4f9cff",
            utc(2026, 11, 11, 17, 30),
            utc(2026, 11, 11, 19, 0),
        ),
        ev(
            "Current",
            "#4f9cff",
            utc(2026, 11, 12, 9, 0),
            utc(2026, 11, 12, 10, 0),
        ),
        ev(
            "Later",
            "#4f9cff",
            utc(2026, 11, 12, 12, 45),
            utc(2026, 11, 12, 14, 0),
        ),
        ev(
            "Next day",
            "#4f9cff",
            utc(2026, 11, 13, 9, 0),
            utc(2026, 11, 13, 10, 0),
        ),
    ];
    let w = Weather {
        current: conditions(&now, 48.0, 0),
        hourly: Vec::new(),
        daily: vec![day(now.date(), 50.0, 33.0, 0, 0)],
    };
    build(&now, &evs, Some(&w), Vec::new(), None)
}

fn rect_for(vm: &ViewModel, title: &str) -> Rect {
    vm.agenda
        .card_rects()
        .into_iter()
        .find(|cr| matches!(cr.target, upnext_model::CardTarget::Event(e) if e.title == title))
        .unwrap_or_else(|| panic!("no card rect for {title:?}"))
        .rect
}

/// The centre of the NOW bar's amber column, read below the card band where
/// nothing else is amber.
fn painted_bar_x(img: &Raster) -> f64 {
    const Y: u32 = 284; // between the card band (ends 280) and the curve labels
    let lit: Vec<u32> = (LEFT_ZONE..img.width)
        .filter(|&x| {
            let (r, g, b) = img.rgb(x, Y);
            r > 200 && g > 120 && b < 90
        })
        .collect();
    let (Some(lo), Some(hi)) = (lit.first(), lit.last()) else {
        panic!("no NOW bar in the raster");
    };
    f64::from(lo + hi + 1) / 2.0
}

/// A card's left border near where its rect says it is: bluer than the band
/// behind it, read low in the card under the text.
fn painted_left_edge(img: &Raster, rect: Rect) -> Option<u32> {
    let y = (rect.y + rect.h - 30.0) as u32;
    let x0 = (rect.x as u32).saturating_sub(12).max(LEFT_ZONE);
    (x0..(rect.x as u32 + 40).min(img.width)).find(|&x| {
        let (r, g, b) = img.rgb(x, y);
        b > r + 20 && r + g + b > 100
    })
}

// The NOW bar must cross the current card at the elapsed fraction, in the
// pixels.
#[test]
fn now_bar_crosses_the_painted_card_at_the_elapsed_point() {
    let vm = headings_vm();
    let img = rasterize("headings", &vm);
    let rect = rect_for(&vm, "Current");
    let left = painted_left_edge(&img, rect).expect("the current card's border was not found");
    assert!(
        (f64::from(left) - rect.x).abs() <= 1.0,
        "the current card is painted at x={left}, its rect says {:.1}: taps and the bar use the rect",
        rect.x
    );
    // 09:56 through a 09:00-10:00 meeting.
    let want = f64::from(left) + rect.w * 56.0 / 60.0;
    let got = painted_bar_x(&img);
    assert!(
        (got - want).abs() <= 1.5,
        "NOW bar at x={got:.1}, want {want:.1}"
    );
}

// The elapsed shade must end where the NOW bar is: both say "now". Read as
// the mean over 8px, because the band's 4px grain shows through the card.
#[test]
fn elapsed_shade_ends_at_the_now_bar() {
    let vm = headings_vm();
    let img = rasterize("headings", &vm);
    let rect = rect_for(&vm, "Current");
    let bar = painted_bar_x(&img) as u32;
    let y = (rect.y + rect.h / 2.0) as u32;

    // The bar's glow reaches ~22px, so the shaded sample starts outside it.
    let shaded = (bar - 40..bar - 32)
        .map(|x| {
            let (r, g, b) = img.rgb(x, y);
            r + g + b
        })
        .sum::<i32>()
        / 8;
    // Right of the bar the card is unshaded; sample inside its right border.
    let right = (rect.x + rect.w) as u32 - 12;
    assert!(
        right >= bar + 4,
        "no unshaded card right of the bar (bar {bar}, card ends {})",
        right + 12
    );
    let (r, g, b) = img.rgb(right, y);
    assert!(
        r + g + b > shaded,
        "the card right of the bar ({}) is not brighter than the shade ({shaded}): the shade runs past the bar",
        r + g + b
    );
}

// A day heading's label must fit the width the model states for it: the
// model advances x by that width, so an overflowing label runs under the next
// entry.
#[test]
fn day_heading_labels_fit_their_boxes() {
    let now = utc(2026, 9, 20, 9, 0);
    // One event k days ahead: the row is [Today][overnight][heading][card].
    // k=1 is "Tomorrow"; 2..=8 cover every weekday.
    for k in 1..=8 {
        let start = mins(&now, k * 24 * 60);
        let evs = [ev("E", "#4f9cff", start.clone(), mins(&start, 60))];
        let vm = build(&now, &evs, None, Vec::new(), None);
        let img = rasterize(&format!("day-heading-{k}"), &vm);

        let mut n = 0;
        for card in &vm.agenda.cards {
            let CardKind::DaySep(text) = &card.kind else {
                continue;
            };
            n += 1;
            let left = LEFT_ZONE + vm.agenda.screen_x(card) as u32;
            let right = left + card.width_px as u32;
            // Up to the next entry, CARD_GAP_PX past the box. Grey ink only:
            // the NOW bar and its label can sit just past the box, in amber.
            let ink = (left + 4..right + upnext_model::CARD_GAP_PX as u32 - 1)
                .filter(|&x| {
                    (100..220).any(|y| {
                        let (r, g, b) = img.rgb(x, y);
                        r + g + b > 200 && r - b < 40
                    })
                })
                .max();
            let ink = ink
                .unwrap_or_else(|| panic!("{text:?}: no label ink in its box at {left}..{right}"));
            assert!(
                ink < right,
                "{text:?}: label ink reaches x={ink}, past its {}px box ending at {right}",
                card.width_px
            );
        }
        assert_eq!(n, 2, "k={k}: day headings in the row");
    }
}

// A card after a day heading must be painted where its tap rect is.
#[test]
fn card_rects_match_the_painted_cards() {
    let vm = headings_vm();
    let img = rasterize("headings", &vm);
    let rect = rect_for(&vm, "Later");
    let left = painted_left_edge(&img, rect).expect("the card's border was not found");
    assert!(
        (f64::from(left) - rect.x).abs() <= 1.0,
        "the card is painted at x={left}, its tap rect starts at {:.1}",
        rect.x
    );
}

// The panel on 2026-11-30 at 12:45: the 13:00 1:1 was cancelled after it was
// accepted. It must be on the row with a red slash across it.
#[test]
fn cancelled_card_is_slashed_in_red() {
    let now = utc(2026, 11, 30, 12, 45);
    let accepted = |title: &str, start, end| {
        let mut e = ev(title, "#4f9cff", start, end);
        e.status = Rsvp::Accepted;
        e
    };
    let mut cancelled = accepted(
        "Nathan / Scott Weekly 1:1",
        utc(2026, 11, 30, 13, 0),
        utc(2026, 11, 30, 13, 25),
    );
    cancelled.cancelled = true;
    let evs = [
        accepted(
            "Greg & Nathan 1:1",
            utc(2026, 11, 30, 12, 30),
            utc(2026, 11, 30, 13, 0),
        ),
        cancelled,
        accepted(
            "Nathan/Stella 1:1",
            utc(2026, 11, 30, 13, 30),
            utc(2026, 11, 30, 14, 0),
        ),
    ];
    let vm = build(&now, &evs, None, Vec::new(), None);
    let img = rasterize("cancelled", &vm);

    let (card, ec) = vm
        .agenda
        .cards
        .iter()
        .find_map(|c| match &c.kind {
            CardKind::Event(ec) if ec.event.cancelled => Some((c, ec)),
            _ => None,
        })
        .expect("the cancelled event has no card on the row");

    // Sample the diagonal from bottom-left to top-right, inset from the
    // rounded corners. Red is where red dominates.
    let left = f64::from(NOW_BLOCK_W) + vm.agenda.screen_x(card);
    let top = upnext_model::RIBBON_HEIGHT_PX + upnext_model::AGENDA_ROW_PAD_TOP;
    let (w, h) = (card.width_px, ec.height_px());
    const SAMPLES: u32 = 20;
    let red = (2..SAMPLES - 2)
        .filter(|&i| {
            let f = f64::from(i) / f64::from(SAMPLES);
            let (r, g, b) = img.rgb((left + f * w) as u32, (top + h - f * h) as u32);
            r > 2 * g && r > 2 * b && r > 60
        })
        .count() as u32;
    assert!(
        red >= (SAMPLES - 4) * 3 / 4,
        "only {red} of {} samples on the diagonal are red: the slash is missing",
        SAMPLES - 4
    );
}

/// A view model whose agenda is scrolled left: several events already past.
/// The golden fixture sits at offset 0, where there is nothing to overflow.
fn scrolled_vm() -> ViewModel {
    let now = utc(2026, 8, 25, 14, 30);
    let evs: Vec<_> = (0..6)
        .map(|i| {
            let start = mins(&now, (i - 4) * 60);
            ev("Event", "#4f9cff", start.clone(), mins(&start, 30))
        })
        .collect();
    let w = Weather {
        current: conditions(&now, 83.0, 0),
        hourly: rising_hours(&now, 8, |_| 0),
        daily: vec![day(now.date(), 100.0, 68.0, 0, 0)],
    };
    build(&now, &evs, Some(&w), Vec::new(), None)
}

// The scrolled row is wider than its zone. Without overflow:hidden on
// #timeline-zone its background washes over the whole left panel. Counted per
// row, not any-hit: dim, blue-cast glyph edges trip the per-pixel test, and a
// real wash lights hundreds per row.
#[test]
fn agenda_scroll_does_not_paint_over_left_zone() {
    let vm = scrolled_vm();
    assert!(vm.agenda.offset_px < 0.0, "the fixture does not scroll");
    let img = rasterize("scrolled", &vm);
    for y in (60..260).step_by(20) {
        // The left zone is near-black; the wash is dim and blue-cast. Text is
        // light grey, with roughly equal channels.
        let washed = (20..LEFT_ZONE - 20)
            .filter(|&x| {
                let (r, _, b) = img.rgb(x, y);
                b > r + 4 && b > 16 && b < 90
            })
            .count();
        assert!(
            washed < 60,
            "the agenda painted over the left zone at y={y}: {washed} pixels"
        );
    }
}

// The dialog's buttons must show their labels. This engine drops a bare text
// child of a flex container, and an unlabelled button on a panel with no other
// affordance passes every structural check; the buttons use line-height
// centring for that reason.
#[test]
fn dialog_button_labels_are_visible() {
    let mut vm = fixture_vm();
    let e = ev(
        "Design Review",
        "#ff7a59",
        mins(&vm.now, 60),
        mins(&vm.now, 120),
    );
    vm.dialog = Some(event_dialog(&e, false, false));
    let img = rasterize("dialog", &vm);

    // The primary action is amber with near-black text: count glyph ink.
    let (bx, by) = ((dg::SHEET_X + dg::PAD_L) as u32, dg::BUTTON_TOP as u32);
    let mut ink = 0;
    for y in by..by + dg::BUTTON_H as u32 {
        for x in bx..bx + dg::BUTTON_W as u32 {
            let (r, g, b) = img.rgb(x, y);
            if r < 90 && g < 80 && b < 60 {
                ink += 1;
            }
        }
    }
    assert!(
        ink >= 200,
        "the primary button has {ink} dark pixels: its label is missing"
    );
}

/// A "FREE FOR / 2 hr" headline, the tall case, with a next-up block.
fn free_for_vm() -> ViewModel {
    let now = utc(2026, 8, 25, 8, 0);
    let evs = [ev(
        "Morning Standup",
        "#4f9cff",
        mins(&now, 120),
        mins(&now, 150),
    )];
    build(&now, &evs, None, Vec::new(), None)
}

// The next-up block's last line must survive a tall headline. omnidoc does not
// reserve a column flex child's margin, so .nb-next's margin-top pushed
// "at 10:00 AM" off the panel; the separator is a zero-flex sibling. The rows
// .nb-pad reserves must be empty: ink there is the clipping. (Measured: intact
// ends at y=470; clipped puts ink at 476 and 478.)
#[test]
fn next_up_last_line_is_not_clipped() {
    let vm = free_for_vm();
    assert!(
        vm.now_block.next.is_some(),
        "the fixture has no next-up line"
    );
    let img = rasterize("free-for", &vm);
    let mut ink = 0;
    for y in 472..480 {
        for x in 20..LEFT_ZONE - 20 {
            let (r, g, b) = img.rgb(x, y);
            if r > 45 || g > 50 || b > 65 {
                ink += 1;
            }
        }
    }
    assert_eq!(
        ink, 0,
        "lit pixels in the rows .nb-pad reserves: the next-up block is clipped"
    );
}

// The condition text must not sit on the hairline below it. The gap comes from
// #wx-widget's padding: the row centres its children, so spacing on #wx-desc
// barely moves it (both tries measured 2px).
#[test]
fn condition_text_clears_the_hairline() {
    let img = rasterize("fixture", &fixture_vm());
    let mut ink_bottom = None;
    let mut rule = None;
    for y in 100..200 {
        let wide = (5..LEFT_ZONE - 5)
            .filter(|&x| {
                let (r, g, b) = img.rgb(x, y);
                r > 30 || g > 34 || b > 44
            })
            .count();
        if wide > 300 {
            rule = Some(y);
            break;
        }
        if (20..LEFT_ZONE - 20).any(|x| {
            let (r, g, b) = img.rgb(x, y);
            r + g + b > 110
        }) {
            ink_bottom = Some(y);
        }
    }
    let (Some(rule), Some(ink)) = (rule, ink_bottom) else {
        panic!("could not find the rule ({rule:?}) or the text above it ({ink_bottom:?})");
    };
    // 3px read as tight on the panel; the rule asks for 7.
    let gap = rule - ink - 1;
    assert!(
        gap >= 6,
        "the condition text ends at y={ink}, the hairline is at y={rule}: {gap}px"
    );
}

/// WCAG 2.1 relative luminance.
fn rel_luminance(r: i32, g: i32, b: i32) -> f64 {
    let f = |v: i32| {
        let c = f64::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b)
}

// The next-up block must stay readable, measured rather than declared. It
// failed twice: an opacity multiplies the declared colour, so the rule and
// the rendering disagree (1.65:1, then 3.61:1). Each line is checked on its
// own: the title is lighter than the lead and the time, so a maximum over
// the band passes while two lines fail. 18px text needs 4.5:1.
#[test]
fn next_up_block_meets_contrast_aa() {
    let img = rasterize("free-for", &free_for_vm());
    let bg = rel_luminance(7, 8, 13); // --bg
    // The brightest pixel of each text line: edges are dimmer than the fill.
    let mut lines: Vec<(u32, u32, f64)> = Vec::new();
    let mut cur: Option<(u32, u32, f64)> = None;
    for y in 380..476 {
        let lum = (20..LEFT_ZONE - 20)
            .map(|x| {
                let (r, g, b) = img.rgb(x, y);
                rel_luminance(r, g, b)
            })
            .fold(0.0, f64::max);
        if lum > bg * 2.0 {
            let c = cur.get_or_insert((y, y, lum));
            c.1 = y;
            c.2 = c.2.max(lum);
        } else if let Some(c) = cur.take() {
            lines.push(c);
        }
    }
    lines.extend(cur);
    assert!(
        lines.len() >= 3,
        "expected the lead, title and time lines, found {}",
        lines.len()
    );
    for (top, bottom, lum) in lines {
        let ratio = (lum + 0.05) / (bg + 0.05);
        assert!(
            ratio >= 4.5,
            "the next-up line at y={top}-{bottom} is {ratio:.2}:1, below 4.5:1"
        );
    }
}

// The NOW label's letters must share a horizontal centre. text-align does not
// reach glyphs in a vertical writing-mode here (gap 20), so the label is
// stacked blocks; N and O are narrower than W.
#[test]
fn now_label_letters_are_centred() {
    let vm = fixture_vm();
    let img = rasterize("fixture", &vm);
    let bar = vm.agenda.now_bar_x_px as u32 + LEFT_ZONE;

    let mut centres = Vec::new();
    let mut letter: Option<(u32, u32)> = None;
    for y in 45..140 {
        // Amber glyphs near the bar, excluding the bar's own column.
        let amber: Vec<u32> = (bar + 5..(bar + 34).min(img.width))
            .filter(|&x| {
                let (r, g, b) = img.rgb(x, y);
                r > 150 && g > 90 && b < 90
            })
            .collect();
        match (amber.first(), amber.last(), letter.as_mut()) {
            (Some(&lo), Some(&hi), Some(l)) => *l = (l.0.min(lo), l.1.max(hi)),
            (Some(&lo), Some(&hi), None) => letter = Some((lo, hi)),
            _ => {
                if let Some((lo, hi)) = letter.take() {
                    centres.push(f64::from(lo + hi) / 2.0);
                }
            }
        }
    }
    if let Some((lo, hi)) = letter {
        centres.push(f64::from(lo + hi) / 2.0);
    }
    assert_eq!(centres.len(), 3, "letters in the NOW label: {centres:?}");
    let spread = centres.iter().copied().fold(f64::MIN, f64::max)
        - centres.iter().copied().fold(f64::MAX, f64::min);
    assert!(
        spread <= 1.0,
        "NOW letters centre at {centres:?}: the stack is ragged"
    );
}

// The temperature labels must not touch the card row above. Nothing clips at
// that boundary, so a label whose ink rises past the chart band lands on the
// cards. Wrong twice (top pad 26, then 32). The worst case is a labelled point
// at the top of the range, which a rising series gives.
#[test]
fn temperature_labels_clear_the_card_row() {
    let now = fixture_now();
    let w = Weather {
        current: conditions(&now, 72.0, 2),
        hourly: rising_hours(&now, 8, |_| 0),
        daily: vec![day(now.date(), 88.0, 64.0, 0, 2)],
    };
    let vm = build(&now, &[], Some(&w), Vec::new(), None);
    let img = rasterize("temperatures", &vm);

    let band_top = (upnext_model::RIBBON_HEIGHT_PX + upnext_model::AGENDA_HEIGHT_PX) as u32;
    // The labels are --text, much lighter than the curve or the bars.
    let top = (band_top - 30..band_top + 80)
        .find(|&y| {
            (LEFT_ZONE..img.width).any(|x| {
                let (r, g, b) = img.rgb(x, y);
                r > 190 && g > 195 && b > 210
            })
        })
        .expect("no temperature labels in the weather band");
    // Clearance, not containment: 5px read as touching. The inset gives 13.
    assert!(
        top >= band_top + 10,
        "the top label starts at y={top}, {}px below the card row at y={band_top}",
        top as i64 - i64::from(band_top)
    );
}

// The end-of-day quote must not push the left panel apart. An unbounded quote
// grows in place over the TOMORROW preview; .nb-quote's line clamp is the
// backstop. Measured: 43 inked rows clamped, 54 unclamped.
#[test]
fn long_quote_does_not_collapse_the_left_panel() {
    let now = utc(2026, 9, 1, 19, 30);
    let evs = [
        ev("Vendor Call", "", mins(&now, -90), mins(&now, -65)),
        ev(
            "Morning Standup",
            "",
            mins(&now, 14 * 60),
            mins(&now, 14 * 60 + 30),
        ),
    ];
    let w = Weather {
        current: conditions(&now, 88.0, 0),
        hourly: (0..20)
            .map(|i| upnext_weather::HourPoint {
                time: mins(&now, (i - 8) * 60),
                temp: 80.0,
                precip_prob: 0,
                code: 0,
            })
            .collect(),
        daily: vec![day(now.date(), 98.0, 70.0, 0, 0)],
    };
    let mut vm = build(&now, &evs, Some(&w), Vec::new(), None);
    // Far longer than any real quote: this is the backstop.
    let text = "achievement ".repeat(40).trim().chars().take(400).collect();
    assert!(
        vm.now_block.set_quote(Quote {
            text,
            author: "Seneca".into(),
        }),
        "the fixture is not the end-of-day state"
    );
    let img = rasterize("long-quote", &vm);

    let inked = (400..480)
        .filter(|&y| {
            (20..LEFT_ZONE - 20).any(|x| {
                let (r, g, b) = img.rgb(x, y);
                r + g + b > 150
            })
        })
        .count();
    assert!(
        inked <= 48,
        "{inked} inked rows in the TOMORROW band: the quote overlaps it (check the line clamp on .nb-quote)"
    );
}

// A card's bottom border must be inside the band. A flex row overshot a
// stretched child by its padding, clipping the border; the inset is on the
// entries for that reason. This also keeps the render honest against
// card_rects.
#[test]
fn card_borders_are_inside_the_band() {
    let vm = fixture_vm();
    let img = rasterize("fixture", &vm);
    let want_top = upnext_model::RIBBON_HEIGHT_PX + upnext_model::AGENDA_ROW_PAD_TOP;
    let want_h = upnext_model::CARD_HEIGHT_PX;
    let want_bot = want_top + want_h - 1.0;

    // A full-height card, not a stacked row, whose borders sit mid-band.
    let rect = vm
        .agenda
        .card_rects()
        .into_iter()
        .map(|cr| cr.rect)
        .find(|r| r.h == want_h)
        .expect("the fixture has no full-height card");
    let x = (rect.x + rect.w / 2.0) as u32;
    let border: Vec<u32> = (30..300)
        .filter(|&y| {
            let (r, g, b) = img.rgb(x, y);
            b > r + 25 && r + g + b > 150
        })
        .collect();
    let (Some(&top), Some(&bot)) = (border.first(), border.last()) else {
        panic!("no card border at x={x}");
    };
    assert!(
        (f64::from(top) - want_top).abs() <= 2.0,
        "top border at y={top}, want ~{want_top}"
    );
    assert!(
        (f64::from(bot) - want_bot).abs() <= 2.0,
        "bottom border at y={bot}, want ~{want_bot}: it is drawn outside the band"
    );
}

/// Events at one time, two to three hours from the fixture's now.
fn stacked_vm(titles: &[(&str, &str)]) -> ViewModel {
    let now = fixture_now();
    let evs: Vec<_> = titles
        .iter()
        .map(|(t, c)| ev(t, c, mins(&now, 120), mins(&now, 180)))
        .collect();
    build(&now, &evs, None, Vec::new(), None)
}

/// The number of pixels in the band [left, right) at y that are brighter
/// than `sum`.
fn lit(img: &Raster, y: u32, left: u32, right: u32, sum: i32) -> usize {
    (left..right)
        .filter(|&x| {
            let (r, g, b) = img.rgb(x, y);
            r + g + b > sum
        })
        .count()
}

// Three rows in a stack must all be drawn inside the band. Nothing clips at
// the document level, so overflow shows only against the weather zone below.
#[test]
fn three_up_stack_stays_inside_the_band() {
    let vm = stacked_vm(&[
        ("One", "#4f9cff"),
        ("Two", "#4f9cff"),
        ("Three", "#4f9cff"),
        ("Four", "#4f9cff"),
        ("Five", "#4f9cff"),
    ]);
    let stack = vm
        .agenda
        .cards
        .iter()
        .find_map(|c| match &c.kind {
            CardKind::Stack(s) => Some(s),
            _ => None,
        })
        .expect("the fixture produced no stack");
    assert_eq!(stack.rows.len(), MAX_STACK_ROWS);
    let img = rasterize("three-up", &vm);

    let r = vm.agenda.card_rects()[0].rect;
    let band_bottom = (upnext_model::RIBBON_HEIGHT_PX + upnext_model::AGENDA_HEIGHT_PX) as u32;
    for y in band_bottom + 2..band_bottom + 14 {
        let n = lit(&img, y, r.x as u32, (r.x + r.w) as u32, 150);
        assert!(
            n <= 40,
            "y={y} has {n} lit pixels under the stack: a row is past the band"
        );
    }
}

// A stack's tap targets must match the rows the engine paints. .evt-stack is
// painted from the band's top edge, and card_rects encodes that exception;
// rows 10px off send a tap to the neighbour.
#[test]
fn stack_rects_match_the_render() {
    let vm = stacked_vm(&[("JP office hours", "#4f9cff"), ("Product leads", "#ff7a59")]);
    let rects: Vec<Rect> = vm
        .agenda
        .card_rects()
        .into_iter()
        .map(|cr| cr.rect)
        .collect();
    assert_eq!(rects.len(), 2, "stacked rows");
    let img = rasterize("stack", &vm);

    // A row's top border is a 3px rule in its accent colour, edge to edge:
    // the one saturated thing that locates a row.
    let left = rects[0].x as u32 + 8;
    let right = (rects[0].x + rects[0].w) as u32 - 8;
    let accent_run = |y: u32| {
        (left..right)
            .filter(|&x| {
                let (r, g, b) = img.rgb(x, y);
                let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
                hi > 90 && hi - lo > 40
            })
            .count() as u32
    };
    let half = (right - left) / 2;
    for (i, r) in rects.iter().enumerate() {
        let y = r.y as u32;
        assert!(
            (y - 4..=y + 4).any(|y| accent_run(y) > half),
            "row {i} has no accent border at y={y}, where its rect starts"
        );
    }
    // And nothing past the band: that put a stacked row on the weather chart.
    let band_bottom = (upnext_model::RIBBON_HEIGHT_PX + upnext_model::AGENDA_HEIGHT_PX) as u32;
    if let Some(y) = (band_bottom + 2..band_bottom + 40).find(|&y| accent_run(y) > half) {
        panic!("the stack paints at y={y}, past the band at {band_bottom}");
    }
}

// The Go golden render, kept as a fixture. The Rust template renders the same
// view model, so the two rasters must agree; the markup differs only in
// whitespace.
#[test]
fn render_matches_the_go_golden_raster() {
    let go = rasterize_html("go-golden", include_str!("../../testdata/dashboard.html"));
    let rust = rasterize("fixture", &fixture_vm());
    let differ = go
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rust.data.as_chunks::<4>().0)
        .filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 8))
        .count();
    // Set VIEW_PNG_DIR to compare go-golden.png with fixture.png by eye.
    assert!(
        differ < 200,
        "{differ} pixels differ from the Go golden render"
    );
}
