//! The setup access point.

use std::fs;
use std::path::Path;

use crate::{Client, Error, IFACE, RunError, Runner, S99WLAN0, ap_name};

/// The board's address in AP mode, and the portal's address there.
pub const AP_ADDR: &str = "192.168.4.1";

const AP_CIDR: &str = "192.168.4.1/24";

impl<R: Runner> Client<R> {
    /// Brings up the setup access point: an open network named from `mac`
    /// (see [`ap_name`]), with DHCP, and with every DNS name resolving to the
    /// portal.
    ///
    /// The AP is open on purpose. A password would have to be told to the
    /// user somehow, and all it would protect is a form that already asks for
    /// the admin password.
    ///
    /// Safe to call again while the AP is up: the old daemons are stopped
    /// first, so two hostapd instances never fight over wlan0. If a step fails
    /// after the supplicant is stopped, STA mode is restored, because a board
    /// with neither a supplicant nor an AP is unreachable over WiFi.
    pub fn start_ap(&self, mac: &str) -> Result<(), Error> {
        let hostapd_conf = utf8(&self.paths.hostapd_conf)?;
        let dnsmasq_conf = utf8(&self.paths.dnsmasq_conf)?;

        // Write the configs before anything is stopped: a failed write then
        // leaves the board as it was.
        let hostapd = format!(
            "interface={IFACE}\ndriver=nl80211\nssid={}\nhw_mode=g\nchannel=6\nauth_algs=1\nwmm_enabled=0\n",
            ap_name(mac)
        );
        write(&self.paths.hostapd_conf, &hostapd)?;

        // address=/#/ answers every name with the portal's address. That makes
        // a phone show its "sign in to network" sheet, and with no iptables on
        // this image it is the whole redirect. A second dnsmasq is safe beside
        // S80dnsmasq: that one exits at once (its config is empty), and
        // bind-interfaces keeps this one on wlan0.
        let dnsmasq = format!(
            "interface={IFACE}\nbind-interfaces\ndhcp-range=192.168.4.10,192.168.4.100,12h\naddress=/#/{AP_ADDR}\nno-resolv\n"
        );
        write(&self.paths.dnsmasq_conf, &dnsmasq)?;

        // From an earlier start_ap. killall exits non-zero when nothing
        // matches, which is the normal case.
        self.ignore("killall", &["hostapd"]);
        self.ignore("killall", &["dnsmasq"]);
        // The supplicant and hostapd cannot both own wlan0.
        self.ignore("killall", &["wpa_supplicant"]);
        // S99wlan0 leaves udhcpc running to renew the STA lease. When that
        // lease runs out it would remove the AP's address from wlan0.
        self.ignore("killall", &["udhcpc"]);

        let result = self.bring_up(hostapd_conf, dnsmasq_conf);
        if result.is_err() {
            self.restore_sta();
        }
        result
    }

    fn bring_up(&self, hostapd_conf: &str, dnsmasq_conf: &str) -> Result<(), Error> {
        match self
            .runner
            .run("ip", &["addr", "add", AP_CIDR, "dev", IFACE])
        {
            // The address is already there: that is fine.
            Err(e) if !e.output().contains("File exists") => {
                return Err(step(format!("assign {AP_ADDR}"), e));
            }
            _ => {}
        }
        self.runner
            .run("ip", &["link", "set", IFACE, "up"])
            .map_err(|e| step(format!("bring up {IFACE}"), e))?;
        self.runner
            .run("hostapd", &["-B", hostapd_conf])
            .map_err(|e| step("start hostapd".to_owned(), e))?;
        // Without dnsmasq, clients get no address and cannot reach the portal,
        // so this is a failure too.
        self.runner
            .run("dnsmasq", &["-C", dnsmasq_conf])
            .map_err(|e| step("start dnsmasq".to_owned(), e))?;
        Ok(())
    }

    /// Takes the access point down and returns the board to STA mode.
    /// Stopping an AP that is not running is not an error: that is the
    /// normal case on a board that booted straight into STA.
    pub fn stop_ap(&self) {
        self.restore_sta();
    }

    /// Undoes an AP, whole or partial, and restarts STA mode. S99wlan0 raises
    /// the AP again by itself if it cannot associate.
    fn restore_sta(&self) {
        self.ignore("killall", &["hostapd"]);
        self.ignore("killall", &["dnsmasq"]);
        self.ignore("ip", &["addr", "del", AP_CIDR, "dev", IFACE]);
        if let Err(e) = self.runner.run(S99WLAN0, &["restart"]) {
            tracing::warn!(error = %e, "restart networking after the setup AP");
        }
    }

    /// Runs a command whose failure is expected and does not matter.
    fn ignore(&self, program: &str, args: &[&str]) {
        if let Err(e) = self.runner.run(program, args) {
            tracing::debug!(error = %e, "ignored");
        }
    }
}

fn step(step: String, source: RunError) -> Error {
    Error::StartAp { step, source }
}

fn utf8(path: &Path) -> Result<&str, Error> {
    path.to_str().ok_or_else(|| Error::NonUtf8Path {
        path: path.to_owned(),
    })
}

