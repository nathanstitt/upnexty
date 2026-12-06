//! The board's WiFi tooling: `wpa_cli`, `wpa_supplicant.conf`, and the setup
//! access point (`hostapd` + `dnsmasq`).
//!
//! Every command goes through [`Runner`] and every file path is in [`Paths`],
//! so tests use a fake runner and a temp dir and never touch the hardware.

mod ap;
mod mac;
mod runner;
mod wpa;

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

pub use ap::AP_ADDR;
pub use mac::{FALLBACK_AP_NAME, ap_name, default_password};
pub use runner::{ExecRunner, RunError, Runner};
pub use wpa::{CredentialError, Credentials, MAX_SSID_BYTES};

/// The wireless interface. The board has exactly one.
pub const IFACE: &str = "wlan0";

/// The init script that brings up STA mode (supplicant, DHCP, clock), and
/// falls back to the setup AP when it cannot associate.
const S99WLAN0: &str = "/etc/init.d/S99wlan0";

/// Files this crate reads and writes. Tests point them at a temp dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The persistent supplicant config. It holds the credentials, so it is
    /// on `/etc`, not on tmpfs like the vendor's `wifi-connect.sh` copy.
    pub supplicant_conf: PathBuf,
    /// Regenerated on every [`Client::start_ap`], so tmpfs is fine.
    pub hostapd_conf: PathBuf,
    /// Regenerated on every [`Client::start_ap`], so tmpfs is fine.
    pub dnsmasq_conf: PathBuf,
    /// The interface's sysfs directory, which holds `address`.
    pub sysfs_net: PathBuf,
}

impl Default for Paths {
    /// The paths on the board.
    fn default() -> Self {
        Self {
            supplicant_conf: "/etc/wpa_supplicant.conf".into(),
            hostapd_conf: "/tmp/hostapd.conf".into(),
            dnsmasq_conf: "/tmp/dnsmasq-ap.conf".into(),
            sysfs_net: Path::new("/sys/class/net").join(IFACE),
        }
    }
}

/// Errors from the WiFi tooling.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid credentials")]
    Credentials(#[from] CredentialError),
    #[error("wpa_cli {command}")]
    WpaCli {
        command: &'static str,
        #[source]
        source: RunError,
    },
    #[error("write {}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("path is not utf-8: {}", path.display())]
    NonUtf8Path { path: PathBuf },
    #[error("restart networking")]
    Restart(#[source] RunError),
    #[error("{step}")]
    StartAp {
        step: String,
        #[source]
        source: RunError,
    },
}

/// The supplicant's `wpa_state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WpaState {
    Disconnected,
    InterfaceDisabled,
    Inactive,
    Scanning,
    Authenticating,
    Associating,
    Associated,
    FourWayHandshake,
    GroupHandshake,
    Completed,
    /// A state this crate does not know, kept as printed.
    Other(String),
}

impl WpaState {
    fn parse(s: &str) -> Self {
        match s {
            "DISCONNECTED" => Self::Disconnected,
            "INTERFACE_DISABLED" => Self::InterfaceDisabled,
            "INACTIVE" => Self::Inactive,
            "SCANNING" => Self::Scanning,
            "AUTHENTICATING" => Self::Authenticating,
            "ASSOCIATING" => Self::Associating,
            "ASSOCIATED" => Self::Associated,
            "4WAY_HANDSHAKE" => Self::FourWayHandshake,
            "GROUP_HANDSHAKE" => Self::GroupHandshake,
            "COMPLETED" => Self::Completed,
            other => Self::Other(other.to_owned()),
        }
    }
}

/// The current association.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// `None` if `wpa_cli` printed no `wpa_state`.
    pub state: Option<WpaState>,
    /// Set only while associated. `wpa_cli` keeps printing the last SSID while
    /// it scans, and the UI must not show a network the board is not on.
    pub ssid: Option<String>,
    pub ip: Option<IpAddr>,
}

impl Status {
    pub fn is_connected(&self) -> bool {
        self.state == Some(WpaState::Completed)
    }
}

