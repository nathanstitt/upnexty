//! A short inspirational line for the end-of-day panel, from zenquotes.io.
//!
//! The fetch is on demand, not on a timer: the quote shows only after the
//! day's last event, a few hours out of twenty-four, so a periodic refresh
//! would spend most of its requests on a screen nobody reads. The client keeps
//! the last good quote, so the panel shows the same line when the network is
//! down.

use std::io::Read;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::Deserialize;

/// The production endpoint.
pub const API_URL: &str = "https://zenquotes.io/api/random";

/// Short, because a hung request must not hold up the caller.
const TIMEOUT: Duration = Duration::from_secs(8);

/// The response is two short strings. The cap keeps a misbehaving upstream
/// from streaming into a 466MB board.
const MAX_BODY: u64 = 64 << 10;

/// One line and its attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    /// Never empty.
    pub text: String,
    pub author: String,
}

/// A failed fetch.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("quote fetch")]
    Http(#[source] Box<ureq::Error>),
    #[error("quote: status {status}")]
    Status { status: u16 },
    #[error("quote: read body")]
    Read(#[source] std::io::Error),
    #[error("quote: parse response")]
    Json(#[source] serde_json::Error),
    #[error("quote: empty response")]
    Empty,
}

/// zenquotes returns an array of one: `[{"q":"...","a":"...","h":"..."}]`.
#[derive(Deserialize)]
struct ZenQuote {
    #[serde(default)]
    q: String,
    #[serde(default)]
    a: String,
}

/// Fetches quotes on demand and remembers the last good one.
#[derive(Debug)]
pub struct Client {
    agent: ureq::Agent,
    url: String,
    last: Mutex<Option<Quote>>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    /// A client for zenquotes.io.
    pub fn new() -> Self {
        Self::with_url(API_URL)
    }

    /// A client for another endpoint (a test server).
    pub fn with_url(url: impl Into<String>) -> Self {
        Client {
            agent: ureq::AgentBuilder::new().timeout(TIMEOUT).build(),
            url: url.into(),
            last: Mutex::new(None),
        }
    }

    /// Fetches a fresh quote and caches it. On failure the cache keeps the
    /// last good quote, which [`Client::last`] returns.
    pub fn refresh(&self) -> Result<Quote, Error> {
        let q = self.fetch()?;
        *self.lock() = Some(q.clone());
        Ok(q)
    }

    /// The cached quote, without a fetch.
    pub fn last(&self) -> Option<Quote> {
        self.lock().clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Quote>> {
        // The guarded value is a plain Option; a panic elsewhere cannot leave
        // it half-written.
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fetch(&self) -> Result<Quote, Error> {
        let resp = self.agent.get(&self.url).call().map_err(|e| match e {
            ureq::Error::Status(status, _) => Error::Status { status },
            e => Error::Http(Box::new(e)),
        })?;
        let mut body = Vec::new();
        resp.into_reader()
            .take(MAX_BODY)
            .read_to_end(&mut body)
            .map_err(Error::Read)?;
        parse(&body)
    }
}

fn parse(body: &[u8]) -> Result<Quote, Error> {
    let arr: Vec<ZenQuote> = serde_json::from_slice(body).map_err(Error::Json)?;
    let first = arr.into_iter().next().ok_or(Error::Empty)?;
    let text = first.q.trim();
    if text.is_empty() {
        return Err(Error::Empty);
    }
    Ok(Quote {
        text: text.to_owned(),
        author: first.a.trim().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    /// Serves the responses in order, one per connection, on 127.0.0.1.
    fn serve(responses: Vec<(&'static str, &'static str)>) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/random", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap() > 2 {
                    line.clear();
                }
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (url, handle)
    }

    fn quote(text: &str, author: &str) -> Quote {
        Quote {
            text: text.into(),
            author: author.into(),
        }
    }

    #[test]
    fn refresh_parses_and_trims() {
        let (url, server) = serve(vec![(
            "200 OK",
            r#"[{"q":"  Be here now. ","a":" Ram Dass\n","h":"<b>x</b>"}]"#,
        )]);
        let c = Client::with_url(url);
        assert_eq!(c.last(), None);
        assert_eq!(c.refresh().unwrap(), quote("Be here now.", "Ram Dass"));
        assert_eq!(c.last(), Some(quote("Be here now.", "Ram Dass")));
        server.join().unwrap();
    }

    #[test]
    fn failure_keeps_last_good_quote() {
        let (url, server) = serve(vec![
            ("200 OK", r#"[{"q":"First.","a":"A"}]"#),
            ("500 Internal Server Error", "oops"),
            ("200 OK", "not json"),
            ("200 OK", "[]"),
            ("200 OK", r#"[{"q":"   ","a":"B"}]"#),
        ]);
        let c = Client::with_url(url);
        c.refresh().unwrap();

        let err = c.refresh().unwrap_err();
        assert!(matches!(err, Error::Status { status: 500 }), "{err:?}");
        let err = c.refresh().unwrap_err();
        assert!(matches!(err, Error::Json(_)), "{err:?}");
        let err = c.refresh().unwrap_err();
        assert!(matches!(err, Error::Empty), "{err:?}");
        let err = c.refresh().unwrap_err();
        assert!(matches!(err, Error::Empty), "{err:?}");

        assert_eq!(c.last(), Some(quote("First.", "A")));
        server.join().unwrap();
    }

    #[test]
    fn network_error_before_any_quote() {
        // Bind then drop, so the port refuses connections.
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let c = Client::with_url(format!("http://{addr}/api/random"));
        let err = c.refresh().unwrap_err();
        assert!(matches!(err, Error::Http(_)), "{err:?}");
        assert_eq!(c.last(), None);
    }
}
