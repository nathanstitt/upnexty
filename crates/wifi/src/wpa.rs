//! Text formats of wpa_supplicant: the config file and `wpa_cli` output.

use std::fmt::Write as _;

/// The longest SSID that 802.11 allows, in bytes.
pub const MAX_SSID_BYTES: usize = 32;

/// Network credentials that are safe to write into wpa_supplicant.conf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    ssid: String,
    passphrase: Option<String>,
}

/// Why credentials were refused. The portal shows these to the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    #[error("ssid is required")]
    EmptySsid,
    #[error("ssid is longer than {MAX_SSID_BYTES} bytes")]
    SsidTooLong,
    #[error("password must be 8 to 63 characters")]
    PasswordLength,
    #[error("password may contain only printable ascii characters")]
    PasswordCharacters,
}

impl Credentials {
    /// Validates an SSID and a WPA passphrase. An empty password means an
    /// open network.
    ///
    /// A WPA passphrase is 8 to 63 printable ASCII characters (IEEE 802.11i).
    /// wpa_supplicant refuses the whole config file otherwise, and the board
    /// then cannot associate and is reachable only through its setup AP.
    pub fn new(ssid: &str, password: &str) -> Result<Self, CredentialError> {
        if ssid.trim().is_empty() {
            return Err(CredentialError::EmptySsid);
        }
        if ssid.len() > MAX_SSID_BYTES {
            return Err(CredentialError::SsidTooLong);
        }
        let passphrase = if password.is_empty() {
            None
        } else {
            if !password.bytes().all(|b| (b' '..=b'~').contains(&b)) {
                return Err(CredentialError::PasswordCharacters);
            }
            if !(8..=63).contains(&password.len()) {
                return Err(CredentialError::PasswordLength);
            }
            Some(password.to_owned())
        };
        Ok(Self {
            ssid: ssid.to_owned(),
            passphrase,
        })
    }

    pub fn ssid(&self) -> &str {
        &self.ssid
    }

    /// `None` for an open network.
    pub fn passphrase(&self) -> Option<&str> {
        self.passphrase.as_deref()
    }

