//! The panel's one modal surface.

use upnext_calendar::{Event, Rsvp};

use crate::format::{format_clock, format_short_date, human_duration};

/// A full-height sheet anchored to the agenda's left edge, raised by a tap
/// and dismissed by its close control.
///
/// It knows nothing about events: an eyebrow, a title, labelled rows and
/// actions. A new sheet is a new constructor like [`event_dialog`], not a
/// change to the shell or its stylesheet. There is at most one; with one
/// touch point and no keyboard, a second layer is a way to get stuck.
#[derive(Debug, Clone, PartialEq)]
pub struct Dialog {
    /// The small uppercase kicker above the title ("EVENT").
    pub eyebrow: String,
    /// The headline. Long titles wrap to two lines, then clip.
    pub title: String,
    /// Tints the rail and eyebrow. The tapped card's own colour makes the
    /// sheet read as that card expanding. Empty means the panel's blue.
    pub accent_color: String,
    /// The labelled detail lines, in display order.
    pub rows: Vec<DialogRow>,
    /// Prose under the rows (an event description), clipped: the panel has
    /// no scroll.
    pub body: String,
    /// The buttons along the bottom edge.
    pub actions: Vec<DialogAction>,
    /// The close control at the top right.
    pub dismiss_action: DialogAction,
}

/// One labelled line of detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogRow {
    pub label: String,
    pub value: String,
    /// Set the value in the data face: times, durations, things scanned in a
    /// column.
    pub mono: bool,
}

impl DialogRow {
    fn new(label: impl Into<String>, value: impl Into<String>, mono: bool) -> DialogRow {
        DialogRow {
            label: label.into(),
            value: value.into(),
            mono,
        }
    }
}

/// What a control does. The touch layer dispatches on it; the model never
/// performs an action itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionId {
    Close,
    Mute,
}

impl ActionId {
    pub fn as_str(self) -> &'static str {
        match self {
            ActionId::Close => "close",
            ActionId::Mute => "mute",
        }
    }
}

/// A control's visual treatment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionStyle {
    /// The quiet default button.
    Default,
    /// The one action the sheet exists to offer.
    Primary,
    /// The dismiss affordance.
    Close,
}

impl ActionStyle {
    /// The CSS class; empty for the default.
    pub fn class(self) -> &'static str {
        match self {
            ActionStyle::Default => "",
            ActionStyle::Primary => "primary",
            ActionStyle::Close => "close",
        }
    }
}

/// A tappable control.
#[derive(Debug, Clone, PartialEq)]
pub struct DialogAction {
    pub id: ActionId,
    pub label: String,
    pub style: ActionStyle,
}

/// Where the sheet's controls are on the panel, for the touch layer. These
/// mirror `#dlg`, `#dlg-head`, `.dlg-close`, `#dlg-actions` and `.dlg-btn`
/// in the view's stylesheet, and a view test pins them to it: a tap that
/// misses a button looks like a dead panel.
pub mod geometry {
    pub const SHEET_X: f64 = 380.0;
    pub const SHEET_W: f64 = 1540.0;
    /// `#dlg-head` and `#dlg-actions` left inset.
    pub const PAD_L: f64 = 44.0;
    /// `#dlg-head` right inset.
    pub const PAD_R: f64 = 40.0;
    pub const CLOSE_W: f64 = 150.0;
    pub const CLOSE_H: f64 = 60.0;
    /// `#dlg-head` top.
    pub const CLOSE_TOP: f64 = 20.0;
    pub const BUTTON_W: f64 = 300.0;
    pub const BUTTON_H: f64 = 64.0;
    /// `#dlg-actions` top.
    pub const BUTTON_TOP: f64 = 394.0;
    /// `#dlg-actions` gap.
    pub const BUTTON_GAP: f64 = 16.0;
}

impl Dialog {
    /// The close control's rectangle on the panel.
    pub fn close_rect(&self) -> Rect {
        use geometry::*;
        Rect {
            x: SHEET_X + SHEET_W - PAD_R - CLOSE_W,
            y: CLOSE_TOP,
            w: CLOSE_W,
            h: CLOSE_H,
        }
    }

    /// The action buttons with their rectangles on the panel, left to right.
    pub fn action_rects(&self) -> impl Iterator<Item = (&DialogAction, Rect)> {
        use geometry::*;
        self.actions.iter().zip(0u32..).map(|(a, i)| {
            let rect = Rect {
                x: SHEET_X + PAD_L + f64::from(i) * (BUTTON_W + BUTTON_GAP),
                y: BUTTON_TOP,
                w: BUTTON_W,
                h: BUTTON_H,
            };
            (a, rect)
        })
    }
}

