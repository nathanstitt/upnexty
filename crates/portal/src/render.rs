//! The page templates and the data they read.
//!
//! askama escapes every `{{ }}` for HTML text and quoted attributes. That
//! covers every value here except a URL in `href`, which also needs its
//! scheme checked: Go's html/template did that by context, askama does not.
//! [`safe_href`] does it. No value is put in a script or a style.

use askama::Template;
use upnext_config::{CalendarSource, Config};

/// The status bar at the top of every page.
pub(crate) struct Chrome {
    pub(crate) connected: bool,
    pub(crate) ssid: String,
    pub(crate) ip: String,
    pub(crate) ap_name: String,
}

#[derive(Template)]
#[template(path = "settings.html")]
pub(crate) struct SettingsPage<'a> {
    pub(crate) chrome: Chrome,
    pub(crate) cfg: &'a Config,
    pub(crate) error: String,
    /// The most recent background connect failure. The connect runs after
    /// its request was answered, so this page is the only place to show it.
    pub(crate) wifi_error: String,
    /// The name the board answers to now, the hostname field's placeholder.
    /// It is not always the configured name: that is empty until set, and a
    /// save that could not be applied leaves the two apart until a reboot.
    pub(crate) hostname: String,
    /// The calendar sources that are edited as a URL. The form rebuilds the
    /// list from its url fields, so it must show only the ones that have one.
    pub(crate) ical_feeds: Vec<&'a CalendarSource>,
    /// `None` when the board has no OAuth credentials: then the section is
    /// not shown, as a button that cannot work is worse than none.
    pub(crate) google: Option<GoogleSection>,
    pub(crate) default_password: String,
    pub(crate) password_set: bool,
    pub(crate) celsius: bool,
}

pub(crate) struct GoogleSection {
    /// The most recent device-flow failure.
    pub(crate) error: String,
    /// The code of a flow in progress, repeated from the panel.
    pub(crate) pairing: Option<PairingView>,
    pub(crate) accounts: Vec<GoogleAccountView>,
}

pub(crate) struct PairingView {
    pub(crate) user_code: String,
    pub(crate) verification_url: String,
    /// `verification_url` when it is http(s), else `#`.
    pub(crate) href: String,
}

/// One connected account and what it feeds, so a disconnect can say what it
/// removes.
pub(crate) struct GoogleAccountView {
    pub(crate) email: String,
    /// The names of the configured calendars of this account.
    pub(crate) calendars: Vec<String>,
    /// Every calendar the account can read. Empty when the listing failed;
    /// then `list_error` says why and the page shows `calendars`.
    pub(crate) available: Vec<CalendarChoice>,
    pub(crate) list_error: String,
}

/// One row of the per-account calendar picker.
pub(crate) struct CalendarChoice {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) color: String,
    pub(crate) primary: bool,
    pub(crate) selected: bool,
}

#[derive(Template)]
#[template(path = "login.html")]
pub(crate) struct LoginPage {
    pub(crate) chrome: Chrome,
    pub(crate) error: String,
    /// The local path to return to after the login.
    pub(crate) next: String,
    pub(crate) password_set: bool,
}

#[derive(Template)]
#[template(path = "pending.html")]
pub(crate) struct PendingPage {
    pub(crate) chrome: Chrome,
    pub(crate) ssid: String,
}

/// `url` when it is an absolute http(s) URL, else `#`. A `javascript:` URL
/// in an `href` runs when clicked, and HTML escaping does not stop it.
pub(crate) fn safe_href(url: &str) -> String {
    let lower = url.trim_start().to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        url.to_owned()
    } else {
        "#".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn href_allows_only_http() {
        assert_eq!(
            safe_href("https://www.google.com/device"),
            "https://www.google.com/device"
        );
        assert_eq!(safe_href("javascript:alert(1)"), "#");
        assert_eq!(safe_href(" JavaScript:alert(1)"), "#");
        assert_eq!(safe_href("data:text/html,x"), "#");
    }
}
