//! Weather condition icons and their text.

use upnext_weather::WmoCode;

/// The icon files, by stem, as authored (24px viewBox, width/height 24).
pub(crate) const ICONS: &[(&str, &str)] = &[
    ("clear", include_str!("../icons/clear.svg")),
    ("mainly-clear", include_str!("../icons/mainly-clear.svg")),
    ("partly-cloudy", include_str!("../icons/partly-cloudy.svg")),
    ("overcast", include_str!("../icons/overcast.svg")),
    ("fog", include_str!("../icons/fog.svg")),
    ("drizzle", include_str!("../icons/drizzle.svg")),
    ("rain", include_str!("../icons/rain.svg")),
    ("snow", include_str!("../icons/snow.svg")),
    ("heavy-snow", include_str!("../icons/heavy-snow.svg")),
    ("showers", include_str!("../icons/showers.svg")),
    ("thunderstorm", include_str!("../icons/thunderstorm.svg")),
];

/// The icon stem for a WMO weather code.
fn wmo_icon(code: WmoCode) -> &'static str {
    match code {
        0 => "clear",
        1 => "mainly-clear",
        2 => "partly-cloudy",
        45 | 48 => "fog",
        51 | 53 | 55 => "drizzle",
        61 | 63 | 65 | 80 | 81 => "rain",
        71 | 73 => "snow",
        75 => "heavy-snow",
        82 => "showers",
        95 | 96 | 99 => "thunderstorm",
        _ => "overcast",
    }
}

/// Inline SVG markup for a WMO weather code, sized to fill a `size_px` box.
///
/// Never emoji: the board has no emoji font, and omnidoc paints glyphs from
/// outlines only (no bitmap or colour layers), so vector art is the only
/// option. The size is written onto the `<svg>` so each call site states its
/// box; the authored 24px would otherwise win over the CSS box and draw a dot
/// in a 50px slot. The viewBox stays, so the art scales instead of cropping.
pub fn icon(code: WmoCode, size_px: u32) -> String {
    let stem = wmo_icon(code);
    let svg = ICONS
        .iter()
        .find(|(name, _)| *name == stem)
        .map_or(r#"<svg viewBox="0 0 24 24"></svg>"#, |(_, svg)| svg);
    sized(svg, size_px)
}

/// `svg` with the root element's width and height replaced by `size_px`.
pub(crate) fn sized(svg: &str, size_px: u32) -> String {
    let svg = svg.trim();
    let Some(body) = svg.strip_prefix("<svg") else {
        return svg.to_owned();
    };
    // Only the root tag: a child's own width (a <rect>) is not the icon size.
    let tag_end = body.find('>').unwrap_or(body.len());
    let (tag, rest) = body.split_at(tag_end);
    let tag = strip_attr(&strip_attr(tag, "width"), "height");
    format!(r#"<svg width="{size_px}" height="{size_px}"{tag}{rest}"#)
}

/// `tag` without the attribute `name="..."`, which must follow whitespace (so
/// `stroke-width` is left alone).
fn strip_attr(tag: &str, name: &str) -> String {
    let mut out = String::with_capacity(tag.len());
    let mut rest = tag;
    while let Some(i) = rest.find(&format!("{name}=\"")) {
        let preceded_by_space = rest[..i].ends_with(char::is_whitespace);
        let value_start = i + name.len() + 2;
        let Some(len) = rest[value_start..].find('"') else {
            break;
        };
        let end = value_start + len + 1;
        if preceded_by_space {
            out.push_str(rest[..i].trim_end());
        } else {
            out.push_str(&rest[..end]);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The short condition text shown beside the current temperature, e.g.
/// "Clear", "Heavy rain". The stylesheet sets the case.
pub fn describe(code: WmoCode) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mainly clear",
        2 => "Partly cloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51 | 53 | 55 => "Drizzle",
        61 | 63 => "Rain",
        65 => "Heavy rain",
        71 | 73 => "Snow",
        75 => "Heavy snow",
        80..=82 => "Showers",
        95 | 96 | 99 => "Thunderstorm",
        _ => "—",
    }
}
