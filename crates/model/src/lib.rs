//! Turns fetched calendar and weather data into the panel's positioned view
//! model. Everything here is pure: the time is always a parameter.

mod agenda;
mod dialog;
mod format;
mod hit;
mod nowblock;
mod timeline;

pub use agenda::*;
pub use dialog::{
    ActionId, ActionStyle, DeviceInfo, Dialog, DialogAction, DialogRow, Rect, conflict_dialog,
    device_dialog, event_dialog, geometry as dialog_geometry,
};
pub use hit::{CardRect, CardTarget};
pub use nowblock::{NextLead, NextPreview, NowBlock, NowMode, Quote, build_now_block};
pub use timeline::{Block, DEFAULT_WINDOW, Window, WindowOpts, blocks, compute_window};

use jiff::{Timestamp, Zoned};
use upnext_calendar::Event;
use upnext_config::Config;
use upnext_weather::{Conditions, DayPoint, HourPoint, Weather};

use crate::format::{format_clock, format_short_date, until_text};

// Layout of the 1920x480 panel: a fixed-width "now block" on the left, the
// timeline in the rest.
pub const PANEL_WIDTH: u32 = 1920;
pub const PANEL_HEIGHT: u32 = 480;
pub const NOW_BLOCK_W: u32 = 380;
pub const TRACK_WIDTH: u32 = PANEL_WIDTH - NOW_BLOCK_W;

/// Shown while the board is not associated with a network: a fresh board,
/// but also wrong credentials, a router that went away, or a move out of
/// range. It carries the setup AP's name and the admin password, so a first
/// run needs no documentation. Anyone who can see the panel learns the
/// password; that is accepted for a home display.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetupHint {
    pub ap_name: String,
    pub password: String,
    /// The portal address to type, because a captive-portal sheet cannot be
    /// relied on: a device may probe an endpoint we do not answer, have the
    /// check off, or be a laptop that never shows one.
    pub url: String,
    /// The network an association attempt in progress is joining, or empty.
    /// While set the panel reports progress instead of instructions:
    /// association tears down the AP the user's browser is on, so the panel
    /// is the only surface left.
    pub connecting: String,
    /// The Google device-flow code to type, or empty. The flow lasts as long
    /// as it takes someone to sign in on a phone, so the browser that started
    /// it was answered minutes ago; the panel is where the code must appear.
    pub pair_code: String,
    /// Where to type [`pair_code`](Self::pair_code).
    pub pair_url: String,
}

impl SetupHint {
    /// Whether a Google device-flow code is waiting to be entered.
    pub fn pairing(&self) -> bool {
        !self.pair_code.is_empty()
    }

    /// [`pair_url`](Self::pair_url) without its scheme, for display. The
    /// model keeps the URL as it came; only its display is trimmed.
    pub fn pair_host(&self) -> &str {
        let u = &self.pair_url;
        let u = u.strip_prefix("https://").unwrap_or(u);
        u.strip_prefix("http://").unwrap_or(u)
    }
}

/// Everything the template needs. Every value that depends on the time is
/// resolved in [`build`]; nothing here reads the clock.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewModel {
    /// The instant of the frame, in the panel's zone: the weather axis formats
    /// its hour labels from it, and in UTC it read "3 PM" under the NOW bar
    /// at 09:56 CST.
    pub now: Zoned,
    pub clock_time: String,
    pub clock_date: String,

    pub current: Option<Conditions>,
    pub forecast: Vec<DayPoint>,
    pub hourly: Vec<HourPoint>,

    /// The in-progress event, or else the next one.
    pub next_event: Option<Event>,
    /// "now", "20m", "1h05m"; empty when there is no next event.
    pub until_next: String,

    /// The card row and its scroll.
    pub agenda: CardRow,
    /// The left panel's headline.
    pub now_block: NowBlock,

    /// The weather chart's time axis. The agenda has no time scale.
    pub window: Window,
    /// The all-day events that cover today, for the ribbon.
    pub all_day: Vec<Event>,

    /// Something failed in this refresh cycle, so some of what is shown may
    /// be last-good data. A calendar timeout with working weather sets it
    /// too: show the indicator on this, not on whether a section is empty.
    pub stale: bool,
    pub errors: Vec<String>,

    /// No fetch has completed yet, so an empty agenda means "not known", not
    /// "nothing scheduled". Without it the first frames after boot said "No
    /// more events today" with authority. The caller sets it: [`build`] cannot
    /// tell no-events-yet from no-events.
    pub loading: bool,

    /// Set only while the board is not associated. The caller computes it, so
    /// the model does not depend on the wifi or portal code.
    pub setup: Option<SetupHint>,

    /// The open sheet. Set by the touch layer, not by [`build`]: it says what
    /// the user is looking at, not what the calendar holds.
    pub dialog: Option<Dialog>,
}

