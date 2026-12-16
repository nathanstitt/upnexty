//! Renders the view model to a complete HTML document. CSS is inlined and SVG
//! embedded: the board loads no external resources, and omnidoc discards
//! `<script>`, so all layout is static.
//!
//! The stylesheet carries workarounds for engine gaps (`docs/omnidoc-gaps.md`).
//! The Rust omnidoc copied the Go layout behaviour, so they are all still
//! needed.

use std::borrow::Borrow;
use std::fmt;
use std::sync::Arc;

use askama::Template;
use omnidoc_resource::{LoadError, Resource, ResourceLoader};
use upnext_model::{CardKind, GapLabel, StackRow, ViewModel};

/// The stylesheet, inlined into every document.
pub const STYLE_CSS: &str = include_str!("../assets/style.css");

/// The end-of-day mark. Inlined, not an `<img src>`: it never changes, and a
/// reference would cost a loader round trip per render. It carries its own
/// fills (CSS does not cascade into an inline `<svg>` here) and keeps its
/// 100% size, so the stylesheet's box sets its size.
const CHEERS_SVG: &str = include_str!("../assets/img/cheers.svg");

/// The weather curve band's height. It MUST match `#wx-strip` in style.css.
/// The hour axis (`#wx-hours`) is a separate row below it, and the chart
/// insets its own top and bottom, so it takes the whole strip.
pub const CHART_HEIGHT_PX: f64 = 104.0;

/// The colour used when a calendar gives none, or one that is not a colour.
const DEFAULT_COLOR: &str = "#4a90d9";

/// The fonts, by the file name the stylesheet's `@font-face` rules use.
const FONTS: &[(&str, &[u8])] = &[
    ("Roboto.ttf", include_bytes!("../assets/fonts/Roboto.ttf")),
    (
        "Roboto-Medium.ttf",
        include_bytes!("../assets/fonts/Roboto-Medium.ttf"),
    ),
    (
        "Roboto-Bold.ttf",
        include_bytes!("../assets/fonts/Roboto-Bold.ttf"),
    ),
    (
        "Roboto-Black.ttf",
        include_bytes!("../assets/fonts/Roboto-Black.ttf"),
    ),
];

/// A render failure.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("render dashboard template")]
    Template(#[source] askama::Error),
}

/// Serves the embedded fonts to omnidoc, which resolves `@font-face` `url()`
/// references through a resource loader.
///
/// Installing the fonts on the board does not work: omnidoc's OS font lookup
/// matches a hardcoded registry with no Roboto, so an installed family
/// silently resolves to DejaVu (verified on hardware). Embedded, the fonts
/// also ship inside the binary and cannot go missing.
pub fn font_loader() -> Arc<dyn ResourceLoader> {
    Arc::new(FontLoader)
}

#[derive(Debug, Clone, Copy)]
struct FontLoader;

impl ResourceLoader for FontLoader {
    fn load(&self, reference: &str) -> Result<Resource, LoadError> {
        // Only fonts are served; the stylesheet is inlined.
        let name = reference.rsplit('/').next().unwrap_or(reference);
        FONTS
            .iter()
            .find(|(file, _)| *file == name)
            .map(|(_, data)| Resource {
                data: data.to_vec(),
                content_type: "font/ttf".to_owned(),
            })
            .ok_or_else(|| LoadError::NotFound(format!("view: font {name:?}")))
    }
}

/// One day of the forecast row.
#[derive(Debug, Clone, PartialEq)]
struct ForecastDay {
    day: String,
    code: u8,
    hi: String,
    lo: String,
    pop: String,
    has_pop: bool,
}

#[derive(Template)]
#[template(path = "dashboard.html", escape = "html")]
struct Page<'a> {
    vm: &'a ViewModel,
    css: &'static str,
    cheers: &'static str,
    /// The weather strip's `<svg>`, built by `upnext_chart`.
    chart: String,
    forecast: Vec<ForecastDay>,
    hour_ticks: Vec<upnext_chart::Tick>,
    today_pop: String,
}

/// A CSS pixel length, printed to 0.1px.
struct Px(f64);

impl fmt::Display for Px {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.1}px", self.0)
    }
}

// Helpers the template calls. Every value that lands in a `style` attribute
// goes through one of these: it is a formatted number or a validated colour,
// because HTML escaping does not make a value safe inside CSS.
impl Page<'_> {
    fn px(&self, v: impl Borrow<f64>) -> Px {
        Px(*v.borrow())
    }

    fn color<'s>(&self, hex: &'s str) -> &'s str {
        safe_hex_color(hex, DEFAULT_COLOR)
    }

    /// A calendar colour as a faint tint for an all-day pill. The engine
    /// supports #RRGGBBAA, so an alpha suffix is appended.
    fn tint(&self, hex: &str) -> String {
        format!("{}22", safe_hex_color(hex, DEFAULT_COLOR))
    }

    fn icon(&self, code: impl Borrow<u8>, size_px: u32) -> String {
        upnext_chart::icon(*code.borrow(), size_px)
    }

    fn describe(&self, code: impl Borrow<u8>) -> &'static str {
        upnext_chart::describe(*code.borrow())
    }

    fn degrees(&self, t: impl Borrow<f64>) -> String {
        whole(*t.borrow())
    }
}

/// `v` rounded to a whole number, without the "-0" that a value just below
/// zero would otherwise print.
fn whole(v: f64) -> String {
    let s = format!("{v:.0}");
    if s == "-0" { "0".to_owned() } else { s }
}

/// `hex` if it is a literal `#RGB` or `#RRGGBB` colour, else `def`.
///
/// Calendar colours come from a remote feed and go into a `style` attribute.
/// A COLOR of `red;background:url(...)` would inject declarations; checking
/// the shape leaves nothing to reason about.
pub fn safe_hex_color<'a>(hex: &'a str, def: &'a str) -> &'a str {
    match hex.strip_prefix('#') {
        Some(digits)
            if matches!(digits.len(), 3 | 6) && digits.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            hex
        }
        _ => def,
    }
}

/// The full HTML document for a view model.
pub fn render(vm: &ViewModel) -> Result<String, Error> {
    let forecast = vm
        .forecast
        .iter()
        .enumerate()
        .map(|(i, d)| ForecastDay {
            day: if i == 0 {
                "Today".to_owned()
            } else {
                d.date.strftime("%a").to_string()
            },
            code: d.code,
            hi: whole(d.hi),
            lo: whole(d.lo),
            pop: if d.precip_prob > 0 {
                format!("{}%", d.precip_prob)
            } else {
                "—".to_owned()
            },
            has_pop: d.precip_prob > 0,
        })
        .collect();

    // The strip and its hour axis share one window, anchored to the NOW bar:
    // the bar spans both bands and claims one instant for the whole panel.
    let wx_win = upnext_chart::span_window(&vm.window, &vm.now, vm.agenda.now_bar_x_px);

    let page = Page {
        vm,
        css: STYLE_CSS,
        cheers: CHEERS_SVG,
        chart: upnext_chart::hourly(&vm.hourly, &wx_win, CHART_HEIGHT_PX),
        forecast,
        hour_ticks: upnext_chart::hour_ticks(&wx_win),
        today_pop: format!("{}%", vm.forecast.first().map_or(0, |d| d.precip_prob)),
    };
    page.render().map_err(Error::Template)
}

#[cfg(test)]
mod tests;
