//! The two HTTP shapes this crate sends, with a capped response read.

use std::io::Read;

use crate::Cause;

/// Google's replies here are hundreds of bytes. The cap stops a captive
/// portal or a proxy with a large page from filling a 512MB board.
const MAX_BODY: u64 = 1 << 20;

/// A response of any status. ureq returns 4xx/5xx as errors; this crate needs
/// the body of those too, because Google puts the OAuth error in it.
pub(crate) struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

pub(crate) fn post_form(
    agent: &ureq::Agent,
    url: &str,
    form: &[(&str, &str)],
) -> Result<Response, Cause> {
    read(agent.post(url).send_form(form))
}

pub(crate) fn get_bearer(agent: &ureq::Agent, url: &str, token: &str) -> Result<Response, Cause> {
    read(
        agent
            .get(url)
            .set("Authorization", &format!("Bearer {token}"))
            .call(),
    )
}

fn read(result: Result<ureq::Response, ureq::Error>) -> Result<Response, Cause> {
    let resp = match result {
        Ok(resp) | Err(ureq::Error::Status(_, resp)) => resp,
        Err(ureq::Error::Transport(t)) => return Err(Box::new(t)),
    };
    let status = resp.status();
    let mut body = Vec::new();
    resp.into_reader().take(MAX_BODY).read_to_end(&mut body)?;
    Ok(Response { status, body })
}
