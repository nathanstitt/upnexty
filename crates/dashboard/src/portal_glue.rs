//! The dashboard's side of the portal's traits.

use std::sync::Arc;

use upnext_calendar::Fetcher;
use upnext_config::Config;
use upnext_googleauth::DeviceFlow;
use upnext_portal::{
    BoxError, ConfigStore, GoogleCalendar, GoogleLinker, PairingCode, PendingPairing,
};

use crate::google::Linker;
use crate::store::Store;

impl ConfigStore for Store {
    fn config(&self) -> Arc<Config> {
        Store::config(self)
    }

    fn update(&self, mutate: &mut dyn FnMut(&mut Config)) -> Result<(), upnext_config::Error> {
        Store::update(self, |c| {
            mutate(c);
            Ok(())
        })
    }

    fn refetch_calendars(&self) {
        Store::refetch_calendars(self);
    }

    fn request_render(&self) {
        Store::request_render(self);
    }
}

/// The portal's Google operations, over the linker that the calendar fetch
/// also uses.
pub struct PortalGoogle {
    pub linker: Arc<Linker>,
    /// Short timeouts: the portal waits on this while a page loads.
    pub fetcher: Fetcher,
}

struct Pending {
    flow: DeviceFlow,
    linker: Arc<Linker>,
}

impl PendingPairing for Pending {
    fn wait(self: Box<Self>) -> Result<String, BoxError> {
        let token = self.flow.wait()?;
        // The account was just connected: a backoff set by the fetch loop
        // no longer applies.
        self.linker.clear(&token.account);
        Ok(token.account)
    }
}

impl GoogleLinker for PortalGoogle {
    fn start_device_flow(&self) -> Result<(PairingCode, Box<dyn PendingPairing>), BoxError> {
        let flow = self.linker.store().connect()?;
        let code = PairingCode {
            user_code: flow.user_code().to_owned(),
            verification_url: flow.verification_url().to_owned(),
        };
        let pending = Pending {
            flow,
            linker: Arc::clone(&self.linker),
        };
        Ok((code, Box::new(pending)))
    }

    fn calendars(&self, account: &str) -> Result<Vec<GoogleCalendar>, BoxError> {
        let cals = self.fetcher.list_google_calendars(&*self.linker, account)?;
        Ok(cals
            .into_iter()
            .map(|c| GoogleCalendar {
                id: c.id,
                name: c.name,
                color: c.color,
                primary: c.primary,
            })
            .collect())
    }

    fn accounts(&self) -> Result<Vec<String>, BoxError> {
        Ok(self.linker.store().accounts()?)
    }

    fn disconnect(&self, account: &str) -> Result<(), BoxError> {
        self.linker.clear(account);
        Ok(self.linker.store().delete(account)?)
    }
}