    /// The complete wpa_supplicant.conf for these credentials.
    ///
    /// wpa_supplicant does not unescape a quoted value: it takes the text from
    /// the first `"` to the last `"` on the line. So a backslash escape is
    /// written into the SSID or passphrase literally, and a newline ends the
    /// line and lets the rest become new config lines. The SSID is therefore
    /// written as unquoted hex, which holds any bytes. The passphrase is
    /// printable ASCII (checked in [`Credentials::new`]) and is written quoted
    /// and raw; a `"` or `#` in it is safe, because the parser uses the last
    /// quote on the line and looks for comments only after it.
    pub fn supplicant_conf(&self) -> String {
        let mut conf =
            String::from("ctrl_interface=/var/run/wpa_supplicant\nap_scan=1\nupdate_config=1\n\n");
        conf.push_str("network={\n");
        // Hex also keeps the line from matching the ssid="SSID" placeholder
        // that S99wlan0 reads as "no network configured".
        let _ = writeln!(conf, "\tssid={}", hex(self.ssid.as_bytes()));
        match &self.passphrase {
            // An open network needs key_mgmt=NONE and no psk line: an empty
            // psk is not a valid passphrase, and the block never associates.
            None => conf.push_str("\tkey_mgmt=NONE\n"),
            Some(psk) => {
                let _ = writeln!(conf, "\tpsk=\"{psk}\"");
                conf.push_str("\tkey_mgmt=WPA-PSK\n");
            }
        }
        conf.push_str("}\n");
        conf
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Reverses wpa_supplicant's `printf_encode`, which `wpa_cli` applies to every
/// SSID it prints: `\\`, `\"`, `\e`, `\n`, `\r`, `\t`, and `\xHH` for any other
/// byte outside printable ASCII. Without this, a network named `Café` shows as
/// `Caf\xc3\xa9`, and picking it writes the wrong SSID.
pub fn decode_text(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let (byte, len) = match b.get(i + 1) {
            Some(b'\\') => (b'\\', 2),
            Some(b'"') => (b'"', 2),
            Some(b'e') => (0x1b, 2),
            Some(b'n') => (b'\n', 2),
            Some(b'r') => (b'\r', 2),
            Some(b't') => (b'\t', 2),
            Some(b'x') => match b
                .get(i + 2..i + 4)
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                Some(v) => (v, 4),
                None => (b'\\', 1),
            },
            _ => (b'\\', 1),
        };
        out.push(byte);
        i += len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the network block's `key` the way wpa_supplicant's
    /// `wpa_config_parse_str` does: a quoted value runs from the first quote
    /// to the last quote on the line, with no unescaping; otherwise it is hex.
    fn parse_like_wpa(conf: &str, key: &str) -> Option<Vec<u8>> {
        let prefix = format!("{key}=");
        let lines: Vec<&str> = conf
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with(&prefix))
            .collect();
        assert!(lines.len() <= 1, "{key} appears {} times", lines.len());
        let value = &lines.first()?[prefix.len()..];
        if let Some(rest) = value.strip_prefix('"') {
            let end = rest.rfind('"')?;
            assert_eq!(end, rest.len() - 1, "text after the closing quote");
            return Some(rest.as_bytes()[..end].to_vec());
        }
        (0..value.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&value[i..i + 2], 16).ok())
            .collect()
    }

    #[test]
    fn open_network_has_no_psk() {
        let conf = Credentials::new("OpenNet", "").unwrap().supplicant_conf();
        assert!(conf.contains("key_mgmt=NONE"), "{conf}");
        assert!(!conf.contains("psk="), "{conf}");
        assert!(!conf.contains("WPA-PSK"), "{conf}");
        assert!(
            conf.contains("ctrl_interface="),
            "wpa_cli needs it:\n{conf}"
        );
    }

    #[test]
    fn secured_network_has_wpa_psk() {
        let conf = Credentials::new("SecuredNet", "password123")
            .unwrap()
            .supplicant_conf();
        assert!(conf.contains("key_mgmt=WPA-PSK"), "{conf}");
        assert!(conf.contains("psk=\"password123\""), "{conf}");
        assert_eq!(
            parse_like_wpa(&conf, "ssid").unwrap(),
            b"SecuredNet".to_vec()
        );
    }

    #[test]
    fn quotes_and_backslashes_round_trip() {
        // The Go code wrote `\"` here, which wpa_supplicant reads as a
        // backslash and a quote: the wrong passphrase.
        for (ssid, pw) in [
            (r#"My"Net"#, r#"pa"ss"word"#),
            (r"back\slash", r"pass\word\"),
            ("hash#net", "pass#word #1"),
            ("SSID", "  spaced  "),
            ("Café 📶", r#""quoted""#),
        ] {
            let conf = Credentials::new(ssid, pw).unwrap().supplicant_conf();
            assert_eq!(parse_like_wpa(&conf, "ssid").unwrap(), ssid.as_bytes());
            assert_eq!(parse_like_wpa(&conf, "psk").unwrap(), pw.as_bytes());
            assert!(!conf.contains("ssid=\"SSID\""), "S99wlan0 placeholder");
        }
    }

    #[test]
    fn newline_cannot_inject_lines() {
        let ssid = "Net\n}\nnetwork={\n\tssid=\"evil\"";
        let conf = Credentials::new(ssid, "password123")
            .unwrap()
            .supplicant_conf();
        assert_eq!(conf.matches("network={").count(), 1, "{conf}");
        assert_eq!(parse_like_wpa(&conf, "ssid").unwrap(), ssid.as_bytes());

        assert_eq!(
            Credentials::new("Net", "password\nkey_mgmt=NONE"),
            Err(CredentialError::PasswordCharacters)
        );
    }

    #[test]
    fn rejects_bad_credentials() {
        assert_eq!(Credentials::new("", "pw"), Err(CredentialError::EmptySsid));
        assert_eq!(
            Credentials::new("  ", "pw"),
            Err(CredentialError::EmptySsid)
        );
        assert_eq!(
            Credentials::new(&"x".repeat(33), ""),
            Err(CredentialError::SsidTooLong)
        );
        assert_eq!(
            Credentials::new("Net", "short"),
            Err(CredentialError::PasswordLength)
        );
        assert_eq!(
            Credentials::new("Net", &"p".repeat(64)),
            Err(CredentialError::PasswordLength)
        );
        assert_eq!(
            Credentials::new("Net", "pässword"),
            Err(CredentialError::PasswordCharacters)
        );
        assert_eq!(
            Credentials::new("Net", "tab\tpassword"),
            Err(CredentialError::PasswordCharacters)
        );
        assert!(Credentials::new(&"x".repeat(32), &"p".repeat(63)).is_ok());
        assert!(Credentials::new("Net", "12345678").is_ok());
    }

    #[test]
    fn decode_text_reverses_printf_encode() {
        assert_eq!(decode_text(r"Caf\xc3\xa9"), "Café".as_bytes());
        assert_eq!(decode_text(r#"My\"Net\\"#), br#"My"Net\"#.to_vec());
        assert_eq!(decode_text(r"a\nb\tc\e"), b"a\nb\tc\x1b".to_vec());
        assert_eq!(decode_text(r"\x00\x00"), vec![0, 0]);
        // Malformed escapes are kept as text rather than dropped.
        assert_eq!(decode_text(r"a\xzz\"), br"a\xzz\".to_vec());
        assert_eq!(decode_text("plain"), b"plain".to_vec());
    }
}
