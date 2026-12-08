//! The files the portal writes outside `config.json`: the hostname and the
//! backlight.

use std::fs;
use std::path::{Path, PathBuf};

use crate::Error;

/// The running kernel's hostname. Changes at once; lost at reboot.
pub const PROC_HOSTNAME_PATH: &str = "/proc/sys/kernel/hostname";
/// The hostname the rootfs restores at boot.
pub const ETC_HOSTNAME_PATH: &str = "/etc/hostname";
/// The panel's backlight, 0–255.
pub const BRIGHTNESS_PATH: &str = "/sys/class/backlight/waveshare_bl/brightness";

/// Where the portal writes system state. Tests point these at a temp dir:
/// the real paths need root, and writing them would rename the test machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemPaths {
    pub etc_hostname: PathBuf,
    pub proc_hostname: PathBuf,
    pub brightness: PathBuf,
}

impl Default for SystemPaths {
    /// The paths on the board.
    fn default() -> Self {
        Self {
            etc_hostname: ETC_HOSTNAME_PATH.into(),
            proc_hostname: PROC_HOSTNAME_PATH.into(),
            brightness: BRIGHTNESS_PATH.into(),
        }
    }
}

/// Sets the running hostname and records it for the next boot.
///
/// Both halves are needed: `/proc` alone is lost at reboot, `/etc` alone
/// leaves the running system on the old name. `/etc` is written first, as a
/// name that survives a reboot matters more.
///
/// Errors are returned, unlike [`apply_brightness`]: a screen that does not
/// dim is visible, but a hostname that failed to apply looks exactly like one
/// that worked.
///
/// # Errors
///
/// [`Error::Write`] naming the file that could not be written.
pub fn apply_hostname(etc_path: &Path, proc_path: &Path, name: &str) -> Result<(), Error> {
    // /etc/hostname is a text file that boot scripts read; the image's own
    // copy ends in a newline.
    write(etc_path, format!("{name}\n").as_bytes())?;
    // The kernel's value: a trailing newline would become part of the name.
    write(proc_path, name.as_bytes())
}

/// Writes the backlight. A failure is logged and otherwise ignored: the value
/// is saved either way and the dashboard applies it at the next start.
pub fn apply_brightness(path: &Path, value: u8) {
    if let Err(e) = fs::write(path, value.to_string()) {
        tracing::warn!(error = %e, path = %path.display(), "cannot set brightness");
    }
}

/// The name the board answers to now. Reads the kernel's file, then the
/// `/etc` copy; empty when neither can be read. It is only a placeholder on
/// the settings page, so a failure is not worth an error.
pub(crate) fn live_hostname(paths: &SystemPaths) -> String {
    [&paths.proc_hostname, &paths.etc_hostname]
        .into_iter()
        .filter_map(|p| fs::read_to_string(p).ok())
        .map(|s| s.trim().to_owned())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

fn write(path: &Path, data: &[u8]) -> Result<(), Error> {
    fs::write(path, data).map_err(|source| Error::Write {
        path: path.to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostname_files_differ_in_newline() {
        let dir = tempfile::tempdir().unwrap();
        let (etc, proc) = (dir.path().join("etc"), dir.path().join("proc"));
        apply_hostname(&etc, &proc, "upnext-panel").unwrap();
        assert_eq!(fs::read_to_string(&etc).unwrap(), "upnext-panel\n");
        assert_eq!(fs::read_to_string(&proc).unwrap(), "upnext-panel");
    }

    #[test]
    fn hostname_error_names_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("missing/etc");
        let err = apply_hostname(&bad, &dir.path().join("proc"), "x").unwrap_err();
        assert!(err.to_string().contains("missing/etc"), "{err}");
        assert!(
            !dir.path().join("proc").exists(),
            "proc written after etc failed"
        );
    }

    #[test]
    fn live_hostname_prefers_proc() {
        let dir = tempfile::tempdir().unwrap();
        let paths = SystemPaths {
            etc_hostname: dir.path().join("etc"),
            proc_hostname: dir.path().join("proc"),
            brightness: dir.path().join("b"),
        };
        assert_eq!(live_hostname(&paths), "");
        fs::write(&paths.etc_hostname, "old\n").unwrap();
        assert_eq!(live_hostname(&paths), "old");
        fs::write(&paths.proc_hostname, "luckfox\n").unwrap();
        assert_eq!(live_hostname(&paths), "luckfox");
    }

    #[test]
    fn brightness_written_as_decimal() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("b");
        apply_brightness(&p, 0);
        assert_eq!(fs::read_to_string(&p).unwrap(), "0");
    }
}
