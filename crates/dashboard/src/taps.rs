//! Taps on the panel: the event sheet, the conflict list, the device sheet,
//! and the "Hide from panel" action.

use std::time::{Duration, Instant};

use jiff::Timestamp;
use upnext_config::{Config, MutedEvent};
use upnext_model::{
    ActionId, CORNER_TAP_PX, DeviceInfo, Dialog, ViewModel, conflict_dialog, device_dialog,
    event_dialog,
};

use crate::store::Store;

/// An open sheet closes by itself after this, so a sheet left open does not
/// hide the agenda for the rest of the day.
const DIALOG_TIMEOUT: Duration = Duration::from_secs(45);
/// The device sheet is read in a few seconds.
const DEVICE_DIALOG_TIMEOUT: Duration = Duration::from_secs(20);

struct Open {
    dialog: Dialog,
    /// The event that the sheet's mute action toggles; `None` on a sheet
    /// with no such action.
    mute: Option<MutedEvent>,
    opened_at: Instant,
    timeout: Duration,
}

/// The sheet that is open, if any. Used by the touch thread only.
pub struct Taps<F> {
    open: Option<Open>,
    device_info: F,
}

impl<F: Fn() -> DeviceInfo> Taps<F> {
    /// `device_info` is called when the device sheet opens, not cached: the
    /// address is a DHCP lease and the sheet reports the current one.
    pub fn new(device_info: F) -> Self {
        Taps {
            open: None,
            device_info,
        }
    }

    pub fn dialog(&self) -> Option<&Dialog> {
        self.open.as_ref().map(|o| &o.dialog)
    }

    fn show(&mut self, dialog: Dialog, mute: Option<MutedEvent>, timeout: Duration) {
        self.open = Some(Open {
            dialog,
            mute,
            opened_at: Instant::now(),
            timeout,
        });
    }

    /// Handles one tap at panel coordinates. Returns whether the panel must
    /// be drawn again.
    ///
    /// While a sheet is open, taps are modal: only its controls respond.
    pub fn tap(&mut self, vm: &ViewModel, cfg: &Config, store: &Store, x: f64, y: f64) -> bool {
        if let Some(open) = &self.open {
            if open.dialog.close_rect().contains(x, y) {
                self.open = None;
                return true;
            }
            let hit = open
                .dialog
                .action_rects()
                .find(|(_, r)| r.contains(x, y))
                .map(|(a, _)| a.id);
            return match hit {
                Some(ActionId::Mute) => {
                    if let Some(m) = self.open.take().and_then(|o| o.mute) {
                        toggle_mute(store, m, vm.now.timestamp());
                    }
                    true
                }
                Some(ActionId::Close) => {
                    self.open = None;
                    true
                }
                None => false,
            };
        }

        if x < CORNER_TAP_PX && y < CORNER_TAP_PX {
            let d = device_dialog(&(self.device_info)());
            self.show(d, None, DEVICE_DIALOG_TIMEOUT);
            return true;
        }

        let clock24 = cfg.units.clock_24h;
        if let Some(evs) = vm.agenda.overflow_at(x, y) {
            self.show(conflict_dialog(evs, clock24), None, DIALOG_TIMEOUT);
            return true;
        }

        let Some(e) = vm.agenda.event_at(x, y) else {
            return false;
        };
        let key = e.key();
        let d = event_dialog(e, clock24, cfg.is_muted(&key));
        let mute = MutedEvent {
            key,
            title: e.title.clone(),
            start: Some(e.start.timestamp()),
            end: Some(e.end.timestamp()),
            muted_at: Some(vm.now.timestamp()),
        };
        self.show(d, Some(mute), DIALOG_TIMEOUT);
        true
    }

    /// Closes a sheet that was open too long. Returns whether it closed.
    pub fn expire(&mut self, now: Instant) -> bool {
        let expired = self
            .open
            .as_ref()
            .is_some_and(|o| now.duration_since(o.opened_at) > o.timeout);
        if expired {
            self.open = None;
        }
        expired
    }
}

