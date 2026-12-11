//! A check for a new firmware version, see [`Injection::Check`].

use tr064::Service;

use crate::{Injection, Inner};

impl Inner {
    /// Starts a check for a new version after a call of
    /// `X_AVM-DE_CheckUpdate`, if a test [injected](Injection::Check) one.
    pub(crate) fn start_check(&mut self, service: &Service, action: &str) {
        if action != "X_AVM-DE_CheckUpdate" || !service.matches("UserInterface1") {
            return;
        }
        let check = self.injections.iter().find_map(|i| match i {
            Injection::Check { checking, offered } => Some((*checking, offered.clone())),
            _ => None,
        });
        let Some(check) = check else {
            return;
        };
        let state = "NewX_AVM-DE_UpdateState";
        self.device
            .set_output("UserInterface1", "GetInfo", state, "Started");
        self.check = Some(check);
    }

    /// Moves a running check for a new version on by one request, and sets
    /// what it found once it is done.
    pub(crate) fn advance_check(&mut self) {
        let Some((checking, offered)) = &mut self.check else {
            return;
        };
        if *checking > 0 {
            *checking -= 1;
            return;
        }
        let offered = offered.take();
        self.check = None;
        let ui = "UserInterface1";
        let (state, flag) = if offered.is_some() {
            ("UpdateAvailable", "1")
        } else {
            ("NoUpdate", "0")
        };
        let device = &mut self.device;
        device.set_output(ui, "GetInfo", "NewX_AVM-DE_UpdateState", state);
        device.set_output(ui, "GetInfo", "NewUpgradeAvailable", flag);
        device.set_output(
            ui,
            "GetInfo",
            "NewX_AVM-DE_Version",
            &offered.unwrap_or_default(),
        );
    }
}
