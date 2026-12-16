//! Tests of the HTML output and of the stylesheet. The raster tests, which
//! read the rendered pixels, are in `raster`.

mod raster;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Zoned, civil};
use upnext_calendar::{Event, Rsvp};
use upnext_config::Config;
use upnext_model::{
    AGENDA_HEIGHT_PX, AGENDA_MIN_CUR_W, AGENDA_ROW_PAD_BOT, AGENDA_ROW_PAD_TOP, CARD_WIDTH_PX,
    CardKind, RIBBON_HEIGHT_PX, STACK_ROW_GAP_PX, SetupHint, ViewModel, dialog_geometry as dg,
};
use upnext_weather::{Conditions, DayPoint, HourPoint, Weather};

use super::*;

pub(crate) fn utc(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> Zoned {
    civil::date(y, mo, d)
        .at(h, mi, 0, 0)
        .to_zoned(TimeZone::UTC)
        .unwrap()
}

/// `t` plus `m` minutes.
pub(crate) fn mins(t: &Zoned, m: i64) -> Zoned {
    t.checked_add(SignedDuration::from_mins(m)).unwrap()
}

pub(crate) fn ev(title: &str, color: &str, start: Zoned, end: Zoned) -> Event {
    Event {
        calendar: String::new(),
        color: color.into(),
        title: title.into(),
        uid: String::new(),
        location: String::new(),
        description: String::new(),
        start,
        end,
        all_day: false,
        status: Rsvp::None,
        cancelled: false,
    }
}

pub(crate) fn utc_config() -> Config {
    let mut c = Config::default();
    c.location.timezone = "UTC".into();
    c
}

pub(crate) fn build(
    now: &Zoned,
    events: &[Event],
    weather: Option<&Weather>,
    errors: Vec<String>,
    setup: Option<SetupHint>,
) -> ViewModel {
    upnext_model::build(
        now.timestamp(),
        &utc_config(),
        events,
        weather,
        errors,
        setup,
    )
}

pub(crate) fn conditions(now: &Zoned, temp: f64, code: u8) -> Conditions {
    Conditions {
        time: now.clone(),
        temp,
        code,
        is_day: true,
    }
}

pub(crate) fn day(date: civil::Date, hi: f64, lo: f64, precip_prob: u8, code: u8) -> DayPoint {
    DayPoint {
        date,
        hi,
        lo,
        precip_prob,
        code,
    }
}

/// `n` hourly readings from `now`, rising 1 degree an hour from 70, with
/// `prob(i)` precipitation.
pub(crate) fn rising_hours(now: &Zoned, n: i64, prob: impl Fn(i64) -> u8) -> Vec<HourPoint> {
    (0..n)
        .map(|i| HourPoint {
            time: mins(now, i * 60),
            temp: 70.0 + i as f64,
            precip_prob: prob(i),
            code: 0,
        })
        .collect()
}

pub(crate) fn fixture_now() -> Zoned {
    utc(2026, 8, 25, 10, 42)
}

/// A populated view model: a stacked pair, a loose card, an all-day event,
/// weather and a forecast.
pub(crate) fn fixture_vm() -> ViewModel {
    let now = fixture_now();
    let mut holiday = ev(
        "Company Holiday",
        "#4f9cff",
        utc(2026, 8, 25, 0, 0),
        mins(&now, 24 * 60),
    );
    holiday.all_day = true;
    let mut sync = ev(
        "Design Review Sync",
        "#ff7a59",
        mins(&now, 16),
        mins(&now, 45),
    );
    sync.location = "Room B".into();
    let evs = [
        // Standup and the Sync overlap, so the row renders them as one stack:
        // that covers the stack branch of the template.
        ev("Standup", "#4f9cff", mins(&now, 10), mins(&now, 20)),
        sync,
        // Clear of the pair, so the fixture also has a loose card.
        ev("Focus Block", "#6ad28a", mins(&now, 90), mins(&now, 150)),
        holiday,
    ];
    let w = Weather {
        current: conditions(&now, 72.0, 2),
        hourly: rising_hours(&now, 8, |i| (i * 5) as u8),
        daily: vec![
            day(now.date(), 88.0, 64.0, 20, 2),
            day(now.date().tomorrow().unwrap(), 90.0, 66.0, 0, 0),
        ],
    };
    build(&now, &evs, Some(&w), Vec::new(), None)
}

fn empty_vm(errors: Vec<String>, setup: Option<SetupHint>) -> ViewModel {
    build(&fixture_now(), &[], None, errors, setup)
}

fn html(vm: &ViewModel) -> String {
    render(vm).unwrap()
}

fn hint(connecting: &str) -> SetupHint {
    SetupHint {
        ap_name: "upnext-1bfd".into(),
        password: "4c1bfd".into(),
        url: "http://192.168.4.1".into(),
        connecting: connecting.into(),
        ..SetupHint::default()
    }
}

#[test]
fn render_produces_complete_document() {
    let got = html(&fixture_vm());
    for want in ["<!DOCTYPE html>", "<html", "</html>", "<style>"] {
        assert!(got.contains(want), "output is missing {want:?}");
    }
    // The board loads no external resources, and omnidoc discards scripts.
    assert!(!got.contains("<link"), "CSS must be inlined");
    assert!(!got.contains("<script"));
}

#[test]
fn render_includes_event_titles_and_clock() {
    let got = html(&fixture_vm());
    for want in ["Standup", "Design Review Sync", "Company Holiday", "10:42"] {
        assert!(got.contains(want), "output is missing {want:?}");
    }
}

#[test]
fn render_escapes_titles() {
    let mut vm = fixture_vm();
    // An event card, not index 0: the row can open with a gap chip, which
    // shows no title, and the test would prove nothing.
    let ec = vm
        .agenda
        .cards
        .iter_mut()
        .find_map(|c| match &mut c.kind {
            CardKind::Event(ec) => Some(ec),
            _ => None,
        })
        .expect("the fixture has an event card");
    ec.event.title = "Tom & Jerry <script>".into();
    let got = html(&vm);
    assert!(!got.contains("<script>"), "the title was not escaped");
    assert!(
        !got.contains("Tom & Jerry"),
        "the ampersand was not escaped"
    );
    assert!(
        got.contains("Tom &amp; Jerry &lt;script&gt;")
            || got.contains("Tom &#38; Jerry &#60;script&#62;"),
        "the title is missing or escaped in an unexpected form"
    );
}

// A remote calendar's colour goes into a style attribute, where HTML escaping
// does not help: it must be a colour or be replaced.
#[test]
fn render_replaces_a_colour_that_is_not_a_colour() {
    let mut vm = fixture_vm();
    let evil = "red;background:url(http://x/)";
    for c in &mut vm.agenda.cards {
        if let CardKind::Event(ec) = &mut c.kind {
            ec.event.color = evil.into();
        }
    }
    vm.all_day[0].color = evil.into();
    let got = html(&vm);
    assert!(
        !got.contains("url(http://x/)"),
        "a calendar colour injected CSS"
    );
    assert!(got.contains("border-top-color:#4a90d9"));
}

#[test]
fn safe_hex_color_accepts_only_literal_colours() {
    for ok in ["#abc", "#A1B2C3", "#000000"] {
        assert_eq!(safe_hex_color(ok, "#def"), ok);
    }
    for bad in ["", "#", "abc", "#abcd", "#ggg", "#abc;x", "red", "#ab\"c"] {
        assert_eq!(safe_hex_color(bad, "#def"), "#def", "{bad:?}");
    }
}

#[test]
fn whole_numbers_have_no_negative_zero() {
    assert_eq!(whole(-0.3), "0");
    assert_eq!(whole(-0.6), "-1");
    assert_eq!(whole(71.5), "72");
}

#[test]
fn render_handles_empty_model() {
    let got = html(&empty_vm(vec!["weather: timeout".into()], None));
    assert!(got.contains("10:42"), "the clock must render with no data");
}

// An empty agenda is ambiguous: "not fetched yet" and "nothing scheduled"
// give the same model, so the panel must not assert the second during the
// first.
#[test]
fn render_shows_fetching_while_loading() {
    let mut vm = empty_vm(Vec::new(), None);
    vm.loading = true;
    let got = html(&vm);
    assert!(got.contains("Fetching"));
    assert!(!got.contains("No more events today"));
    assert!(!got.contains("Done for the day"));
}

#[test]
fn render_shows_no_events_once_loaded() {
    let got = html(&empty_vm(Vec::new(), None));
    assert!(got.contains("No more events today"));
    assert!(!got.contains("Fetching"));
}

// A board that cannot associate never fetches: "Fetching..." would hide the
// only thing the user can act on.
#[test]
fn render_setup_hint_outranks_loading() {
    let mut vm = empty_vm(
        Vec::new(),
        Some(SetupHint {
            ap_name: "upnext-1bfd".into(),
            password: "4c1bfd".into(),
            ..SetupHint::default()
        }),
    );
    vm.loading = true;
    let got = html(&vm);
    assert!(got.contains("upnext-1bfd"));
    assert!(!got.contains("Fetching&hellip;"));
}

// Both directions of the stale flag: one stuck on is as wrong as one stuck
// off, and nobody watches an unattended panel for either.
#[test]
fn render_shows_stale_flag_when_stale() {
    let vm = empty_vm(vec!["weather: timeout".into()], None);
    assert!(vm.stale, "the fixture no longer sets stale");
    assert!(html(&vm).contains(r#"id="stale-flag""#));
}

#[test]
fn render_hides_stale_flag_when_fresh() {
    let vm = fixture_vm();
    assert!(!vm.stale, "the fixture sets stale");
    assert!(!html(&vm).contains(r#"id="stale-flag""#));
}

// The error text must render beside the flag, not instead of it. An
// unreachable branch once dropped it and left the bare word "Stale".
#[test]
fn render_shows_error_text_when_stale() {
    let want = "ical(Personal): GET https://example.com/cal.ics: 401 Unauthorized";
    let got = html(&empty_vm(vec![want.into()], None));
    assert!(got.contains(r#"id="errors""#));
    assert!(got.contains(want), "the error text is missing");
    assert!(got.contains(r#"id="stale-flag""#));
}

#[test]
fn render_shows_setup_hint() {
    let mut vm = fixture_vm();
    vm.setup = Some(SetupHint {
        ap_name: "upnext-1bfd".into(),
        password: "4c1bfd".into(),
        ..SetupHint::default()
    });
    let got = html(&vm);
    for want in ["upnext-1bfd", "4c1bfd", "Set me up"] {
        assert!(got.contains(want), "output is missing {want:?}");
    }
}

#[test]
fn render_omits_setup_hint_when_configured() {
    let got = html(&fixture_vm());
    assert!(!got.contains("Set me up"));
    assert!(!got.contains(r#"class="sh-lead""#));
}

// An empty password (the MAC was unreadable) must not render as a blank
// credential, which reads as a real but invisible password.
#[test]
fn render_setup_hint_shows_unavailable_password_when_empty() {
    let mut vm = fixture_vm();
    vm.setup = Some(SetupHint {
        ap_name: "upnext-setup".into(),
        ..SetupHint::default()
    });
    let got = html(&vm);
    assert!(got.contains("upnext-setup"));
    assert!(got.contains("unavailable"));
}

// During an association attempt the AP is coming down, so the panel reports
// progress instead of sending the user to a network about to vanish.
#[test]
fn render_shows_connecting_instead_of_join_steps() {
    let got = html(&empty_vm(Vec::new(), Some(hint("HomeNet"))));
    assert!(
        got.contains("HomeNet"),
        "the network being joined is not named"
    );
    assert!(!got.contains("Join Wi-Fi"));
    assert!(!got.contains("4c1bfd"));
}

// After the attempt the join steps come back, so a failure can be retried.
#[test]
fn render_restores_join_steps_when_not_connecting() {
    assert!(html(&empty_vm(Vec::new(), Some(hint("")))).contains("Join Wi-Fi"));
}

#[test]
fn render_shows_pairing_code() {
    let mut h = hint("");
    h.pair_code = "ABCD-EFGH".into();
    h.pair_url = "https://www.google.com/device".into();
    let got = html(&empty_vm(Vec::new(), Some(h)));
    assert!(got.contains("ABCD-EFGH"));
    assert!(
        got.contains(">www.google.com/device<"),
        "the scheme is shown"
    );
    assert!(!got.contains("Join Wi-Fi"));
}

#[test]
fn render_matches_golden() {
    let got = html(&fixture_vm());
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/golden.html");
    if std::env::var_os("UPDATE_GOLDEN").is_some_and(|v| v == "1") {
        std::fs::write(path, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(path).expect("run with UPDATE_GOLDEN=1 to create");
    assert!(
        got == want,
        "HTML differs from testdata/golden.html; run with UPDATE_GOLDEN=1 if intended"
    );
}

/// The declarations of the first rule with this selector, at the start of a
/// line (so ".evt-stack {" does not match the end of ".evt, .evt-stack {").
fn rule_body(selector: &str) -> &'static str {
    let open = format!("\n{selector} {{");
    let i = STYLE_CSS
        .find(&open)
        .unwrap_or_else(|| panic!("style.css has no {selector:?} rule"));
    let body = &STYLE_CSS[i + open.len()..];
    &body[..body.find('}').expect("unterminated rule")]
}

fn assert_declares(rules: &[(&str, String, &str)]) {
    let mut failures = Vec::new();
    for (selector, decl, why) in rules {
        if !rule_body(selector).contains(decl.as_str()) {
            failures.push(format!("{selector} does not declare {decl:?}: {why}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// The model computes the agenda's geometry and style.css produces it. Nothing
// makes them agree: with the row's padding missing from the model, the NOW bar
// rendered beside the current card and every test passed. Each check is
// scoped to the rule that owns the value; a bare substring search matches the
// same number in an unrelated rule.
#[test]
fn stylesheet_matches_model_geometry() {
    const ENTRY: &str = ".evt, .gap, .day-sep, .evt-stack";
    assert_declares(&[
        (
            "#agenda-row",
            "position: relative".into(),
            "the entries' inline left is measured from the row",
        ),
        (
            ENTRY,
            "position: absolute".into(),
            "an entry in flow is placed by the renderer, not by the model",
        ),
        (
            ".ad-ribbon",
            format!("height: {RIBBON_HEIGHT_PX}px"),
            "RIBBON_HEIGHT_PX is the top of the card band in card_rects",
        ),
        (
            "#agenda-row",
            format!("height: {AGENDA_HEIGHT_PX}px"),
            "AGENDA_HEIGHT_PX is the card band's height in card_rects",
        ),
        // The inset is on the entries, a top and a stated height.
        (
            ENTRY,
            format!("top: {AGENDA_ROW_PAD_TOP}px"),
            "AGENDA_ROW_PAD_TOP is where the card band starts in card_rects",
        ),
        (
            ENTRY,
            format!(
                "height: {}px",
                AGENDA_HEIGHT_PX - AGENDA_ROW_PAD_TOP - AGENDA_ROW_PAD_BOT
            ),
            "card_rects hit-tests a band of this height",
        ),
        // Else a tap near a row's edge opens the neighbour's sheet.
        (
            ".evt-stack",
            format!("gap: {STACK_ROW_GAP_PX}px"),
            "STACK_ROW_GAP_PX is the row gap card_rects subtracts",
        ),
    ]);

    // The stylesheet must not take horizontal layout back: any of these gives
    // the renderer a say in where a card lands, which the NOW bar and the tap
    // rects cannot follow.
    let mut failures = Vec::new();
    for (selector, decl) in [
        ("#agenda-row", "display: flex"),
        ("#agenda-row", "gap:"),
        ("#agenda-row", "padding"),
        ("#agenda-row", "transform"),
        (".evt", "width:"),
        (".gap", "width:"),
        (".day-sep", "width:"),
        (".day-sep", "margin"),
        (".evt-stack", "width:"),
    ] {
        if rule_body(selector).contains(decl) {
            failures.push(format!(
                "{selector} declares {decl:?}: horizontal layout in the agenda row belongs to the model"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// The dialog's tap rects come from upnext_model's dialog geometry and must
// match what is painted. A drift is a button that looks right and does nothing
// when tapped, found only by hand on the hardware.
#[test]
fn stylesheet_matches_dialog_geometry() {
    assert_declares(&[
        (
            "#dlg",
            format!("left: {}px", dg::SHEET_X),
            "the sheet's left edge",
        ),
        (
            "#dlg",
            format!("width: {}px", dg::SHEET_W),
            "the sheet's width",
        ),
        (
            "#dlg-head",
            format!("left: {}px", dg::PAD_L),
            "the head's left inset",
        ),
        (
            "#dlg-head",
            format!("right: {}px", dg::PAD_R),
            "the close button's right inset",
        ),
        (
            "#dlg-head",
            format!("top: {}px", dg::CLOSE_TOP),
            "the close button's y",
        ),
        (
            ".dlg-close",
            format!("width: {}px", dg::CLOSE_W),
            "the close hit target",
        ),
        (
            ".dlg-close",
            format!("height: {}px", dg::CLOSE_H),
            "the close hit target",
        ),
        (
            "#dlg-actions",
            format!("left: {}px", dg::PAD_L),
            "the button row's x",
        ),
        (
            "#dlg-actions",
            format!("top: {}px", dg::BUTTON_TOP),
            "the buttons' y",
        ),
        (
            "#dlg-actions",
            format!("gap: {}px", dg::BUTTON_GAP),
            "the step between buttons",
        ),
        (
            ".dlg-btn",
            format!("width: {}px", dg::BUTTON_W),
            "the action hit targets",
        ),
        (
            ".dlg-btn",
            format!("height: {}px", dg::BUTTON_H),
            "the action hit targets",
        ),
    ]);
}

/// `css` without `/* ... */` comments. A rule's comment can quote the very
/// declaration it warns about, and the check then passes with the fix gone.
fn strip_css_comments(css: &str) -> String {
    let mut out = String::new();
    let mut rest = css;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        match rest[i..].find("*/") {
            Some(j) => rest = &rest[i + j + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

// A stacked row is an .evt and would inherit its 196px width; in a current
// slot floored to AGENDA_MIN_CUR_W it spilled under the next card, which read
// as a conflict (seen on hardware 2026-09-14). Checked in the CSS: the row's
// fill is too close to the band for a pixel probe.
#[test]
fn stacked_row_fits_narrow_slot() {
    const SEL: &str = ".evt-stack .evt.stacked {";
    let i = STYLE_CSS
        .find(SEL)
        .expect("no .evt-stack .evt.stacked rule");
    let rule = &STYLE_CSS[i..i + STYLE_CSS[i..].find('}').unwrap()];
    assert!(
        strip_css_comments(rule).contains("width:"),
        ".evt-stack .evt.stacked sets no width, so it overflows a slot of {AGENDA_MIN_CUR_W}px:\n{rule}"
    );

    // And the narrow slot is reachable from the model.
    let now = utc(2026, 9, 14, 13, 2);
    let evs = [
        ev(
            "Nathan / Scott Weekly 1:1",
            "#4f9cff",
            utc(2026, 9, 14, 13, 0),
            utc(2026, 9, 14, 13, 25),
        ),
        ev(
            "Nathan/Stella 1:1",
            "#ff7a59",
            utc(2026, 9, 14, 13, 30),
            utc(2026, 9, 14, 14, 0),
        ),
    ];
    let vm = build(&now, &evs, None, Vec::new(), None);
    let stack = vm
        .agenda
        .cards
        .iter()
        .find(|c| c.is_stack())
        .expect("no current stack built");
    assert!(
        stack.width_px < CARD_WIDTH_PX,
        "the slot is {}px; the narrow case is unreachable",
        stack.width_px
    );
}

#[test]
fn font_loader_serves_the_stylesheet_fonts() {
    let loader = font_loader();
    for name in [
        "Roboto.ttf",
        "Roboto-Medium.ttf",
        "Roboto-Bold.ttf",
        "Roboto-Black.ttf",
    ] {
        assert!(
            STYLE_CSS.contains(&format!("url('fonts/{name}')")),
            "{name}"
        );
        let r = loader.load(&format!("fonts/{name}")).unwrap();
        assert_eq!(r.content_type, "font/ttf");
        assert!(!r.data.is_empty());
    }
    assert!(loader.load("fonts/Missing.ttf").unwrap_err().is_not_found());
}