/// Mutes the event, or unmutes it if it is muted. The state is read inside
/// the update, so the toggle acts on the saved config and not on the copy
/// that the sheet was opened with. Old mutes are pruned at the same time.
fn toggle_mute(store: &Store, m: MutedEvent, now: Timestamp) {
    let result = store.update(|c| {
        // Toggle before the prune: a prune first could remove this mute and
        // the toggle would then mute the event again.
        if !c.unmute(&m.key) {
            c.mute(m);
        }
        c.prune_muted(now);
        Ok::<_, upnext_config::Error>(())
    });
    if let Err(e) = result {
        tracing::error!(error = %anyhow::Error::from(e), "saving a mute failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Zoned;
    use upnext_calendar::{Event, Rsvp};
    use upnext_model::{AGENDA_HEIGHT_PX, RIBBON_HEIGHT_PX, build};

    const NOW: &str = "2026-03-02T09:00:00-06:00[America/Chicago]";

    fn config() -> Config {
        let mut c = Config::default();
        c.location.timezone = "America/Chicago".into();
        c
    }

    fn event(title: &str, start_mins: i64, len_mins: i64) -> Event {
        let now: Zoned = NOW.parse().unwrap();
        let start = now
            .checked_add(jiff::SignedDuration::from_mins(start_mins))
            .unwrap();
        let end = start
            .checked_add(jiff::SignedDuration::from_mins(len_mins))
            .unwrap();
        Event {
            calendar: "Work".into(),
            color: "#4f9cff".into(),
            title: title.into(),
            uid: format!("{title}-uid"),
            location: String::new(),
            description: String::new(),
            start,
            end,
            all_day: false,
            status: Rsvp::Accepted,
            cancelled: false,
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        store: Store,
        events: Vec<Event>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::new(config(), dir.path().join("config.json"));
            Fixture {
                _dir: dir,
                store,
                events: vec![event("Standup", 60, 30), event("Review", 180, 60)],
            }
        }

        fn vm(&self) -> ViewModel {
            let now: Zoned = NOW.parse().unwrap();
            build(
                now.timestamp(),
                &self.store.config(),
                &self.events,
                None,
                vec![],
                None,
            )
        }

        /// The centre of the card of `title`.
        fn card(&self, title: &str) -> (f64, f64) {
            let vm = self.vm();
            let r = vm
                .agenda
                .card_rects()
                .into_iter()
                .find(
                    |r| matches!(r.target, upnext_model::CardTarget::Event(e) if e.title == title),
                )
                .unwrap_or_else(|| panic!("no card for {title}"))
                .rect;
            (r.x + r.w / 2.0, r.y + r.h / 2.0)
        }

        fn tap(&self, t: &mut Taps<impl Fn() -> DeviceInfo>, (x, y): (f64, f64)) -> bool {
            t.tap(&self.vm(), &self.store.config(), &self.store, x, y)
        }
    }

    fn device() -> DeviceInfo {
        DeviceInfo {
            ip: "10.0.0.5".into(),
            ..Default::default()
        }
    }

    fn centre(r: upnext_model::Rect) -> (f64, f64) {
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    }

    #[test]
    fn a_tap_on_a_card_opens_its_sheet() {
        let f = Fixture::new();
        let mut t = Taps::new(device);
        assert!(f.tap(&mut t, f.card("Review")));
        assert_eq!(t.dialog().unwrap().title, "Review");
    }

    #[test]
    fn a_tap_on_empty_space_does_nothing() {
        let f = Fixture::new();
        let mut t = Taps::new(device);
        let below = RIBBON_HEIGHT_PX + AGENDA_HEIGHT_PX + 50.0;
        assert!(!f.tap(&mut t, (1900.0, below)));
        assert!(t.dialog().is_none());
    }

    #[test]
    fn close_dismisses_and_taps_are_modal() {
        let f = Fixture::new();
        let mut t = Taps::new(device);
        f.tap(&mut t, f.card("Review"));
        // A tap on another card while the sheet is open does nothing.
        assert!(!f.tap(&mut t, f.card("Standup")));
        assert_eq!(t.dialog().unwrap().title, "Review");
        let close = t.dialog().unwrap().close_rect();
        assert!(f.tap(&mut t, centre(close)));
        assert!(t.dialog().is_none());
    }

    fn mute_button(t: &Taps<impl Fn() -> DeviceInfo>) -> (f64, f64) {
        let (_, r) = t
            .dialog()
            .unwrap()
            .action_rects()
            .find(|(a, _)| a.id == ActionId::Mute)
            .expect("a mute action");
        centre(r)
    }

    #[test]
    fn mute_persists_hides_the_event_and_toggles_back() {
        let f = Fixture::new();
        let mut t = Taps::new(device);
        f.tap(&mut t, f.card("Review"));
        let b = mute_button(&t);
        assert!(f.tap(&mut t, b));
        assert!(t.dialog().is_none());
        let key = f.events[1].key();
        assert!(f.store.config().is_muted(&key));
        assert!(
            f.vm().agenda.card_rects().iter().all(
                |r| !matches!(r.target, upnext_model::CardTarget::Event(e) if e.title == "Review")
            ),
            "a muted event has no card"
        );

        // A muted event is reached from the settings page in the real
        // panel; here, open its sheet directly to test the toggle back.
        let e = f.events[1].clone();
        let d = event_dialog(&e, false, true);
        t.show(
            d,
            Some(MutedEvent {
                key: key.clone(),
                title: e.title,
                start: None,
                end: None,
                muted_at: None,
            }),
            DIALOG_TIMEOUT,
        );
        let b = mute_button(&t);
        f.tap(&mut t, b);
        assert!(!f.store.config().is_muted(&key));
    }

    #[test]
    fn dialog_controls_are_finger_sized() {
        let f = Fixture::new();
        let mut t = Taps::new(device);
        f.tap(&mut t, f.card("Review"));
        let d = t.dialog().unwrap();
        let close = d.close_rect();
        assert!(close.w >= 48.0 && close.h >= 48.0);
        for (_, r) in d.action_rects() {
            assert!(r.w >= 48.0 && r.h >= 48.0);
        }
    }

    #[test]
    fn the_corner_opens_the_device_sheet_which_closes_sooner() {
        let f = Fixture::new();
        let mut t = Taps::new(device);
        assert!(f.tap(&mut t, (10.0, 10.0)));
        let d = t.dialog().unwrap();
        assert!(d.rows.iter().any(|r| r.value == "10.0.0.5"), "{d:?}");
        let opened = t.open.as_ref().unwrap().opened_at;
        assert!(!t.expire(opened + Duration::from_secs(19)));
        assert!(t.expire(opened + Duration::from_secs(21)));
        assert!(t.dialog().is_none());
    }

    #[test]
    fn the_corner_region_is_bounded() {
        let f = Fixture::new();
        let device_eyebrow = device_dialog(&device()).eyebrow;
        for p in [(0.0, 0.0), (50.0, 50.0), (99.0, 99.0)] {
            let mut t = Taps::new(device);
            assert!(f.tap(&mut t, p), "{p:?} is inside the corner");
            assert_eq!(t.dialog().unwrap().eyebrow, device_eyebrow);
        }
        for p in [(101.0, 50.0), (50.0, 101.0), (150.0, 150.0), (200.0, 20.0)] {
            let mut t = Taps::new(device);
            f.tap(&mut t, p);
            assert!(
                t.dialog().is_none_or(|d| d.eyebrow != device_eyebrow),
                "{p:?} is outside the corner"
            );
        }
    }

    #[test]
    fn a_tap_on_the_overflow_row_opens_the_conflict_list() {
        let mut f = Fixture::new();
        f.events = ["One", "Two", "Three", "Four", "Five"]
            .iter()
            .map(|t| event(t, 120, 60))
            .collect();
        let vm = f.vm();
        let rects = vm.agenda.card_rects();
        assert_eq!(rects.len(), upnext_model::MAX_STACK_ROWS);
        let last = rects.last().unwrap().rect;
        let mut t = Taps::new(device);
        assert!(f.tap(&mut t, centre(last)));
        let d = t.dialog().unwrap();
        assert!(d.title.contains('3'), "{}", d.title);
        assert_eq!(d.rows.len(), 3);
        // The sheet lists several events: there is nothing to mute.
        assert!(d.actions.is_empty());
        assert!(t.open.as_ref().unwrap().mute.is_none());
    }

    #[test]
    fn an_event_sheet_expires_after_its_timeout() {
        let f = Fixture::new();
        let mut t = Taps::new(device);
        f.tap(&mut t, f.card("Review"));
        let opened = t.open.as_ref().unwrap().opened_at;
        assert!(!t.expire(opened + Duration::from_secs(44)));
        assert!(t.expire(opened + Duration::from_secs(46)));
    }
}
