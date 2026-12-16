//! Renders weather data as SVG. SVG rather than `<canvas>` because omnidoc
//! has no JavaScript engine, and rather than emoji or PNG because the board
//! has no emoji font and vector art scales cleanly.

mod icons;

use std::fmt::Write as _;

use jiff::{SignedDuration, Timestamp, Zoned};
use upnext_model::Window;
use upnext_weather::HourPoint;

pub use icons::{describe, icon};

// The chart covers a window around the present, not one that starts at the
// agenda's left edge. A window anchored at the agenda's start ran 8 PM to
// 6 PM: it opened at night and pushed the afternoon peak off the right edge.
//
// The span must also be wide enough to show a curve. The agenda's ~4h gave
// 4-5 points 385px apart, which read as a straight diagonal; a real 78-113F
// swing was invisible. 18h gives ~18 points at ~85px.
pub const CHART_PAST: SignedDuration = SignedDuration::from_hours(6);
pub const CHART_FWD: SignedDuration = SignedDuration::from_hours(12);
pub const CHART_SPAN: SignedDuration = SignedDuration::from_hours(6 + 12);

/// The chart's window: [`CHART_SPAN`] wide, placed so that `now` falls under
/// the NOW bar at `now_bar_x_px`.
///
/// The agenda (a card list) and the chart (a time axis) do not share a scale,
/// but they do share the NOW bar, which spans both bands and asserts one
/// instant for the whole panel. With "now" fixed at 6/18 of the width, the
/// sweeping bar crossed the curve 246px (about 2.9 hours) from the present.
/// The span stays fixed, so near the left edge the curve is nearly all
/// forecast: the bar's position is the thing that must not lie.
pub fn span_window(agenda: &Window, now: &Zoned, now_bar_x_px: f64) -> Window {
    let frac = if agenda.width_px > 0.0 {
        (now_bar_x_px / agenda.width_px).clamp(0.0, 1.0)
    } else {
        0.0
    };
    // Truncated to whole nanoseconds, as a Go `time.Duration` was.
    let past = SignedDuration::from_nanos((frac * CHART_SPAN.as_nanos() as f64) as i64);
    let start = now.saturating_sub(past);
    let end = start.saturating_add(CHART_SPAN);
    Window {
        start,
        end,
        width_px: agenda.width_px,
    }
}

// Colours are SVG presentation attributes, not CSS classes: on this engine a
// stylesheet rule does not cascade into an inline <svg>'s children, so a
// class-based stroke paints nothing. Keep in sync with :root in style.css by
// eye; there is no way to share them.
const CURVE_COLOR: &str = "#7ec8f0"; // --wx-curve
const PRECIP_COLOR: &str = "rgba(74,144,217,0.55)";
// Read from across a room: the panel's text colour near body-text size. The
// dim 17px they were receded into the background.
const LABEL_COLOR: &str = "#dde3ef"; // --text
const LABEL_SIZE: u32 = 26;

// The top inset makes room for the label above each point. SVG text grows up
// from its baseline, which sits LABEL_OFFSET_PX above the point, so the inset
// must cover LABEL_OFFSET_PX + LABEL_INK_ASCENT_PX + clearance. The chart band
// butts against the card row above it, so less puts the digits into the cards.
// Wrong twice: at 26 the ascender clipped outside the viewBox; at 32 the ink
// landed 5px into the band. 40 = 10 + 17 + 13 of clearance. Raise it whenever
// LABEL_SIZE or LABEL_OFFSET_PX goes up.
const TOP_PAD_PX: f64 = 40.0;
const BOTTOM_PAD_PX: f64 = 6.0;
/// How far above its point a temperature label's baseline sits.
const LABEL_OFFSET_PX: f64 = 10.0;
/// How far the digits' ink rises above the baseline at LABEL_SIZE. Measured
/// by rasterizing "97": 17px at 26, not the ~21 that 0.8em suggests.
const LABEL_INK_ASCENT_PX: f64 = 17.0;
/// The curve is the subject: 2.5 read as a hairline beside 26px labels.
const CURVE_WIDTH: f64 = 4.0;
/// Labels along the curve. More read as noise at a distance.
const WANT_LABELS: usize = 4;

