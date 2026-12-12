//! A firmware update, see [`Injection::Update`].

use tr064::Service;

use crate::device::Device;
use crate::web::Web;
use crate::{Fixture, Injection, Inner};

/// A firmware update that is running, see [`Injection::Update`].
#[derive(Debug, Clone)]
pub(crate) struct Pending {
    installed: Option<String>,
    installing: u32,
    down: u32,
    error: bool,
    serial: Option<String>,
    model: Option<String>,
    certificate: bool,
    fixture: Option<String>,
}

impl Inner {
    /// Starts a firmware update after a call of `X_AVM-DE_DoUpdate`, if a
    /// test [injected](Injection::Update) one, and answers `Started`.
    pub(crate) fn start_update(
        &mut self,
        service: &Service,
        action: &str,
        out: &mut [(String, String)],
    ) {
        if action != "X_AVM-DE_DoUpdate" || !service.matches("UserInterface1") {
            return;
        }
        let update = self
            .injections
            .iter()
            .find(|i| matches!(i, Injection::Update { .. }));
        let Some(Injection::Update {
            installed,
            installing,
            down,
            error,
            serial,
            model,
            certificate,
            state: reported,
            fixture,
        }) = update.cloned()
        else {
            return;
        };
        let update = Pending {
            installed,
            installing,
            down,
            error,
            serial,
            model,
            certificate,
            fixture,
        };
        let reported = reported.as_deref().unwrap_or("Started");
        let state = "NewX_AVM-DE_UpdateState";
        self.device
            .set_output("UserInterface1", "GetInfo", state, reported);
        for (name, value) in out.iter_mut() {
            if name == state {
                reported.clone_into(value);
            }
        }
        self.update = Some(update);
    }

    /// Moves a running firmware update on by one request. Returns whether
    /// the request breaks off, because the device restarts.
    pub(crate) fn advance_update(&mut self) -> bool {
        let Some(update) = &mut self.update else {
            return false;
        };
        if update.installing > 0 {
            update.installing -= 1;
            return false;
        }
        if update.error {
            self.device.set_output(
                "UserInterface1",
                "GetInfo",
                "NewX_AVM-DE_UpdateState",
                "Error",
            );
            self.update = None;
            return false;
        }
        // The device restarts with its new certificate, so connections
        // after the restart see it.
        if std::mem::take(&mut update.certificate)
            && let Some(certificate) = &self.certificate
        {
            certificate.renew();
        }
        if update.down > 0 {
            update.down -= 1;
            return true;
        }
        let update = update.clone();
        self.update = None;
        self.finish_update(update);
        false
    }

    /// The state after the restart of a firmware update: `installed` is the
    /// new version, or `None` if the update failed. With `fixture`, the
    /// device comes back as that bundled fixture. With `serial` or `model`,
    /// another device came back.
    fn finish_update(&mut self, update: Pending) {
        let Pending {
            installed,
            serial,
            model,
            fixture,
            ..
        } = update;
        // Sim::inject checked that the fixture loads. The device comes back
        // as the fixture of the new firmware, which already holds its state.
        let swapped = fixture.and_then(|name| Fixture::bundled(&name).ok());
        let replaced = swapped.is_some();
        if let Some(fixture) = swapped {
            self.web = Web::new(&fixture.pages);
            self.device = Device::new(fixture);
        }
        let device = &mut self.device;
        if let Some(serial) = serial {
            let _ = device.set_output("DeviceInfo1", "GetInfo", "NewSerialNumber", &serial);
        }
        if let Some(model) = model {
            let _ = device.set_output("DeviceInfo1", "GetInfo", "NewModelName", &model);
        }
        let old = device
            .state("DeviceInfo1", "SoftwareVersion")
            .unwrap_or_default()
            .to_owned();
        let _ = device.set_output("DeviceInfo1", "GetInfo", "NewUpTime", "0");
        if replaced {
            return;
        }
        let ui = "UserInterface1";
        let extended = "X_AVM-DE_GetInfo";
        let Some(installed) = installed else {
            let _ = device.set_output(ui, "GetInfo", "NewX_AVM-DE_UpdateState", "Stopped");
            let _ = device.set_output(ui, extended, "NewX_AVM-DE_UpdateSuccessful", "failed");
            return;
        };
        let outputs = [
            (
                "DeviceInfo1",
                "GetInfo",
                "NewSoftwareVersion",
                installed.as_str(),
            ),
            (ui, "GetInfo", "NewUpgradeAvailable", "0"),
            (ui, "GetInfo", "NewX_AVM-DE_UpdateState", "NoUpdate"),
            (ui, "GetInfo", "NewX_AVM-DE_Version", ""),
            (
                ui,
                extended,
                "NewX_AVM-DE_CurrentFwVersion",
                installed.as_str(),
            ),
            (ui, extended, "NewX_AVM-DE_LastFwVersion", old.as_str()),
            (ui, extended, "NewX_AVM-DE_UpdateSuccessful", "succeeded"),
        ];
        for (service, getter, argument, value) in outputs {
            let _ = device.set_output(service, getter, argument, value);
        }
    }
}
