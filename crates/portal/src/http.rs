//! The request and response types the handler works on, independent of the
//! HTTP server, so tests call [`crate::Server::handle`] without a socket.

/// The largest request body read. Every form on the settings page is a few
/// hundred bytes; the cap keeps a client from filling the board's RAM.
pub const MAX_BODY_BYTES: usize = 64 * 1024;

/// The request methods the portal tells apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
    Other(String),
}

impl Method {
    pub fn parse(s: &str) -> Self {
        match s {
            "GET" => Self::Get,
            "HEAD" => Self::Head,
            "POST" => Self::Post,
            other => Self::Other(other.to_owned()),
        }
    }
}

/// An HTTP request with its body already read.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    /// The path without the query, for example `/save/wifi`.
    pub path: String,
    /// The raw query string, without `?`.
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// A request for `url`, which may carry a query.
    pub fn new(method: Method, url: &str) -> Self {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        Self {
            method,
            path: path.to_owned(),
            query: query.to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// Sets a form body and its content type.
    #[must_use]
    pub fn with_form(self, body: &str) -> Self {
        let mut r = self.with_header("Content-Type", "application/x-www-form-urlencoded");
        r.body = body.as_bytes().to_vec();
        r
    }

    /// The values of a header, case-insensitively.
    pub fn header_values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The value of a cookie.
    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.header_values("cookie")
            .flat_map(|v| v.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.trim_matches('"'))
    }

    /// The decoded form body. A body that is not
    /// `application/x-www-form-urlencoded` is an empty form, as in Go.
    pub(crate) fn form(&self) -> Result<Form, FormError> {
        let urlencoded = self.header_values("content-type").next().is_some_and(|ct| {
            ct.split(';').next().is_some_and(|m| {
                m.trim()
                    .eq_ignore_ascii_case("application/x-www-form-urlencoded")
            })
        });
        if !urlencoded {
            return Ok(Form::default());
        }
        let body = std::str::from_utf8(&self.body).map_err(|_| FormError)?;
        Form::parse(body)
    }

    /// The decoded query. A malformed query is an empty one: only
    /// `/sample.ical` reads it, and it falls back to the usual fixture.
    pub(crate) fn query(&self) -> Form {
        Form::parse(&self.query).unwrap_or_default()
    }
}

/// An HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub(crate) fn new(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".to_owned(), content_type.to_owned())],
            body: body.into(),
        }
    }

    pub(crate) fn html(status: u16, body: String) -> Self {
        Self::new(status, "text/html; charset=utf-8", body)
    }

    pub(crate) fn text(status: u16, body: &str) -> Self {
        Self::new(status, "text/plain; charset=utf-8", body)
    }

    /// A 303 to `location`, which must be a local path (see
    /// [`crate::server::local_path`]).
    pub(crate) fn see_other(location: &str) -> Self {
        let mut r = Self::text(303, "");
        r.headers.push(("Location".to_owned(), location.to_owned()));
        r
    }

    pub(crate) fn with_header(mut self, name: &str, value: String) -> Self {
        self.headers.push((name.to_owned(), value));
        self
    }

    /// The first value of a header, case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The body as text, for tests and logs.
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A form or query with a malformed escape, or a body that is not UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FormError;

/// Decoded `application/x-www-form-urlencoded` pairs, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Form(Vec<(String, String)>);

impl Form {
    pub(crate) fn parse(s: &str) -> Result<Self, FormError> {
        let mut pairs = Vec::new();
        for part in s.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            pairs.push((decode(k)?, decode(v)?));
        }
        Ok(Self(pairs))
    }

    /// The first value for `key`, or "" (Go's `FormValue`).
    pub(crate) fn get(&self, key: &str) -> &str {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map_or("", |(_, v)| v.as_str())
    }

    /// Every value for `key`, in order.
    pub(crate) fn all(&self, key: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    pub(crate) fn has(&self, key: &str) -> bool {
        self.0.iter().any(|(k, v)| k == key && !v.is_empty())
    }
}

/// Percent-decodes one component, with `+` as a space.
fn decode(s: &str) -> Result<String, FormError> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hi = bytes.get(i + 1).and_then(|b| (*b as char).to_digit(16));
                let lo = bytes.get(i + 2).and_then(|b| (*b as char).to_digit(16));
                let (Some(hi), Some(lo)) = (hi, lo) else {
                    return Err(FormError);
                };
                out.push(u8::try_from(hi * 16 + lo).expect("two hex digits fit a byte"));
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).map_err(|_| FormError)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_decodes_escapes_and_repeats() {
        let f = Form::parse("name=A+b&url=https%3A%2F%2Fx&name=&flag").unwrap();
        assert_eq!(f.get("name"), "A b");
        assert_eq!(f.all("name"), ["A b", ""]);
        assert_eq!(f.get("url"), "https://x");
        assert_eq!(f.get("missing"), "");
        assert!(!f.has("flag"));
    }

    #[test]
    fn form_rejects_bad_escape() {
        assert_eq!(Form::parse("a=%zz"), Err(FormError));
        assert_eq!(Form::parse("a=%4"), Err(FormError));
    }

    #[test]
    fn form_needs_urlencoded_content_type() {
        let mut r = Request::new(Method::Post, "/x");
        r.body = b"a=b".to_vec();
        assert_eq!(r.form().unwrap(), Form::default());
        let r = Request::new(Method::Post, "/x").with_form("a=b");
        assert_eq!(r.form().unwrap().get("a"), "b");
    }

    #[test]
    fn cookie_is_found_among_others() {
        let r =
            Request::new(Method::Get, "/").with_header("Cookie", "a=1; upnext_session=abc ; b=2");
        assert_eq!(r.cookie("upnext_session"), Some("abc"));
        assert_eq!(r.cookie("c"), None);
    }

    #[test]
    fn url_splits_query() {
        let r = Request::new(Method::Get, "/sample.ical?state=done");
        assert_eq!(r.path, "/sample.ical");
        assert_eq!(r.query().get("state"), "done");
    }
}
