//! Tests of [`build`]: the whole view model.

use jiff::Zoned;
use upnext_calendar::{Event, Rsvp};
use upnext_config::{Config, MutedEvent};
use upnext_weather::{Conditions, DayPoint, HourPoint, Weather};

use super::*;
use crate::testutil::{ev, mins, utc, zoned};

fn config(tz: &str) -> Config {
    let mut c = Config::default();
    c.location.timezone = tz.to_owned();
    c
}

fn run(now: &Zoned, c: &Config, evs: &[Event]) -> ViewModel {
    build(now.timestamp(), c, evs, None, Vec::new(), None)
}

fn conditions(now: &Zoned, temp: f64) -> Conditions {
    Conditions {
        time: now.clone(),
        temp,
        code: 1,
        is_day: true,
    }
}

fn muted(e: &Event) -> MutedEvent {
    MutedEvent {
        key: e.key(),
        title: e.title.clone(),
        start: None,
        end: None,
        muted_at: None,
    }
}

fn nine() -> Zoned {
    utc(2026, 8, 25, 9, 0)
}

/// The text of a row, entry by entry, so a test states the layout in one
/// line.
pub(crate) fn row_shape(row: &CardRow) -> String {
    row.cards
        .iter()
        .map(|c| match &c.kind {
            CardKind::Gap(GapLabel::Overnight) => "overnight".to_owned(),
            CardKind::Gap(GapLabel::Elapsed) => "free".to_owned(),
            CardKind::Gap(GapLabel::Free(t)) => format!("free{t}"),
            CardKind::DaySep(t) => format!("[{t}]"),
            CardKind::Stack(_) => "stack".to_owned(),
            CardKind::Event(e) if e.event.cancelled => format!("x{}", e.event.title),
            CardKind::Event(e) => e.event.title.clone(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn formats_clock() {
    let now = utc(2026, 8, 25, 14, 5);
    let vm = run(&now, &config("UTC"), &[]);
    // 12-hour carries the meridiem: a bare "2:05" is ambiguous on a wall.
    assert_eq!(vm.clock_time, "2:05 PM");
    assert_eq!(vm.clock_date, "Tue, Aug 25");

    let mut c = config("UTC");
    c.units.clock_24h = true;
    assert_eq!(run(&now, &c, &[]).clock_time, "14:05");
}

#[test]
fn survives_no_weather_and_no_events() {
    let vm = build(
        nine().timestamp(),
        &config("UTC"),
        &[],
        None,
        vec!["weather: timeout".into()],
        None,
    );
    assert!(vm.current.is_none());
    assert!(vm.next_event.is_none());
    assert_eq!(vm.errors.len(), 1);
    assert!(
        !vm.clock_time.is_empty(),
        "the clock renders when every fetch failed"
    );
    assert!(vm.hourly.is_empty());
}

#[test]
fn picks_next_event() {
    let now = nine();
    let evs = [
        ev("past", mins(&now, -120), mins(&now, -90)),
        ev("next", mins(&now, 20), mins(&now, 50)),
        ev("later", mins(&now, 180), mins(&now, 240)),
    ];
    let vm = run(&now, &config("UTC"), &evs);
    assert_eq!(vm.next_event.map(|e| e.title).as_deref(), Some("next"));
    assert_eq!(vm.until_next, "20m");
}

#[test]
fn treats_in_progress_event_as_next() {
    let now = nine();
    let vm = run(
        &now,
        &config("UTC"),
        &[ev("running", mins(&now, -10), mins(&now, 20))],
    );
    assert_eq!(vm.next_event.map(|e| e.title).as_deref(), Some("running"));
    assert_eq!(vm.until_next, "now");
}

#[test]
fn until_next_reads_now_in_final_minute() {
    let now = nine();
    let start = now.saturating_add(jiff::SignedDuration::from_secs(30));
    let vm = run(&now, &config("UTC"), &[ev("soon", start, mins(&now, 30))]);
    assert_eq!(vm.until_next, "now");
}

#[test]
fn separates_all_day_events() {
    let now = nine();
    let mut holiday = ev("holiday", utc(2026, 8, 25, 0, 0), mins(&now, 24 * 60));
    holiday.all_day = true;
    let evs = [holiday, ev("timed", mins(&now, 60), mins(&now, 120))];
    let vm = run(&now, &config("UTC"), &evs);
    let titles: Vec<_> = vm.all_day.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["holiday"]);
    for c in &vm.agenda.cards {
        if let CardKind::Event(e) = &c.kind {
            assert!(!e.event.all_day, "all-day event leaked into the card row");
        }
    }
}

#[test]
fn places_now_bar() {
    let now = nine();
    let vm = run(
        &now,
        &config("UTC"),
        &[ev("e", mins(&now, 60), mins(&now, 120))],
    );
    // The only event is ahead and is the day's first entry: flush left, with
    // the bar at its left edge.
    assert_eq!(vm.agenda.now_bar_x_px, CARD_PAD_PX);
    assert!(vm.agenda.offset_px <= 0.0);
}

#[test]
fn populates_weather() {
    let now = nine();
    let w = Weather {
        current: conditions(&now, 72.0),
        daily: vec![
            DayPoint {
                date: now.date(),
                hi: 88.0,
                lo: 64.0,
                precip_prob: 0,
                code: 1,
            },
            DayPoint {
                date: now.date().tomorrow().unwrap(),
                hi: 90.0,
                lo: 66.0,
                precip_prob: 0,
                code: 1,
            },
        ],
        hourly: vec![
            HourPoint {
                time: now.clone(),
                temp: 72.0,
                precip_prob: 10,
                code: 1,
            },
            HourPoint {
                time: mins(&now, 60),
                temp: 74.0,
                precip_prob: 20,
                code: 1,
            },
        ],
    };
    let vm = build(
        now.timestamp(),
        &config("UTC"),
        &[],
        Some(&w),
        Vec::new(),
        None,
    );
    assert_eq!(vm.current.map(|c| c.temp), Some(72.0));
    assert_eq!(vm.forecast.len(), 2);
    assert_eq!(vm.hourly.len(), 2);
    assert_eq!(vm.hourly[1].temp, 74.0);
}

/// Stale comes from the errors, whichever source failed.
#[test]
fn stale_follows_errors() {
    let now = nine();
    let w = Weather {
        current: conditions(&now, 72.0),
        hourly: Vec::new(),
        daily: Vec::new(),
    };
    let evs = [ev("e", mins(&now, 60), mins(&now, 120))];
    let c = config("UTC");
    let ts = now.timestamp();
    let cal_err = build(
        ts,
        &c,
        &[],
        Some(&w),
        vec!["calendar: timeout".into()],
        None,
    );
    assert!(cal_err.stale, "calendar failed while weather worked");
    let wx_err = build(ts, &c, &evs, None, vec!["weather: timeout".into()], None);
    assert!(wx_err.stale, "weather failed while calendar worked");
    assert!(!build(ts, &c, &evs, Some(&w), Vec::new(), None).stale);
}

#[test]
fn passes_setup_hint_through() {
    let now = utc(2026, 8, 26, 9, 0);
    let hint = SetupHint {
        ap_name: "upnext-1bfd".into(),
        password: "4c1bfd".into(),
        ..SetupHint::default()
    };
    let vm = build(
        now.timestamp(),
        &config("UTC"),
        &[],
        None,
        Vec::new(),
        Some(hint.clone()),
    );
    assert_eq!(vm.setup, Some(hint));
    assert!(run(&now, &config("UTC"), &[]).setup.is_none());
}

#[test]
fn setup_hint_pair_host() {
    let mut h = SetupHint::default();
    assert!(!h.pairing());
    assert_eq!(h.pair_host(), "");
    h.pair_code = "ABCD-EFGH".into();
    h.pair_url = "https://www.google.com/device".into();
    assert!(h.pairing());
    assert_eq!(h.pair_host(), "www.google.com/device");
}

// The tests below run in a zone that is not UTC. With every test at UTC, a
// bug put every event time five hours off on the panel while the suite
// stayed green.

/// A feed states times in UTC; the panel shows its own wall clock.
#[test]
fn states_event_times_in_configured_zone() {
    // 16:26 UTC is 11:26 CDT: an event at 16:07Z read "4:07 PM" beside a
    // clock reading 11:26 AM.
    let now = utc(2026, 8, 31, 16, 26);
    let evs = [ev(
        "Design Review",
        utc(2026, 8, 31, 16, 7),
        utc(2026, 8, 31, 16, 57),
    )];
    let vm = run(&now, &config("America/Chicago"), &evs);

    let CardKind::Stack(stack) = &vm.agenda.cards[0].kind else {
        panic!(
            "first card is not the current slot: {:?}",
            vm.agenda.cards[0]
        );
    };
    let row = stack.rows[0].event().expect("an event row");
    assert_eq!(row.start_text, "11:07 AM");
    assert_eq!(vm.clock_time, "11:26 AM");
}

/// Day headings and the same-day guard on FREE FOR ask about the wall clock.
/// Late evening breaks: 8pm CDT is already tomorrow in UTC.
#[test]
fn labels_day_boundary_in_configured_zone() {
    // 01:30 UTC Sep 1 is 20:30 CDT Aug 31.
    let now = utc(2026, 9, 1, 1, 30);
    let evs = [ev(
        "Late Sync",
        utc(2026, 9, 1, 2, 0),
        utc(2026, 9, 1, 2, 30),
    )];
    let vm = run(&now, &config("America/Chicago"), &evs);

    assert!(
        matches!(vm.now_block.mode, NowMode::Free { .. }),
        "{:?}",
        vm.now_block
    );
    assert_eq!(
        vm.now_block.next.map(|n| n.at).as_deref(),
        Some("at 9:00 PM")
    );
    assert!(
        !vm.agenda.cards.iter().any(Card::is_day_sep),
        "day heading inside one local day: {}",
        row_shape(&vm.agenda)
    );
}

/// The zone conversion must not change Event::key, or a zone edit would
/// orphan every saved mute.
#[test]
fn keeps_mutes_stable_across_zone_conversion() {
    let now = utc(2026, 8, 31, 16, 26);
    let mut e = ev(
        "Design Review",
        utc(2026, 8, 31, 16, 7),
        utc(2026, 8, 31, 16, 57),
    );
    e.uid = "evt-1".into();
    let mut c = config("America/Chicago");
    c.muted = vec![muted(&e)];
    let vm = run(&now, &c, &[e]);
    for card in &vm.agenda.cards {
        assert!(
            !matches!(card.kind, CardKind::Event(_) | CardKind::Stack(_)),
            "muted event still rendered: {card:?}"
        );
    }
}

/// The ribbon has no date labels: an all-day event on another day must not
/// show there.
#[test]
fn shows_only_todays_all_day_events() {
    // 9pm Friday local is already Saturday in UTC.
    let now = utc(2026, 10, 3, 2, 0);
    let day = |d| zoned(2026, 10, d, 0, 0, "America/Chicago");
    let all_day = |title: &str, s, e| {
        let mut x = ev(title, day(s), day(e));
        x.all_day = true;
        x
    };
    let evs = [
        all_day("yesterday", 1, 2),
        all_day("today", 2, 3),
        all_day("spans today", 1, 4),
        all_day("tomorrow", 3, 4),
        all_day("next friday", 9, 10),
    ];
    let vm = run(&now, &config("America/Chicago"), &evs);
    let titles: Vec<_> = vm.all_day.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["spans today", "today"]);
}

/// An all-day event is a date, not an instant: a zone shift would move it.
#[test]
fn keeps_all_day_events_on_their_date() {
    let now = utc(2026, 8, 31, 16, 26);
    let start = zoned(2026, 8, 31, 0, 0, "America/Chicago");
    let mut e = ev("Company Holiday", start.clone(), mins(&start, 24 * 60));
    e.all_day = true;
    let vm = run(&now, &config("America/Chicago"), &[e]);
    assert_eq!(vm.all_day.len(), 1);
    assert_eq!(vm.all_day[0].start.date(), jiff::civil::date(2026, 8, 31));
}

/// vm.now is the same instant, in the panel's zone: the weather axis formats
/// its hour labels from it.
#[test]
fn now_is_in_the_panel_zone() {
    let now = utc(2026, 11, 12, 15, 56);
    let vm = run(&now, &config("America/Chicago"), &[]);
    assert_eq!(vm.now.timestamp(), now.timestamp());
    assert_eq!(vm.now.strftime("%H:%M").to_string(), "09:56");
}

/// Muting removes the event from every surface at once: a hidden card with
/// the headline still counting down to it would read as a bug.
#[test]
fn drops_muted_events_everywhere() {
    let now = nine();
    let mut evs = crate::hit::tests::hit_events(&now);
    let mut holiday = ev(
        "Company Holiday",
        utc(2026, 8, 25, 0, 0),
        mins(&now, 24 * 60),
    );
    holiday.uid = "c".into();
    holiday.all_day = true;
    evs.push(holiday);

    let mut c = config("UTC");
    let full = run(&now, &c, &evs);
    assert!(!full.agenda.card_rects().is_empty());
    assert_eq!(full.all_day.len(), 1);

    // Mute the event the headline points at, and the all-day one.
    for e in [&evs[0], &evs[2]] {
        c.mute(muted(e));
    }
    let got = run(&now, &c, &evs);
    for cr in got.agenda.card_rects() {
        if let CardTarget::Event(e) = cr.target {
            assert_ne!(e.title, "Standup", "muted event still has a card");
        }
    }
    assert!(got.all_day.is_empty());
    assert_ne!(
        got.next_event.map(|e| e.title).as_deref(),
        Some("Standup"),
        "muted event is still NEXT"
    );
}

/// The 2026-11-30 case. The cancelled 13:00 is on the row, but the free time
/// after Greg is measured as if it were not there, and the headline counts
/// down to Stella.
#[test]
fn cancelled_event_is_shown_but_not_counted() {
    let at = |h, m| utc(2026, 11, 30, h, m);
    let mut scott = ev("Scott", at(13, 0), at(13, 25));
    scott.cancelled = true;
    scott.status = Rsvp::Accepted;
    let evs = [
        ev("Greg", at(12, 30), at(13, 0)),
        scott,
        ev("Stella", at(13, 30), at(14, 0)),
    ];
    let c = config("UTC");

    let vm = run(&at(12, 45), &c, &evs);
    assert_eq!(row_shape(&vm.agenda), "stack xScott free30m Stella");
    assert_eq!(vm.next_event.map(|e| e.title).as_deref(), Some("Greg"));
    assert_eq!(
        vm.now_block.next.map(|n| n.title).as_deref(),
        Some("Stella"),
        "the headline previews the cancelled meeting"
    );

    // Once Greg ends, the time to Stella is free, not "Scott in 0m".
    let vm = run(&at(13, 5), &c, &evs);
    assert!(matches!(vm.now_block.mode, NowMode::Free { .. }));
    assert_eq!(vm.next_event.map(|e| e.title).as_deref(), Some("Stella"));
    // The cancelled card started before now: left of the bar, not in the
    // free time to come.
    assert_eq!(row_shape(&vm.agenda), "Greg xScott free25m Stella");
}
