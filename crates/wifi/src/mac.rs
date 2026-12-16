//! Names and credentials derived from the WiFi MAC address.

/// The AP name when no MAC is available. It is still joinable, and it is
/// unambiguous on a network that has only one of these boards.
pub const FALLBACK_AP_NAME: &str = "upnext-setup";

/// Derives the setup access point's SSID from the WiFi MAC: `upnext-` and the
/// last two octets in lower-case hex, so a returning user sees the same name.
///
/// This must agree with `start_ap` in `board/etc/init.d/S99wlan0`, which
/// broadcasts the SSID that the panel shows. Nothing fails a test when the two
/// drift. The script strips `:`, lower-cases, and keeps the last 4 characters.
pub fn ap_name(mac: &str) -> String {
    match hex_suffix(mac, 4) {
        Some(suffix) => format!("upnext-{suffix}"),
        None => FALLBACK_AP_NAME.to_owned(),
    }
}

/// Derives the shipped admin password from the WiFi MAC: the last six hex
/// digits, lower-case, no separators.
///
/// Returns `None` when the MAC is missing or malformed. A malformed MAC
/// ("unknown", a truncated sysfs read) must not become a real, guessable
/// password, so the caller must refuse every login against `None`.
pub fn default_password(mac: &str) -> Option<String> {
    hex_suffix(mac, 6)
}

/// The last `n` hex digits of `mac`, lower-case, with `:` and `-` removed.
/// `None` if there are fewer than `n` characters or any of them is not hex.
fn hex_suffix(mac: &str, n: usize) -> Option<String> {
    let clean: Vec<char> = mac
        .trim()
        .chars()
        .filter(|c| !matches!(c, ':' | '-'))
        .collect();
    let start = clean.len().checked_sub(n)?;
    let suffix = &clean[start..];
    suffix
        .iter()
        .all(char::is_ascii_hexdigit)
        .then(|| suffix.iter().map(char::to_ascii_lowercase).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ap_name_from_mac() {
        assert_eq!(ap_name("54:01:4a:4c:1b:fd"), "upnext-1bfd");
    }

    #[test]
    fn ap_name_stable_across_formats() {
        for mac in [
            "54:01:4A:4C:1B:FD",
            "54-01-4a-4c-1b-fd",
            "54014a4c1bfd",
            "54:01:4a:4c:1b:fd\n",
        ] {
            assert_eq!(ap_name(mac), "upnext-1bfd", "{mac:?}");
        }
    }

    #[test]
    fn ap_name_falls_back_without_mac() {
        // Must still be a joinable name, not "upnext-".
        assert_eq!(ap_name(""), FALLBACK_AP_NAME);
        assert_eq!(ap_name("ab"), FALLBACK_AP_NAME);
    }

    #[test]
    fn ap_name_rejects_non_hex() {
        assert_eq!(ap_name("unknown"), FALLBACK_AP_NAME);
        // Must not panic on a multi-byte character at the cut.
        assert_eq!(ap_name("54:01:4a:4c:1b:fé"), FALLBACK_AP_NAME);
    }

    /// The same derivation as `start_ap` in S99wlan0:
    /// `tr -d ':' | tr 'A-Z' 'a-z'`, then `tail -c 5` of the echoed value
    /// (4 characters and the newline).
    fn s99wlan0_ssid(sysfs_address: &str) -> String {
        let mac: String = sysfs_address
            .trim_end_matches('\n')
            .chars()
            .filter(|&c| c != ':')
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if mac.is_empty() {
            return "upnext-setup".to_owned();
        }
        format!("upnext-{}", &mac[mac.len() - 4..])
    }

    #[test]
    fn ap_name_matches_init_script() {
        for addr in [
            "54:01:4a:4c:1b:fd\n",
            "AA:BB:CC:DD:EE:FF\n",
            "",
            "00:00:00:00:00:00",
        ] {
            assert_eq!(ap_name(addr), s99wlan0_ssid(addr), "{addr:?}");
        }
    }

    #[test]
    fn default_password_is_last_six_hex() {
        assert_eq!(
            default_password("54:01:4A:4C:1B:FD").as_deref(),
            Some("4c1bfd")
        );
        assert_eq!(
            default_password(" 54-01-4a-4c-1b-fd\n").as_deref(),
            Some("4c1bfd")
        );
    }

    #[test]
    fn default_password_refuses_bad_mac() {
        for mac in ["", "1bfd", "unknown", "54:01:4a:4c:1b:zz"] {
            assert_eq!(default_password(mac), None, "{mac:?}");
        }
    }
}