impl DialogAction {
    fn new(id: ActionId, label: &str, style: ActionStyle) -> DialogAction {
        DialogAction {
            id,
            label: label.to_owned(),
            style,
        }
    }

    fn close() -> DialogAction {
        DialogAction::new(ActionId::Close, "Close", ActionStyle::Close)
    }
}

/// A rectangle in panel coordinates (origin top-left, landscape 1920x480).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    /// Whether the point is inside: left and top edges in, right and bottom
    /// out.
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

fn sheet(eyebrow: &str, title: String) -> Dialog {
    Dialog {
        eyebrow: eyebrow.to_owned(),
        title,
        accent_color: String::new(),
        rows: Vec::new(),
        body: String::new(),
        actions: Vec::new(),
        dismiss_action: DialogAction::close(),
    }
}

/// The detail sheet for a tapped event.
///
/// It shows what a 196px card with a two-line title cannot: the whole title,
/// the calendar, the location, the RSVP and the description. Empty fields
/// are left out, so a short sheet looks deliberate rather than like a form
/// with gaps.
pub fn event_dialog(e: &Event, clock24: bool, muted: bool) -> Dialog {
    let mut d = sheet("Event", e.title.clone());
    d.accent_color = e.color.clone();

    d.rows
        .push(DialogRow::new("When", event_when(e, clock24), true));
    if !e.all_day {
        d.rows.push(DialogRow::new(
            "Duration",
            human_duration(e.end.duration_since(&e.start)),
            true,
        ));
    }
    if !e.location.is_empty() {
        d.rows
            .push(DialogRow::new("Where", e.location.clone(), false));
    }
    if !e.calendar.is_empty() {
        d.rows
            .push(DialogRow::new("Calendar", e.calendar.clone(), false));
    }
    if e.cancelled {
        d.rows.push(DialogRow::new("Status", "Cancelled", false));
    }
    if let Some(s) = rsvp_label(e.status) {
        d.rows.push(DialogRow::new("RSVP", s, false));
    }
    d.body = e.description.clone();

    // Named for what the tap will do, not for the present state. A muted
    // event is reachable here only from the settings page, but the sheet
    // still offers the way back.
    let label = if muted {
        "Show on panel"
    } else {
        "Hide from panel"
    };
    d.actions.push(DialogAction::new(
        ActionId::Mute,
        label,
        ActionStyle::Primary,
    ));
    d
}

/// Lists the events that a capped stack's summary row stands for, which
/// would otherwise be visible but unreadable.
///
/// No mute action: a mute needs one target. No drill-down into one event
/// either: a tap costs a full render on this hardware.
pub fn conflict_dialog(evs: &[Event], clock24: bool) -> Dialog {
    let mut d = sheet("Conflict", format!("{} overlapping events", evs.len()));
    // The colour of the row it opened from, as in the event sheet.
    if let Some(first) = evs.first() {
        d.accent_color = first.color.clone();
    }
    d.rows = evs
        .iter()
        .map(|e| DialogRow::new(format_clock(&e.start, clock24), e.title.clone(), false))
        .collect();
    d
}

/// The time range, as the panel states times elsewhere: no clock for an
/// all-day event, and the day once for an event that ends on its start day.
fn event_when(e: &Event, clock24: bool) -> String {
    let day = format_short_date(&e.start);
    if e.all_day {
        return format!("{day} · All day");
    }
    let start = format_clock(&e.start, clock24);
    let end = format_clock(&e.end, clock24);
    if e.end.date() != e.start.date() {
        return format!("{day} {start} → {} {end}", format_short_date(&e.end));
    }
    format!("{day} · {start} – {end}")
}

/// The RSVP in words. `None` when the owner is not an attendee (their own
/// event, a personal calendar): not worth a row.
fn rsvp_label(status: Rsvp) -> Option<&'static str> {
    match status {
        Rsvp::Accepted => Some("Going"),
        Rsvp::Declined => Some("Not going"),
        Rsvp::Tentative => Some("Maybe"),
        Rsvp::NeedsAction => Some("No reply yet"),
        Rsvp::None => None,
    }
}

/// What the device sheet reports. The caller gathers it: the model does not
/// run `wpa_cli` or read sysfs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub ip: String,
    pub ssid: String,
    pub hostname: String,
    /// The settings page's admin password. Empty when the board cannot derive
    /// one (an unreadable MAC).
    pub password: String,
    /// The password was changed on the settings page, so `password` is the
    /// default that no longer works.
    pub password_is_custom: bool,
}