// A build failure here means LABEL_SIZE or LABEL_OFFSET_PX moved without
// TOP_PAD_PX: re-measure LABEL_INK_ASCENT_PX and raise the inset.
const _: () = assert!(TOP_PAD_PX >= LABEL_OFFSET_PX + LABEL_INK_ASCENT_PX + 8.0);

/// One vertex of the curve.
#[derive(Debug, Clone, Copy)]
struct Pt {
    x: f64,
    temp: f64,
    prob: u8,
    /// Interpolated onto the band's edge, not a reading. A curve vertex only:
    /// no precipitation, no label, and not counted in the bar width, all of
    /// which would claim an hour that was never measured.
    edge: bool,
}

/// The temperature curve and precipitation bars across `win`, as an `<svg>`
/// of `win.width_px` by `height_px`. The hour axis is separate HTML below it.
pub fn hourly(hourly: &[HourPoint], win: &Window, height_px: f64) -> String {
    let mut b = String::new();
    let _ = write!(
        b,
        r#"<svg viewBox="0 0 {w:.0} {h:.0}" width="{w:.0}" height="{h:.0}" class="wx-chart">"#,
        w = win.width_px,
        h = height_px,
    );
    draw(&mut b, hourly, win, height_px);
    b.push_str("</svg>");
    b
}