/// One SSID seen in a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub ssid: String,
    /// dBm; closer to zero is stronger.
    pub signal: i32,
    pub secured: bool,
}

/// Talks to the board's WiFi tooling through a [`Runner`].
#[derive(Debug, Clone)]
pub struct Client<R> {
    runner: R,
    paths: Paths,
}

impl Client<ExecRunner> {
    /// A client that runs the real commands on the board's paths.
    pub fn board() -> Self {
        Self::new(ExecRunner, Paths::default())
    }
}

impl<R: Runner> Client<R> {
    pub fn new(runner: R, paths: Paths) -> Self {
        Self { runner, paths }
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// The interface's hardware address, or `None` if it cannot be read (the
    /// driver is not loaded). Do not substitute a constant for `None`: the
    /// admin password derives from this.
    pub fn mac(&self) -> Option<String> {
        let text = fs::read_to_string(self.paths.sysfs_net.join("address")).ok()?;
        let mac = text.trim();
        (!mac.is_empty()).then(|| mac.to_owned())
    }

    /// Reports the current association.
    pub fn status(&self) -> Result<Status, Error> {
        let out = self
            .runner
            .run("wpa_cli", &["-i", IFACE, "status"])
            .map_err(|source| Error::WpaCli {
                command: "status",
                source,
            })?;
        let mut status = Status::default();
        for line in out.lines() {
            let Some((key, value)) = line.trim().split_once('=') else {
                continue;
            };
            match key {
                "wpa_state" => status.state = Some(WpaState::parse(value)),
                "ssid" => {
                    let bytes = wpa::decode_text(value);
                    status.ssid = Some(String::from_utf8_lossy(&bytes).into_owned());
                }
                "ip_address" => status.ip = value.parse().ok(),
                _ => {}
            }
        }
        if !status.is_connected() {
            status.ssid = None;
        }
        Ok(status)
    }

    /// The visible networks, strongest first, one entry per SSID.
    ///
    /// Parses `scan_results` because `iw` is not on the image. It does not
    /// start a scan: wpa_supplicant scans by itself while it is not
    /// associated, which is when the network picker is used.
    pub fn scan(&self) -> Result<Vec<Network>, Error> {
        let out = self
            .runner
            .run("wpa_cli", &["-i", IFACE, "scan_results"])
            .map_err(|source| Error::WpaCli {
                command: "scan_results",
                source,
            })?;

        let mut best: HashMap<String, Network> = HashMap::new();
        // The first line is a header.
        for line in out.lines().skip(1) {
            // bssid \t freq \t signal \t flags \t ssid
            let fields: Vec<&str> = line.split('\t').collect();
            let [_, _, signal, flags, ssid, ..] = fields[..] else {
                continue;
            };
            let Ok(signal) = signal.trim().parse::<i32>() else {
                continue;
            };
            // Not trimmed: spaces at either end are part of an SSID.
            let bytes = wpa::decode_text(ssid);
            if bytes.iter().all(|&b| b == 0) {
                continue; // hidden network (empty or all NUL): nothing to show or pick
            }
            let Ok(ssid) = String::from_utf8(bytes) else {
                // Shown lossily it could not be picked: connect would write
                // different bytes from the ones the AP broadcasts.
                tracing::debug!(ssid, "skipping network whose ssid is not utf-8");
                continue;
            };
            let network = Network {
                secured: ["WPA", "RSN", "WEP"].iter().any(|k| flags.contains(k)),
                ssid,
                signal,
            };
            // The same SSID on several APs: keep the strongest.
            match best.get(&network.ssid) {
                Some(prev) if prev.signal >= network.signal => {}
                _ => {
                    best.insert(network.ssid.clone(), network);
                }
            }
        }

        let mut networks: Vec<Network> = best.into_values().collect();
        // Ties are common; the SSID keeps the picker's order stable.
        networks.sort_by(|a, b| b.signal.cmp(&a.signal).then_with(|| a.ssid.cmp(&b.ssid)));
        Ok(networks)
    }

    /// Writes the supplicant config and restarts networking. An empty
    /// `password` means an open network.
    ///
    /// The credentials are checked before anything is written, so a refused
    /// password leaves the current config in place.
    pub fn connect(&self, ssid: &str, password: &str) -> Result<(), Error> {
        let creds = Credentials::new(ssid, password)?;
        write_atomic(
            &self.paths.supplicant_conf,
            creds.supplicant_conf().as_bytes(),
            0o600,
        )?;
        // S99wlan0 restart does the whole bring-up: supplicant, DHCP and the
        // clock. That is simpler and more reliable than driving `wpa_cli
        // reconfigure` and udhcpc separately.
        self.runner
            .run(S99WLAN0, &["restart"])
            .map_err(Error::Restart)?;
        Ok(())
    }
}

/// Writes `path` through a temp file and a rename. A torn write of the
/// supplicant config leaves a board that cannot get back on the network.
fn write_atomic(path: &Path, contents: &[u8], mode: u32) -> Result<(), Error> {
    let err = |source| Error::Write {
        path: path.to_owned(),
        source,
    };
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);