/// The sheet raised by a tap on the panel's top-left corner: how to reach
/// this board, for someone in front of it.
///
/// Neither fact is available otherwise. The IP comes from DHCP and the board
/// runs no mDNS. The password shows on the panel only while the board is not
/// associated, which is when it is least useful.
pub fn device_dialog(info: &DeviceInfo) -> Dialog {
    let mut d = sheet("Device", "Connect to this panel".to_owned());

    // Address first: it changes, and it is the reason to raise the sheet.
    let ip = if info.ip.is_empty() {
        "Not connected"
    } else {
        &info.ip
    };
    d.rows.push(DialogRow::new("Address", ip, true));
    if !info.ssid.is_empty() {
        d.rows
            .push(DialogRow::new("Network", info.ssid.clone(), false));
    }
    if !info.hostname.is_empty() {
        d.rows
            .push(DialogRow::new("Hostname", info.hostname.clone(), true));
    }

    let password = if info.password.is_empty() {
        // A MAC that did not parse; no credential is minted from garbage.
        DialogRow::new("Password", "Unavailable", false)
    } else if info.password_is_custom {
        // The stored password is a hash. Printing the old default would send
        // someone to type it, fail, and think the panel is broken.
        DialogRow::new("Password", "Changed in settings", false)
    } else {
        DialogRow::new("Password", info.password.clone(), true)
    };
    d.rows.push(password);

    // No actions: there is nothing to do here but read and close.
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ev, utc};

    /// Tapping a cancelled card says so.
    #[test]
    fn marks_cancelled() {
        let mut e = ev("Gone", utc(2026, 11, 30, 14, 0), utc(2026, 11, 30, 15, 0));
        e.cancelled = true;
        e.status = Rsvp::Accepted;
        let d = event_dialog(&e, false, false);
        assert!(
            d.rows
                .iter()
                .any(|r| r.label == "Status" && r.value == "Cancelled"),
            "{:?}",
            d.rows
        );
        assert!(
            d.rows
                .iter()
                .any(|r| r.label == "RSVP" && r.value == "Going")
        );
    }

    #[test]
    fn event_rows_and_action() {
        let mut e = ev("Sync", utc(2026, 8, 25, 10, 30), utc(2026, 8, 25, 11, 0));
        e.location = "Room 4".into();
        let d = event_dialog(&e, false, true);
        let rows: Vec<_> = d
            .rows
            .iter()
            .map(|r| (r.label.as_str(), r.value.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("When", "Tue, Aug 25 · 10:30 AM – 11:00 AM"),
                ("Duration", "30m"),
                ("Where", "Room 4"),
            ]
        );
        assert_eq!(d.actions[0].id, ActionId::Mute);
        assert_eq!(d.actions[0].label, "Show on panel");
        assert_eq!(d.dismiss_action.style.class(), "close");
    }

    #[test]
    fn multi_day_and_all_day_when() {
        let e = ev("Trip", utc(2026, 8, 25, 22, 0), utc(2026, 8, 26, 2, 0));
        assert_eq!(
            event_when(&e, true),
            "Tue, Aug 25 22:00 → Wed, Aug 26 02:00"
        );
        let mut a = ev("Holiday", utc(2026, 8, 25, 0, 0), utc(2026, 8, 26, 0, 0));
        a.all_day = true;
        assert_eq!(event_when(&a, false), "Tue, Aug 25 · All day");
        assert!(
            event_dialog(&a, false, false)
                .rows
                .iter()
                .all(|r| r.label != "Duration")
        );
    }

    #[test]
    fn conflict_lists_events() {
        let start = utc(2026, 9, 2, 11, 0);
        let end = utc(2026, 9, 2, 12, 0);
        let evs = [ev("A", start.clone(), end.clone()), ev("B", start, end)];
        let d = conflict_dialog(&evs, false);
        assert_eq!(d.title, "2 overlapping events");
        assert_eq!(d.rows[1].label, "11:00 AM");
        assert_eq!(d.rows[1].value, "B");
        assert!(d.actions.is_empty());
    }

    #[test]
    fn device_password_states() {
        let mut info = DeviceInfo {
            password: "4c1bfd".into(),
            ..DeviceInfo::default()
        };
        let pw = |d: &Dialog| d.rows.last().map(|r| r.value.clone()).unwrap_or_default();
        let d = device_dialog(&info);
        assert_eq!(d.rows[0].value, "Not connected");
        assert_eq!(pw(&d), "4c1bfd");
        info.password_is_custom = true;
        assert_eq!(pw(&device_dialog(&info)), "Changed in settings");
        info.password.clear();
        assert_eq!(pw(&device_dialog(&info)), "Unavailable");
    }
}
