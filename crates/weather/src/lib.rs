//! The weather forecast from Open-Meteo, in the form the panel reads.

use std::io::Read;
use std::time::Duration;

use jiff::Zoned;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use serde::Deserialize;
use upnext_config::TemperatureUnit;

/// The production Open-Meteo forecast endpoint.
pub const OPEN_METEO_URL: &str = "https://api.open-meteo.com/v1/forecast";

/// The longest response body that is read. A forecast is about 6KB; the cap
/// keeps a misbehaving upstream from filling the board's memory.
const MAX_BODY: u64 = 4 << 20;

/// The request timeout of [`Client::new`]. The fetch is in the refresh loop,
/// and a hung request would hold the next refresh.
const TIMEOUT: Duration = Duration::from_secs(15);

/// A WMO weather code.
pub type WmoCode = u8;

/// The current observation.
#[derive(Debug, Clone, PartialEq)]
pub struct Conditions {
    pub time: Zoned,
    /// In the configured unit.
    pub temp: f64,
    pub code: WmoCode,
    pub is_day: bool,
}

/// One hourly forecast sample.
#[derive(Debug, Clone, PartialEq)]
pub struct HourPoint {
    pub time: Zoned,
    pub temp: f64,
    /// 0–100.
    pub precip_prob: u8,
    pub code: WmoCode,
}

/// One daily forecast summary.
#[derive(Debug, Clone, PartialEq)]
pub struct DayPoint {
    pub date: Date,
    pub hi: f64,
    pub lo: f64,
    /// 0–100.
    pub precip_prob: u8,
    pub code: WmoCode,
}

/// The normalized forecast.
#[derive(Debug, Clone, PartialEq)]
pub struct Weather {
    pub current: Conditions,
    pub hourly: Vec<HourPoint>,
    pub daily: Vec<DayPoint>,
}

