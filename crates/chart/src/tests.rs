use jiff::tz::TimeZone;
use jiff::{SignedDuration, Zoned, civil};
use upnext_model::{TRACK_WIDTH, Window};
use upnext_weather::HourPoint;

use super::*;
use crate::icons::ICONS;

const TRACK: f64 = TRACK_WIDTH as f64;

fn utc(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> Zoned {
    civil::date(y, mo, d)
        .at(h, mi, 0, 0)
        .to_zoned(TimeZone::UTC)
        .unwrap()
}

fn hours(t: &Zoned, h: i64) -> Zoned {
    t.checked_add(SignedDuration::from_hours(h)).unwrap()
}

fn point(time: Zoned, temp: f64, precip_prob: u8) -> HourPoint {
    HourPoint {
        time,
        temp,
        precip_prob,
        code: 0,
    }
}

fn window(start: &Zoned, span_h: i64) -> Window {
    Window {
        start: start.clone(),
        end: hours(start, span_h),
        width_px: 1540.0,
    }
}

/// The agenda window `span_window` is given; only its width is read.
fn agenda(width_px: f64) -> Window {
    let t = utc(2026, 1, 1, 0, 0);
    Window {
        start: t.clone(),
        end: t,
        width_px,
    }
}

const KNOWN: [u8; 11] = [0, 1, 2, 3, 45, 51, 61, 71, 75, 82, 95];

#[test]
fn icon_returns_svg_for_known_codes() {
    for code in KNOWN {
        assert!(icon(code, 40).starts_with("<svg"), "icon({code})");
    }
}

#[test]
fn icon_falls_back_for_unknown_code() {
    assert!(icon(200, 40).starts_with("<svg"));
}

// The icons ship at width="24", which overrides the CSS box on this engine,
// so an unsized icon rendered as a dot in a 50px slot.
#[test]
fn icon_is_sized_to_the_requested_box() {
    for code in [0, 2, 61, 200] {
        let got = icon(code, 50);
        assert!(
            got.contains(r#"width="50""#) && got.contains(r#"height="50""#),
            "icon({code}, 50) = {got:.80}"
        );
        assert!(
            !got.contains(r#""24""#),
            "icon({code}) keeps the authored size"
        );
        // Without the viewBox the art is cropped instead of scaled.
        assert!(
            got.contains(r#"viewBox="0 0 24 24""#),
            "icon({code}) lost its viewBox"
        );
    }
}

#[test]
fn icon_sizing_leaves_child_attributes_alone() {
    let svg = r#"<svg viewBox="0 0 24 24" width="24" height="24"><rect width="3" height="4" stroke-width="2"/></svg>"#;
    assert_eq!(
        crate::icons::sized(svg, 50),
        r#"<svg width="50" height="50" viewBox="0 0 24 24"><rect width="3" height="4" stroke-width="2"/></svg>"#
    );
}

// omnidoc does not inherit stroke properties from the root <svg>: a path that
// relies on an inherited stroke paints nothing, and the sun was a bare dot.
#[test]
fn icon_strokes_are_not_inherited_from_root() {
    for (name, svg) in ICONS {
        let end = svg.find('>').unwrap() + 1;
        let (root, body) = svg.split_at(end);
        assert!(
            !root.contains("stroke="),
            "{name}: the root <svg> has stroke=; children do not inherit it"
        );
        assert!(
            !body.contains("stroke-width=") || body.contains("stroke="),
            "{name}: has stroke-width but no stroke on any child"
        );
    }
}

// The board cannot render emoji; a regression here is invisible on screen.
#[test]
fn icon_never_returns_emoji() {
    for code in KNOWN {
        assert!(icon(code, 40).is_ascii(), "icon({code}) is not ASCII");
    }
}

fn hourly_fixture() -> Vec<HourPoint> {
    let base = utc(2026, 8, 25, 9, 0);
    let temps = [68.0, 70.0, 73.0, 77.0, 80.0, 82.0, 81.0, 78.0];
    let probs = [0, 10, 20, 40, 60, 30, 10, 0];
    (0..8)
        .map(|i| point(hours(&base, i as i64), temps[i], probs[i]))
        .collect()
}

#[test]
fn hourly_produces_svg() {
    let win = window(&utc(2026, 8, 25, 9, 0), 8);
    let got = hourly(&hourly_fixture(), &win, 104.0);
    assert!(got.starts_with("<svg"));
    assert!(got.contains("<path"), "no temperature curve");
    assert!(got.contains("<rect"), "no precipitation bars");
}

#[test]
fn hourly_handles_no_data() {
    let win = window(&utc(2026, 8, 25, 9, 0), 8);
    let got = hourly(&[], &win, 104.0);
    assert!(!got.contains("NaN"));
    assert!(got.starts_with("<svg") && got.ends_with("</svg>"), "{got}");
}

/// The y coordinates of the curve's `d` attribute.
fn path_ys(svg: &str) -> Vec<f64> {
    let i = svg
        .find(&format!(r#"stroke="{CURVE_COLOR}""#))
        .expect("no temperature path");
    let start = i + svg[i..].find(r#" d=""#).expect("no d attribute") + 4;
    let end = start + svg[start..].find('"').unwrap();
    // Fields alternate x (with its M/L verb) and y.
    svg[start..end]
        .split_whitespace()
        .skip(1)
        .step_by(2)
        .map(|y| y.parse().unwrap())
        .collect()
}

/// The x coordinates of the curve's `d` attribute.
fn path_xs(svg: &str) -> Vec<f64> {
    let i = svg.find(r#" d="M"#).expect("no curve path") + 4;
    let end = i + svg[i..].find('"').unwrap();
    svg[i..end]
        .split_whitespace()
        .step_by(2)
        .map(|x| x[1..].parse().unwrap())
        .collect()
}

// The y scale must come from the plotted points only. A 35F overnight low
// before the window owned the scale and flattened the visible curve.
#[test]
fn hourly_ignores_out_of_window_outlier_for_scale() {
    let base = utc(2026, 8, 25, 9, 0);
    let win = window(&base, 4);
    let in_window = [70.0, 71.5, 73.0, 74.5];
    let mut pts = vec![point(hours(&base, -10), 35.0, 0)];
    pts.extend(
        in_window
            .iter()
            .enumerate()
            .map(|(i, &t)| point(hours(&base, i as i64), t, 0)),
    );

    let ys = path_ys(&hourly(&pts, &win, 104.0));
    assert_eq!(ys.len(), in_window.len(), "the outlier was plotted: {ys:?}");
    let spread =
        ys.iter().copied().fold(f64::MIN, f64::max) - ys.iter().copied().fold(f64::MAX, f64::min);
    // A real 4.5F climb must span a real part of the drawing area.
    let half_area = 104.0 * 0.7 / 2.0;
    assert!(
        spread > half_area,
        "spread {spread:.1}px, curve is flat: {ys:?}"
    );
}

#[test]
fn hourly_matches_golden() {
    let win = window(&utc(2026, 8, 25, 9, 0), 8);
    let got = hourly(&hourly_fixture(), &win, 104.0);
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/hourly.svg");
    if std::env::var_os("UPDATE_GOLDEN").is_some_and(|v| v == "1") {
        std::fs::write(path, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(path).expect("run with UPDATE_GOLDEN=1 to create");
    assert_eq!(got, want, "SVG differs from the golden");
}

// The chart's "now" must land under the NOW bar. Anchored at a fixed 6h behind
// now, the two disagreed by 246px on a real frame.
#[test]
fn chart_now_lands_under_the_now_bar() {
    let now = utc(2026, 8, 25, 14, 49);
    for bar_x in [0.0, 18.0, 267.0, 513.0, 900.0, 1400.0, TRACK] {
        let win = span_window(&agenda(TRACK), &now, bar_x);
        assert_eq!(
            win.end.duration_since(&win.start),
            CHART_SPAN,
            "bar_x={bar_x}"
        );
        let got = win.x(now.timestamp());
        assert!(
            (got - bar_x).abs() <= 1.0,
            "bar_x={bar_x}: now is at x={got:.1}"
        );
    }
}

// Ticks are on the window's zone's whole hours, and the current hour's tick
// sits left of the bar by the minutes past the hour. A UTC axis read "3 PM"
// under the bar at 09:56 CST.
#[test]
fn hour_ticks_use_the_windows_zone() {
    // UTC+5:30, so a tick on absolute hours lands on the half hour.
    let ist = TimeZone::fixed(jiff::tz::offset(5).saturating_add(SignedDuration::from_mins(30)));
    let now = civil::date(2026, 11, 12)
        .at(9, 56, 0, 0)
        .to_zoned(ist)
        .unwrap();
    let bar_x = 700.0;
    let win = span_window(&agenda(TRACK), &now, bar_x);

    let px_per_hour = TRACK / CHART_SPAN.as_hours() as f64;
    let ticks = hour_ticks(&win);
    let tick = ticks
        .iter()
        .find(|t| t.label == "9 AM")
        .unwrap_or_else(|| panic!("no 9 AM tick at 09:56 local: {ticks:?}"));
    let want = bar_x - 56.0 / 60.0 * px_per_hour;
    assert!(
        (tick.x_px - want).abs() <= 1.0,
        "9 AM at x={:.1}, want {want:.1}",
        tick.x_px
    );
}

// A zero-width agenda must not divide by zero.
#[test]
fn span_window_handles_zero_width() {
    let now = utc(2026, 8, 25, 14, 0);
    let win = span_window(&agenda(0.0), &now, 400.0);
    assert_eq!(win.end.duration_since(&win.start), CHART_SPAN);
}

/// 34 hourly readings around `now`, each with `prob`.
fn long_feed(now: &Zoned, prob: u8) -> Vec<HourPoint> {
    let base = hours(
        &now.with()
            .minute(0)
            .second(0)
            .subsec_nanosecond(0)
            .build()
            .unwrap(),
        -10,
    );
    (0..34)
        .map(|i| point(hours(&base, i), 80.0 + (i % 12) as f64, prob))
        .collect()
}

// The curve must reach both edges of the band. The window starts wherever the
// bar puts it, so the first reading can be most of an hour in: 64px of empty
// band read as the chart being inset from the card row.
#[test]
fn curve_reaches_both_edges() {
    let now = utc(2026, 9, 1, 15, 21);
    let feed = long_feed(&now, 0);
    // Only windows inside the feed: with no reading to interpolate from, a gap
    // is the honest rendering.
    for bar_x in [100.0, 268.0, 513.0] {
        let win = span_window(&agenda(TRACK), &now, bar_x);
        assert!(
            win.start >= feed[0].time && win.end <= feed[feed.len() - 1].time,
            "bar_x={bar_x}: the fixture does not bracket the window"
        );
        let xs = path_xs(&hourly(&feed, &win, 104.0));
        assert!(
            xs[0] <= 1.0,
            "bar_x={bar_x}: the curve starts at x={:.1}",
            xs[0]
        );
        let last = xs.iter().copied().fold(0.0, f64::max);
        assert!(
            last >= TRACK - 1.0,
            "bar_x={bar_x}: the curve ends at x={last:.1}"
        );
    }
}

// Interpolated edge vertices are geometry only: a bar or a label on one would
// claim a measurement at a time not on the hour.
#[test]
fn edge_points_carry_no_data_marks() {
    let now = utc(2026, 9, 1, 15, 21);
    let feed = long_feed(&now, 50); // every real reading draws a bar
    let win = span_window(&agenda(TRACK), &now, 268.0);
    let svg = hourly(&feed, &win, 104.0);
    for tag in ["<rect", "<text"] {
        for (i, _) in svg.match_indices(tag) {
            let x: f64 = svg[i..].split('"').nth(1).unwrap().parse().unwrap();
            assert!(
                x > 0.0 && x < 1539.0,
                "a {tag} is drawn at x={x}, on an interpolated edge vertex"
            );
        }
    }
}

#[test]
fn describe_names_conditions() {
    assert_eq!(describe(0), "Clear");
    assert_eq!(describe(65), "Heavy rain");
    assert_eq!(describe(81), "Showers");
    assert_eq!(describe(200), "—");
}
