//! The configuration portal, served on `:80` in AP mode and on the LAN.
//!
//! It is also the captive portal: an OS connectivity probe gets the settings
//! page itself (or the login page), which is what opens a phone's "sign in to
//! network" sheet. Login is a session cookie, not Basic auth, because a sheet
//! does not show a Basic-auth prompt. A POST that carries `device_password`
//! logs in and does the action in one step.
//!
//! The portal runs in the dashboard process. It reaches the dashboard only
//! through [`ConfigStore`], [`WifiControl`] and [`GoogleLinker`], so a save
//! swaps the config in place and tests use fakes.

mod auth;
mod handlers;
mod http;
mod render;
mod sample;
mod server;
mod system;

pub use auth::{SESSION_COOKIE, check_password, hash_password};
pub use http::{MAX_BODY_BYTES, Method, Request, Response};
pub use server::{
    Builder, ConfigStore, GoogleCalendar, GoogleLinker, Listener, PORTAL_URL, PairingCode,
    PendingPairing, Server, WifiControl,
};
pub use system::{
    BRIGHTNESS_PATH, ETC_HOSTNAME_PATH, PROC_HOSTNAME_PATH, SystemPaths, apply_brightness,
    apply_hostname,
};

/// The error type of the dashboard's side of the traits.
pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Errors of this crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot read random bytes for the session secret")]
    Entropy(#[source] getrandom::Error),
    #[error("listen on {addr}")]
    Bind {
        addr: String,
        #[source]
        source: BoxError,
    },
    #[error("write {}", path.display())]
    Write {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[cfg(test)]
mod tests;