    let result = (|| {
        let mut f = open_with_mode(&tmp, mode)?;
        f.write_all(contents)?;
        // Sync before the rename: without it the rename can reach the flash
        // before the contents do, and a power cut leaves an empty file.
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(err(e));
    }
    // Make the rename itself durable. Best effort: not every platform can
    // open a directory to sync it.
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty())
        && let Ok(d) = File::open(dir)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

fn open_with_mode(path: &Path, mode: u32) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    opts.open(path)
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use std::sync::Mutex;

    /// Returns canned output per command line and records every call.
    #[derive(Default)]
    pub struct FakeRunner {
        pub out: HashMap<String, String>,
        pub fail: HashMap<String, String>,
        pub calls: Mutex<Vec<String>>,
    }

    impl FakeRunner {
        pub fn with_out(cmd: &str, out: &str) -> Self {
            let mut f = Self::default();
            f.out.insert(cmd.to_owned(), out.to_owned());
            f
        }

        pub fn failing(cmds: &[(&str, &str)]) -> Self {
            let mut f = Self::default();
            for (cmd, out) in cmds {
                f.fail.insert((*cmd).to_owned(), (*out).to_owned());
            }
            f
        }

        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        pub fn called(&self, cmd: &str) -> bool {
            self.calls().iter().any(|c| c == cmd)
        }
    }