/// A failure to fetch or parse the forecast.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("parse open-meteo")]
    Json(#[source] serde_json::Error),
    #[error("open-meteo response has no hourly data")]
    NoHourly,
    #[error("open-meteo response: field {field:?} has {got} entries, time has {want}")]
    Length {
        field: &'static str,
        got: usize,
        want: usize,
    },
    #[error("open-meteo {what}: malformed timestamp {value:?}")]
    Timestamp {
        what: String,
        value: String,
        #[source]
        source: jiff::Error,
    },
    #[error("weather fetch")]
    Http(#[source] Box<ureq::Error>),
    #[error("weather fetch: open-meteo status {status}")]
    Status { status: u16 },
    #[error("weather fetch: read body")]
    Read(#[source] std::io::Error),
}

// Open-Meteo sends `null` for a sample it has no value for (the end of the
// forecast range, for example). Each element is an `Option` so one gap does
// not reject the whole forecast; a gap reads as zero, as in the Go version.

#[derive(Deserialize, Default)]
#[serde(default)]
struct OmResponse {
    current: OmCurrent,
    hourly: OmHourly,
    daily: OmDaily,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OmCurrent {
    time: String,
    temperature_2m: Option<f64>,
    weather_code: Option<WmoCode>,
    is_day: Option<u8>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OmHourly {
    time: Vec<String>,
    temperature_2m: Vec<Option<f64>>,
    precipitation_probability: Vec<Option<u8>>,
    weather_code: Vec<Option<WmoCode>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OmDaily {
    time: Vec<String>,
    temperature_2m_max: Vec<Option<f64>>,
    temperature_2m_min: Vec<Option<f64>>,
    precipitation_probability_max: Vec<Option<u8>>,
    weather_code: Vec<Option<WmoCode>>,
}

/// Checks that a sibling array matches its time array. An empty array is
/// accepted (the field was not requested); any other length must match.
fn check_len<T>(field: &'static str, values: &[T], want: usize) -> Result<(), Error> {
    let got = values.len();
    if got != 0 && got != want {
        return Err(Error::Length { field, got, want });
    }
    Ok(())
}

/// The element at `i`, or the default when the array is empty or the
/// element is `null`.
fn at<T: Copy + Default>(values: &[Option<T>], i: usize) -> T {
    values.get(i).copied().flatten().unwrap_or_default()
}

/// Parses a local-naive timestamp (`2026-08-25T16:30` or `2026-08-25`) in `tz`.
fn parse_local(what: impl FnOnce() -> String, s: &str, tz: &TimeZone) -> Result<Zoned, Error> {
    s.parse::<DateTime>()
        .and_then(|dt| dt.to_zoned(tz.clone()))
        .map_err(|source| Error::Timestamp {
            what: what(),
            value: s.to_owned(),
            source,
        })
}

/// Normalizes an Open-Meteo response. Its timestamps are local-naive (no zone
/// suffix), so they are read in `tz`, the zone the request asked for.
pub fn parse_open_meteo(body: &[u8], tz: &TimeZone) -> Result<Weather, Error> {
    let r: OmResponse = serde_json::from_slice(body).map_err(Error::Json)?;
    let (h, d) = (&r.hourly, &r.daily);
    if h.time.is_empty() {
        return Err(Error::NoHourly);
    }

    let n = h.time.len();
    check_len("temperature_2m", &h.temperature_2m, n)?;
    check_len("precipitation_probability", &h.precipitation_probability, n)?;
    check_len("weather_code", &h.weather_code, n)?;
    let n = d.time.len();
    check_len("temperature_2m_max", &d.temperature_2m_max, n)?;
    check_len("temperature_2m_min", &d.temperature_2m_min, n)?;
    check_len(
        "precipitation_probability_max",
        &d.precipitation_probability_max,
        n,
    )?;
    check_len("weather_code", &d.weather_code, n)?;

    let current = Conditions {
        time: parse_local(|| "current time".into(), &r.current.time, tz)?,
        temp: r.current.temperature_2m.unwrap_or_default(),
        code: r.current.weather_code.unwrap_or_default(),
        is_day: r.current.is_day == Some(1),
    };

    let hourly = h
        .time
        .iter()
        .enumerate()
        .map(|(i, ts)| {
            Ok(HourPoint {
                time: parse_local(|| format!("hourly time[{i}]"), ts, tz)?,
                temp: at(&h.temperature_2m, i),
                precip_prob: at(&h.precipitation_probability, i),
                code: at(&h.weather_code, i),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;

    let daily = d
        .time
        .iter()
        .enumerate()
        .map(|(i, ts)| {
            let date = ts.parse::<Date>().map_err(|source| Error::Timestamp {
                what: format!("daily time[{i}]"),
                value: ts.clone(),
                source,
            })?;
            Ok(DayPoint {
                date,
                hi: at(&d.temperature_2m_max, i),
                lo: at(&d.temperature_2m_min, i),
                precip_prob: at(&d.precipitation_probability_max, i),
                code: at(&d.weather_code, i),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;

    Ok(Weather {
        current,
        hourly,
        daily,
    })
}

/// Where and how to ask for a forecast.
#[derive(Debug, Clone, PartialEq)]
pub struct Query<'a> {
    pub latitude: f64,
    pub longitude: f64,
    pub unit: TemperatureUnit,
    /// The IANA name sent to Open-Meteo; its timestamps come back in it.
    pub timezone: &'a str,
}

impl<'a> Query<'a> {
    /// The query for the configured location and unit.
    pub fn from_config(c: &'a upnext_config::Config) -> Self {
        Query {
            latitude: c.location.latitude,
            longitude: c.location.longitude,
            unit: c.units.temperature,
            timezone: &c.location.timezone,
        }
    }
}

/// Fetches forecasts from Open-Meteo.
#[derive(Debug, Clone)]
pub struct Client {
    agent: ureq::Agent,
    base_url: String,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    /// A client for the production endpoint, with a request timeout.
    pub fn new() -> Self {
        Self::with_base_url(OPEN_METEO_URL)
    }

    /// A client for another endpoint (a test server).
    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Client {
            agent: ureq::AgentBuilder::new().timeout(TIMEOUT).build(),
            base_url: base_url.into(),
        }
    }

    /// Fetches the seven-day forecast. Timestamps are read in `tz`, which
    /// should be the zone named in `q.timezone`.
    pub fn fetch(&self, q: &Query<'_>, tz: &TimeZone) -> Result<Weather, Error> {
        let resp = self
            .agent
            .get(&self.base_url)
            .query("latitude", &q.latitude.to_string())
            .query("longitude", &q.longitude.to_string())
            .query("current", "temperature_2m,weather_code,is_day")
            .query(
                "hourly",
                "temperature_2m,precipitation_probability,weather_code",
            )
            .query(
                "daily",
                "temperature_2m_max,temperature_2m_min,precipitation_probability_max,weather_code",
            )
            .query("temperature_unit", q.unit.as_str())
            .query("timezone", q.timezone)
            .query("forecast_days", "7")
            .call()
            .map_err(|e| match e {
                ureq::Error::Status(status, _) => Error::Status { status },
                e => Error::Http(Box::new(e)),
            })?;

        let mut body = Vec::new();
        resp.into_reader()
            .take(MAX_BODY)
            .read_to_end(&mut body)
            .map_err(Error::Read)?;
        parse_open_meteo(&body, tz)
    }
}

/// Fetches the forecast for the configured location from Open-Meteo.
pub fn fetch(c: &upnext_config::Config) -> Result<Weather, Error> {
    Client::new().fetch(&Query::from_config(c), &c.time_zone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    fn fixture() -> Vec<u8> {
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/openmeteo.json"
        ))
        .expect("read fixture")
    }

    fn utc_at(y: i16, mo: i8, d: i8, h: i8) -> Zoned {
        date(y, mo, d)
            .at(h, 0, 0, 0)
            .to_zoned(TimeZone::UTC)
            .unwrap()
    }

    #[test]
    fn parses_fixture() {
        let w = parse_open_meteo(&fixture(), &TimeZone::UTC).unwrap();
        assert_ne!(w.current.temp, 0.0);
        assert!(!w.hourly.is_empty());
        assert_eq!(w.daily.len(), 7);
        // The chart depends on chronological order.
        for pair in w.hourly.windows(2) {
            assert!(
                pair[1].time > pair[0].time,
                "{:?} then {:?}",
                pair[0].time,
                pair[1].time
            );
        }
        for d in &w.daily {
            assert!(d.hi >= d.lo, "{d:?}");
        }

        // Pin indices to fixture values to catch off-by-one bugs.
        let hour = |time, temp| HourPoint {
            time,
            temp,
            precip_prob: 1,
            code: 0,
        };
        assert_eq!(w.hourly[1], hour(utc_at(2026, 8, 25, 1), 66.3));
        assert_eq!(w.hourly[5], hour(utc_at(2026, 8, 25, 5), 65.8));
        assert_eq!(
            w.daily[1],
            DayPoint {
                date: date(2026, 8, 26),
                hi: 90.9,
                lo: 70.3,
                precip_prob: 8,
                code: 3,
            }
        );
        assert_eq!(
            w.daily[2],
            DayPoint {
                date: date(2026, 8, 27),
                hi: 90.9,
                lo: 64.6,
                precip_prob: 1,
                code: 3,
            }
        );
        assert_eq!(w.current.code, 2);
        assert!(w.current.is_day);
    }

    #[test]
    fn reads_timestamps_in_the_given_zone() {
        let tz = TimeZone::get("America/Chicago").unwrap();
        let w = parse_open_meteo(&fixture(), &tz).unwrap();
        assert_eq!(w.hourly[1].time.time_zone(), &tz);
        assert_eq!(
            w.hourly[1].time.datetime(),
            date(2026, 8, 25).at(1, 0, 0, 0)
        );
        assert_eq!(
            w.current.time.datetime(),
            date(2026, 8, 25).at(16, 30, 0, 0)
        );
    }

    #[test]
    fn rejects_garbage() {
        let err = parse_open_meteo(br#"{"nope":true}"#, &TimeZone::UTC).unwrap_err();
        assert!(matches!(err, Error::NoHourly), "{err:?}");
        let err = parse_open_meteo(b"not json", &TimeZone::UTC).unwrap_err();
        assert!(matches!(err, Error::Json(_)), "{err:?}");
    }

    #[test]
    fn rejects_short_sibling_array() {
        let body = br#"{
            "current":{"time":"2026-08-25T16:30","temperature_2m":87.0,"weather_code":2,"is_day":1},
            "hourly":{
                "time":["2026-08-25T00:00","2026-08-25T01:00"],
                "temperature_2m":[66.4],
                "precipitation_probability":[0,1],
                "weather_code":[0,0]
            },
            "daily":{"time":["2026-08-25"],"temperature_2m_max":[87.0],
                "temperature_2m_min":[65.4],"precipitation_probability_max":[6],"weather_code":[3]}
        }"#;
        let err = parse_open_meteo(body, &TimeZone::UTC).unwrap_err();
        assert_eq!(
            err.to_string(),
            r#"open-meteo response: field "temperature_2m" has 1 entries, time has 2"#
        );
    }

    #[test]
    fn rejects_malformed_timestamp() {
        let body = br#"{
            "current":{"time":"2026-08-25T16:30","temperature_2m":87.0,"weather_code":2,"is_day":1},
            "hourly":{"time":["not-a-timestamp"],"temperature_2m":[66.4],
                "precipitation_probability":[0],"weather_code":[0]},
            "daily":{"time":["2026-08-25"]}
        }"#;
        let err = parse_open_meteo(body, &TimeZone::UTC).unwrap_err();
        assert!(matches!(err, Error::Timestamp { .. }), "{err:?}");
    }

    #[test]
    fn null_samples_read_as_zero() {
        let body = br#"{
            "current":{"time":"2026-08-25T16:30","temperature_2m":87.0,"weather_code":2,"is_day":0},
            "hourly":{"time":["2026-08-25T00:00","2026-08-25T01:00"],
                "temperature_2m":[66.4,null],"precipitation_probability":[null,5],
                "weather_code":[0,null]},
            "daily":{"time":["2026-08-25"],"temperature_2m_max":[null]}
        }"#;
        let w = parse_open_meteo(body, &TimeZone::UTC).unwrap();
        assert_eq!(w.hourly[0].precip_prob, 0);
        assert_eq!(w.hourly[1].temp, 0.0);
        assert_eq!(w.hourly[1].precip_prob, 5);
        assert_eq!(w.daily[0].hi, 0.0);
        assert!(!w.current.is_day);
    }

    /// Serves one HTTP response on 127.0.0.1 and returns the request line.
    fn serve_once(status: &'static str, body: Vec<u8>) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/forecast", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
            request_line
        });
        (url, handle)
    }

    fn query(tz: &str) -> Query<'_> {
        Query {
            latitude: 38.564793,
            longitude: -92.15559,
            unit: TemperatureUnit::Celsius,
            timezone: tz,
        }
    }

    #[test]
    fn fetch_sends_query_and_parses() {
        let (url, server) = serve_once("200 OK", fixture());
        let w = Client::with_base_url(url)
            .fetch(&query("America/Chicago"), &TimeZone::UTC)
            .unwrap();
        assert_eq!(w.daily.len(), 7);
        let req = server.join().unwrap();
        assert!(req.starts_with("GET /v1/forecast?"), "{req}");
        for want in [
            "latitude=38.564793",
            "longitude=-92.15559",
            "temperature_unit=celsius",
            "timezone=America%2FChicago",
            "forecast_days=7",
        ] {
            assert!(req.contains(want), "{want} not in {req}");
        }
    }

    #[test]
    fn fetch_reports_status() {
        let (url, server) = serve_once("503 Service Unavailable", b"{}".to_vec());
        let err = Client::with_base_url(url)
            .fetch(&query("UTC"), &TimeZone::UTC)
            .unwrap_err();
        server.join().unwrap();
        assert!(matches!(err, Error::Status { status: 503 }), "{err:?}");
    }
}