/// Builds the view model.
///
/// No weather and no events still give a clock, so a boot with no network
/// renders. `setup` is `None` once the board is on a network; see
/// [`SetupHint`]. `events` may be the concatenation of several feeds, in any
/// order.
pub fn build(
    now: Timestamp,
    c: &Config,
    events: &[Event],
    weather: Option<&Weather>,
    errors: Vec<String>,
    setup: Option<SetupHint>,
) -> ViewModel {
    let tz = c.time_zone();
    let local = now.to_zoned(tz.clone());
    let clock24 = c.units.clock_24h;

    // Each feed is sorted, but a concatenation of sorted feeds is not.
    let mut sorted = events.to_vec();
    sorted.sort_by(|a, b| a.start.cmp(&b.start));

    // Every timed event is converted to the panel's zone here, once. A feed
    // states times in any zone (a DTSTART ending in Z is UTC), and a label
    // formatted from an unconverted value printed UTC beside a local clock,
    // while comparisons, which use instants, were right: the layout was
    // correct and only the labels were wrong. Event::key formats in UTC, so
    // mutes still match. All-day events are left alone: they are midnights in
    // the configured zone already, and a shift would move them to another
    // date.
    for e in sorted.iter_mut().filter(|e| !e.all_day) {
        e.start = e.start.with_time_zone(tz.clone());
        e.end = e.end.with_time_zone(tz.clone());
    }

    // Mutes are dropped before the timed/all-day split, so a mute removes the
    // event from every surface at once: the row, the ribbon and the headline.
    // Later, the card was hidden while the left panel still counted down.
    if !c.muted.is_empty() {
        sorted.retain(|e| !c.is_muted(&e.key()));
    }

    // The ribbon has no date labels, so it shows only events that cover
    // today: one next Friday read as today's. End is exclusive. In the
    // panel's zone, "starts before tomorrow" is "starts on or before today".
    let today = local.date();
    let today_start = today.to_datetime(jiff::civil::Time::midnight());

    // `timed` keeps cancelled events, for the row to strike through.
    // `active` does not; every schedule question (NEXT, FREE FOR, the
    // countdown) is asked of it.
    let mut timed = Vec::new();
    let mut active = Vec::new();
    let mut all_day = Vec::new();
    for e in sorted {
        if e.all_day {
            // The ribbon has no struck-through form; a cancelled all-day
            // entry is not shown.
            let covers_today = e.start.with_time_zone(tz.clone()).date() <= today
                && e.end.with_time_zone(tz.clone()).datetime() > today_start;
            if !e.cancelled && covers_today {
                all_day.push(e);
            }
            continue;
        }
        if e.is_active() {
            active.push(e.clone());
        }
        timed.push(e);
    }

    // An in-progress event wins over the next to start.
    let next_event = active.iter().find(|e| e.end > local).cloned();
    let until_next = next_event
        .as_ref()
        .map(|e| until_text(&local, &e.start))
        .unwrap_or_default();

    ViewModel {
        clock_time: format_clock(&local, clock24),
        clock_date: format_short_date(&local),
        current: weather.map(|w| w.current.clone()),
        forecast: weather.map(|w| w.daily.clone()).unwrap_or_default(),
        hourly: weather.map(|w| w.hourly.clone()).unwrap_or_default(),
        next_event,
        until_next,
        // Local, not UTC: day headings and the same-day guard on FREE FOR ask
        // about the wall clock. With UTC the day rolled over at 7pm here.
        agenda: build_agenda(&timed, &local, clock24),
        now_block: build_now_block(&active, &local, clock24),
        // The chart keeps its own window: it spans hours.
        window: compute_window(&active, &local, f64::from(TRACK_WIDTH), &DEFAULT_WINDOW),
        all_day,
        // From errors, not from which sections are empty: see the field.
        stale: !errors.is_empty(),
        errors,
        loading: false,
        setup,
        dialog: None,
        now: local,
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use jiff::tz::TimeZone;
    use jiff::{SignedDuration, Zoned, civil};
    use upnext_calendar::{Event, Rsvp};

    pub fn zoned(y: i16, mo: i8, d: i8, h: i8, mi: i8, tz: &str) -> Zoned {
        civil::date(y, mo, d)
            .at(h, mi, 0, 0)
            .to_zoned(TimeZone::get(tz).unwrap())
            .unwrap()
    }

    pub fn utc(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> Zoned {
        zoned(y, mo, d, h, mi, "UTC")
    }

    /// `t` plus `m` minutes.
    pub fn mins(t: &Zoned, m: i64) -> Zoned {
        t.checked_add(SignedDuration::from_mins(m)).unwrap()
    }

    pub fn ev(title: &str, start: Zoned, end: Zoned) -> Event {
        Event {
            calendar: String::new(),
            color: "#4a90d9".into(),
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
}

#[cfg(test)]
mod tests;