fn write(path: &Path, contents: &str) -> Result<(), Error> {
    fs::write(path, contents).map_err(|source| Error::Write {
        path: path.to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{FakeRunner, paths};

    const MAC: &str = "54:01:4a:4c:1b:fd";
    const RESTART: &str = "/etc/init.d/S99wlan0 restart";

    fn client(runner: FakeRunner) -> (Client<FakeRunner>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Client::new(runner, paths(dir.path())), dir)
    }

    fn hostapd_cmd(c: &Client<FakeRunner>) -> String {
        format!("hostapd -B {}", c.paths().hostapd_conf.display())
    }

    #[test]
    fn start_ap_writes_configs_and_starts_both() {
        let (c, _dir) = client(FakeRunner::default());
        c.start_ap(MAC).unwrap();

        let h = fs::read_to_string(&c.paths().hostapd_conf).unwrap();
        assert!(h.contains("ssid=upnext-1bfd\n"), "{h}");
        assert!(h.contains("interface=wlan0\n"), "{h}");

        let d = fs::read_to_string(&c.paths().dnsmasq_conf).unwrap();
        // The wildcard IS the captive-portal redirect; there is no iptables.
        assert!(d.contains("address=/#/192.168.4.1\n"), "{d}");
        assert!(d.contains("dhcp-range="), "clients get no address:\n{d}");

        let calls = c.runner.calls();
        assert!(c.runner.called(&hostapd_cmd(&c)), "{calls:?}");
        assert!(
            c.runner
                .called(&format!("dnsmasq -C {}", c.paths().dnsmasq_conf.display())),
            "{calls:?}"
        );
        assert!(
            c.runner.called("ip addr add 192.168.4.1/24 dev wlan0"),
            "{calls:?}"
        );
        assert!(!c.runner.called(RESTART), "{calls:?}");
    }

    #[test]
    fn start_ap_stops_supplicant_before_hostapd() {
        let (c, _dir) = client(FakeRunner::default());
        c.start_ap(MAC).unwrap();
        let calls = c.runner.calls();
        let pos = |cmd: &str| calls.iter().position(|c| c == cmd).unwrap();
        assert!(pos("killall wpa_supplicant") < pos(&hostapd_cmd(&c)));
        assert!(pos("killall udhcpc") < pos("ip addr add 192.168.4.1/24 dev wlan0"));
    }

    #[test]
    fn start_ap_is_idempotent() {
        // A second hostapd/dnsmasq would fight the first over wlan0.
        let (c, _dir) = client(FakeRunner::default());
        c.start_ap(MAC).unwrap();
        c.runner.calls.lock().unwrap().clear();
        c.start_ap(MAC).unwrap();
        let calls = c.runner.calls();
        let pos = |cmd: &str| calls.iter().position(|c| c == cmd).unwrap();
        assert!(pos("killall hostapd") < pos(&hostapd_cmd(&c)), "{calls:?}");
        assert!(pos("killall dnsmasq") < pos(&hostapd_cmd(&c)), "{calls:?}");
    }

    #[test]
    fn start_ap_accepts_existing_address() {
        let (c, _dir) = client(FakeRunner::failing(&[(
            "ip addr add 192.168.4.1/24 dev wlan0",
            "RTNETLINK answers: File exists",
        )]));
        c.start_ap(MAC).unwrap();
        assert!(!c.runner.called(RESTART));
    }

    #[test]
    fn start_ap_restores_sta_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        for failing in [
            format!("hostapd -B {}", p.hostapd_conf.display()),
            format!("dnsmasq -C {}", p.dnsmasq_conf.display()),
            "ip addr add 192.168.4.1/24 dev wlan0".to_owned(),
            "ip link set wlan0 up".to_owned(),
        ] {
            let c = Client::new(FakeRunner::failing(&[(&failing, "failed")]), p.clone());
            let err = c.start_ap(MAC).unwrap_err();
            assert!(matches!(err, Error::StartAp { .. }), "{failing}: {err}");
            let calls = c.runner.calls();
            assert_eq!(calls.last().map(String::as_str), Some(RESTART), "{calls:?}");
            assert!(c.runner.called("killall hostapd"), "{calls:?}");
        }
    }

    #[test]
    fn start_ap_write_failure_changes_nothing() {
        // A write that fails before anything is stopped must leave STA (or an
        // earlier AP) running.
        let dir = tempfile::tempdir().unwrap();
        let mut p = paths(dir.path());
        p.hostapd_conf = dir.path().join("nope/hostapd.conf");
        let c = Client::new(FakeRunner::default(), p);
        assert!(matches!(c.start_ap(MAC), Err(Error::Write { .. })));
        assert!(c.runner.calls().is_empty(), "{:?}", c.runner.calls());
    }

    #[test]
    fn start_ap_without_mac_uses_fallback_name() {
        let (c, _dir) = client(FakeRunner::default());
        c.start_ap("").unwrap();
        let h = fs::read_to_string(&c.paths().hostapd_conf).unwrap();
        assert!(h.contains("ssid=upnext-setup\n"), "{h}");
    }

    #[test]
    fn stop_ap_stops_both_and_returns_to_sta() {
        let (c, _dir) = client(FakeRunner::default());
        c.stop_ap();
        assert_eq!(
            c.runner.calls(),
            [
                "killall hostapd",
                "killall dnsmasq",
                "ip addr del 192.168.4.1/24 dev wlan0",
                RESTART
            ]
        );
    }

    #[test]
    fn stop_ap_ignores_not_running() {
        // killall exits non-zero when nothing matches; the restart still runs.
        let (c, _dir) = client(FakeRunner::failing(&[
            ("killall hostapd", ""),
            ("killall dnsmasq", ""),
        ]));
        c.stop_ap();
        assert!(c.runner.called(RESTART));
    }
}