fn draw(b: &mut String, hourly: &[HourPoint], win: &Window, chart_h: f64) {
    if hourly.is_empty() || chart_h <= 0.0 {
        return;
    }

    // win.end is excluded: it maps to width_px, which puts its precipitation
    // bar entirely past the right edge.
    let mut pts: Vec<Pt> = hourly
        .iter()
        .filter(|h| h.time >= win.start && h.time < win.end)
        .map(|h| Pt {
            x: win.x(h.time.timestamp()),
            temp: h.temp,
            prob: h.precip_prob,
            edge: false,
        })
        .collect();
    let (Some(first), Some(last)) = (pts.first().copied(), pts.last().copied()) else {
        return;
    };

    // Carry the curve out to both edges. The data is on the hour but the
    // window starts wherever the NOW bar puts it, which left up to 64px of
    // empty band that read as the chart being inset. The edge value is
    // interpolated from real readings, so it is the segment the curve would
    // have drawn anyway, clipped to the band.
    if let Some(e) = edge_at(hourly, win, win.start.timestamp())
        && e.x < first.x
    {
        pts.insert(0, e);
    }
    if let Some(e) = edge_at(hourly, win, win.end.timestamp())
        && e.x > last.x
    {
        pts.push(e);
    }

    // The scale comes from the plotted points only: an out-of-window
    // overnight low flattened the visible curve.
    let mut min_t = pts[0].temp;
    let mut max_t = pts[0].temp;
    for p in &pts[1..] {
        min_t = min_t.min(p.temp);
        max_t = max_t.max(p.temp);
    }
    if max_t - min_t < 1.0 {
        max_t = min_t + 1.0; // a flat forecast: no division by zero
    }
    let temp_y = |t: f64| {
        TOP_PAD_PX + (1.0 - (t - min_t) / (max_t - min_t)) * (chart_h - TOP_PAD_PX - BOTTOM_PAD_PX)
    };

    // Indices of real readings. Edge vertices are not hours: counting them
    // would narrow every bar, and labelling one would print a temperature
    // never measured at a time not on the hour.
    let real: Vec<usize> = (0..pts.len()).filter(|&i| !pts[i].edge).collect();

    // Bars first, so the curve draws over them.
    let bar_w = win.width_px / real.len().max(1) as f64;
    for p in pts.iter().filter(|p| p.prob > 0) {
        let h = f64::from(p.prob) / 100.0 * chart_h * 0.5;
        let _ = write!(
            b,
            r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{PRECIP_COLOR}"/>"#,
            p.x,
            chart_h - h,
            bar_w * 0.6,
            h,
        );
    }

    let _ = write!(
        b,
        r#"<path fill="none" stroke="{CURVE_COLOR}" stroke-width="{CURVE_WIDTH:.1}" stroke-linecap="round" stroke-linejoin="round" d=""#
    );
    for (i, p) in pts.iter().enumerate() {
        let verb = if i == 0 { 'M' } else { 'L' };
        let _ = write!(b, "{verb}{:.1} {:.1} ", p.x, temp_y(p.temp));
    }
    b.push_str(r#""/>"#);

    // The count follows the point total, so the window can change and this
    // stays at WANT_LABELS. Offset by half a stride so the first label is not
    // at x=0, where the viewBox would clip it.
    let stride = (real.len() / WANT_LABELS).max(1);
    for (n, &i) in real.iter().enumerate() {
        if !(n + stride / 2).is_multiple_of(stride) {
            continue;
        }
        let p = pts[i];
        let _ = write!(
            b,
            r#"<text x="{:.1}" y="{:.1}" fill="{LABEL_COLOR}" font-family="Roboto, sans-serif" font-size="{LABEL_SIZE}" font-weight="600">{:.0}&#176;</text>"#,
            p.x,
            temp_y(p.temp) - LABEL_OFFSET_PX,
            p.temp,
        );
    }
}

/// A curve vertex at `at`, interpolated between the readings either side of
/// it. `None` without a reading on both sides: drawing to the edge there would
/// invent data, and a gap is the honest rendering.
fn edge_at(hourly: &[HourPoint], win: &Window, at: Timestamp) -> Option<Pt> {
    let before = hourly
        .iter()
        .filter(|h| h.time.timestamp() <= at)
        .max_by_key(|h| h.time.timestamp())?;
    let after = hourly
        .iter()
        .filter(|h| h.time.timestamp() > at)
        .min_by_key(|h| h.time.timestamp())?;
    let span = after.time.duration_since(&before.time).as_secs_f64();
    if span <= 0.0 {
        return None;
    }
    let f = at.duration_since(before.time.timestamp()).as_secs_f64() / span;
    Some(Pt {
        x: win.x(at),
        temp: before.temp + f * (after.temp - before.temp),
        prob: 0,
        edge: true,
    })
}

/// One label on the weather strip's hour axis.
#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    pub x_px: f64,
    /// "3 PM".
    pub label: String,
}

/// Axis labels across `win`, one every third hour.
///
/// At the 18h span an hour is ~85px. Two-hourly gave 9 labels that competed
/// with the temperature labels; three-hourly gives 6 and reads as an axis.
/// The hours are whole in the window's own zone (the panel's, from
/// [`span_window`]): in UTC the axis read "3 PM" under the bar at 09:56 CST,
/// and absolute truncation puts ticks on the half hour in a +5:30 zone.
pub fn hour_ticks(win: &Window) -> Vec<Tick> {
    if win.end < win.start || win.width_px <= 0.0 {
        return Vec::new();
    }
    let Ok(mut t) = win
        .start
        .with()
        .minute(0)
        .second(0)
        .subsec_nanosecond(0)
        .build()
    else {
        return Vec::new();
    };
    let hour = SignedDuration::from_hours(1);
    let mut out = Vec::new();
    while t <= win.end {
        if t >= win.start && t.hour() % 3 == 0 {
            out.push(Tick {
                x_px: win.x(t.timestamp()),
                label: t.strftime("%-I %p").to_string(),
            });
        }
        let Ok(next) = t.checked_add(hour) else {
            break;
        };
        t = next;
    }
    out
}

#[cfg(test)]
mod tests;