    impl Runner for FakeRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<String, RunError> {
            let key = std::iter::once(program)
                .chain(args.iter().copied())
                .collect::<Vec<_>>()
                .join(" ");
            self.calls.lock().unwrap().push(key.clone());
            if let Some(output) = self.fail.get(&key) {
                return Err(RunError::Failed {
                    program: program.to_owned(),
                    status: "exit status: 1".to_owned(),
                    output: output.clone(),
                });
            }
            Ok(self.out.get(&key).cloned().unwrap_or_default())
        }
    }

    pub fn paths(dir: &Path) -> Paths {
        Paths {
            supplicant_conf: dir.join("wpa_supplicant.conf"),
            hostapd_conf: dir.join("hostapd.conf"),
            dnsmasq_conf: dir.join("dnsmasq-ap.conf"),
            sysfs_net: dir.join("net"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::{FakeRunner, paths};
    use super::*;

    // Captured from the real board.
    const STATUS_CONNECTED: &str = "bssid=fc:ec:da:f1:e7:e0
freq=2462
ssid=Argosity
id=0
mode=station
wpa_state=COMPLETED
ip_address=192.168.1.80
key_mgmt=WPA2-PSK
";

    const SCAN_RESULTS: &str = "bssid / frequency / signal level / flags / ssid
86:25:19:98:5a:b4\t2462\t-69\t[WPA2-PSK-CCMP][ESS]\tDIRECT-eGM2020 Series
fc:ec:da:f1:e7:e0\t2462\t-72\t[WPA2-PSK-CCMP][ESS]\tArgosity
fc:ec:da:f1:ea:a0\t2437\t-77\t[WPA2-PSK-CCMP][ESS]\tArgosity
02:ec:da:f1:e7:e0\t2462\t-72\t[ESS]\tOpenNet
";

    const STATUS_CMD: &str = "wpa_cli -i wlan0 status";
    const SCAN_CMD: &str = "wpa_cli -i wlan0 scan_results";
    const RESTART_CMD: &str = "/etc/init.d/S99wlan0 restart";

    fn client(runner: FakeRunner) -> (Client<FakeRunner>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Client::new(runner, paths(dir.path())), dir)
    }

    fn scan(out: &str) -> Vec<Network> {
        client(FakeRunner::with_out(SCAN_CMD, out))
            .0
            .scan()
            .unwrap()
    }

    fn ssids(nets: &[Network]) -> Vec<&str> {
        nets.iter().map(|n| n.ssid.as_str()).collect()
    }

    #[test]
    fn status_connected() {
        let (c, _dir) = client(FakeRunner::with_out(STATUS_CMD, STATUS_CONNECTED));
        let got = c.status().unwrap();
        assert!(got.is_connected());
        assert_eq!(got.ssid.as_deref(), Some("Argosity"));
        assert_eq!(got.ip, Some("192.168.1.80".parse().unwrap()));
    }

    #[test]
    fn status_scanning_is_not_connected() {
        let out = "ssid=Stale\nwpa_state=SCANNING\n";
        let (c, _dir) = client(FakeRunner::with_out(STATUS_CMD, out));
        let got = c.status().unwrap();
        assert!(!got.is_connected());
        assert_eq!(got.state, Some(WpaState::Scanning));
        assert_eq!(got.ssid, None, "no ssid while scanning");
    }

    #[test]
    fn status_decodes_ssid() {
        let out = "wpa_state=COMPLETED\nssid=Caf\\xc3\\xa9 \\\"1\\\"\n";
        let (c, _dir) = client(FakeRunner::with_out(STATUS_CMD, out));
        assert_eq!(c.status().unwrap().ssid.as_deref(), Some("Café \"1\""));
    }

    #[test]
    fn status_error_propagates() {
        let (c, _dir) = client(FakeRunner::failing(&[(STATUS_CMD, "no such device")]));
        assert!(matches!(c.status(), Err(Error::WpaCli { .. })));
    }

    #[test]
    fn scan_parses_and_dedupes() {
        let nets = scan(SCAN_RESULTS);
        // Argosity is on two APs; the picker lists it once, at the stronger signal.
        assert_eq!(nets.len(), 3, "{nets:?}");
        let argosity: Vec<_> = nets.iter().filter(|n| n.ssid == "Argosity").collect();
        assert_eq!(argosity.len(), 1);
        assert_eq!(argosity[0].signal, -72);
    }

    #[test]
    fn scan_marks_open_networks() {
        for n in scan(SCAN_RESULTS) {
            match n.ssid.as_str() {
                "OpenNet" => assert!(!n.secured),
                "Argosity" => assert!(n.secured),
                _ => {}
            }
        }
    }

    #[test]
    fn scan_skips_hidden_ssids() {
        let out = "header
02:ec:da:f1:e7:e0\t2462\t-72\t[WPA2-PSK-CCMP][ESS]\t
02:ec:da:f1:e7:e1\t2462\t-60\t[WPA2-PSK-CCMP][ESS]\t\\x00\\x00\\x00
02:ec:da:f1:e7:e2\t2462\t-60\t[WPA2-PSK-CCMP][ESS]
fc:ec:da:f1:e7:e0\t2462\t-70\t[WPA2-PSK-CCMP][ESS]\tArgosity
";
        assert_eq!(ssids(&scan(out)), ["Argosity"]);
    }

    #[test]
    fn scan_keeps_ssid_spaces_and_decodes() {
        let out = "header
02:ec:da:f1:e7:e0\t2462\t-50\t[ESS]\t Lead and trail\x20
02:ec:da:f1:e7:e1\t2462\t-60\t[ESS]\tCaf\\xc3\\xa9
02:ec:da:f1:e7:e2\t2462\t-70\t[ESS]\tbad\\xff
";
        assert_eq!(ssids(&scan(out)), [" Lead and trail ", "Café"]);
    }

    #[test]
    fn scan_error_propagates() {
        let (c, _dir) = client(FakeRunner::failing(&[(SCAN_CMD, "no such device")]));
        assert!(c.scan().is_err());
    }

    #[test]
    fn scan_skips_malformed_lines() {
        let out = "header
86:25:19:98:5a:b4\t2462\t-69
86:25:19:98:5a:b5\t2462\tinvalid\t[WPA2-PSK-CCMP][ESS]\tBadSignal
fc:ec:da:f1:e7:e0\t2462\t-72\t[WPA2-PSK-CCMP][ESS]\tArgosity
";
        assert_eq!(ssids(&scan(out)), ["Argosity"]);
    }

    #[test]
    fn scan_orders_ties_by_ssid() {
        let out = "header
fc:ec:da:f1:e7:e0\t2462\t-72\t[WPA2-PSK-CCMP][ESS]\tZebra
02:ec:da:f1:e7:e0\t2462\t-72\t[ESS]\tAlpha
86:25:19:98:5a:b4\t2462\t-69\t[WPA2-PSK-CCMP][ESS]\tBeta
";
        for _ in 0..10 {
            assert_eq!(ssids(&scan(out)), ["Beta", "Alpha", "Zebra"]);
        }
    }

    #[test]
    fn connect_writes_config_and_restarts() {
        let (c, _dir) = client(FakeRunner::default());
        c.connect("HomeNet", "s3cret-pw").unwrap();

        let conf = fs::read_to_string(&c.paths().supplicant_conf).unwrap();
        assert!(conf.contains("ssid=486f6d654e6574"), "{conf}");
        assert!(conf.contains("psk=\"s3cret-pw\""), "{conf}");
        assert!(conf.contains("ctrl_interface="), "{conf}");
        assert_eq!(c.runner.calls(), [RESTART_CMD]);
        assert!(
            !c.paths()
                .supplicant_conf
                .with_extension("conf.tmp")
                .exists()
        );
    }

    #[cfg(unix)]
    #[test]
    fn connect_config_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let (c, _dir) = client(FakeRunner::default());
        c.connect("HomeNet", "s3cret-pw").unwrap();
        let mode = fs::metadata(&c.paths().supplicant_conf)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "mode {mode:o}");
    }

    #[test]
    fn connect_refuses_bad_credentials_without_writing() {
        let (c, _dir) = client(FakeRunner::default());
        fs::write(&c.paths().supplicant_conf, "old").unwrap();
        for (ssid, pw) in [("", "password1"), ("Net", "short"), ("Net", "pass\nword1")] {
            assert!(matches!(c.connect(ssid, pw), Err(Error::Credentials(_))));
        }
        assert_eq!(
            fs::read_to_string(&c.paths().supplicant_conf).unwrap(),
            "old"
        );
        assert!(c.runner.calls().is_empty());
    }

    #[test]
    fn connect_restart_failure_is_reported() {
        let (c, _dir) = client(FakeRunner::failing(&[(RESTART_CMD, "boom")]));
        assert!(matches!(c.connect("Net", ""), Err(Error::Restart(_))));
    }

    #[test]
    fn connect_write_failure_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = paths(dir.path());
        p.supplicant_conf = dir.path().join("missing/wpa_supplicant.conf");
        let c = Client::new(FakeRunner::default(), p);
        assert!(matches!(c.connect("Net", ""), Err(Error::Write { .. })));
        assert!(
            c.runner.calls().is_empty(),
            "no restart after a failed write"
        );
    }

    #[test]
    fn mac_reads_sysfs() {
        let (c, _dir) = client(FakeRunner::default());
        fs::create_dir_all(&c.paths().sysfs_net).unwrap();
        fs::write(c.paths().sysfs_net.join("address"), "54:01:4a:4c:1b:fd\n").unwrap();
        assert_eq!(c.mac().as_deref(), Some("54:01:4a:4c:1b:fd"));
    }

    #[test]
    fn mac_missing_is_none() {
        // Driver not loaded: the portal falls back to a usable AP name and
        // refuses the MAC default password.
        let (c, _dir) = client(FakeRunner::default());
        assert_eq!(c.mac(), None);
    }
}
