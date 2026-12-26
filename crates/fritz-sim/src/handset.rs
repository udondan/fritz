//! A firmware update of a DECT handset, see [`Injection::HandsetUpdate`].

use tr064::Service;

use crate::device::Fault;
use crate::{Injection, Inner};

/// The service of the DECT handsets.
const DECT: &str = "X_AVM-DE_Dect1";

/// The error of a call for a handset the device does not know.
const INVALID_ARGS: u16 = 402;

impl Inner {
    /// The injected update of a handset: its ID, the version it offers,
    /// the requests it takes and whether it fails.
    fn handset_injection(&self) -> Option<(&str, &str, u32, bool)> {
        self.injections.iter().find_map(|i| match i {
            Injection::HandsetUpdate {
                id,
                version,
                installing,
                fail,
            } => Some((id.as_str(), version.as_str(), *installing, *fail)),
            _ => None,
        })
    }

    /// Starts the injected update of a handset after a call of
    /// `DectDoUpdate` for its ID, and fails the call for another ID with
    /// 402, like the device. Without an injected update the call is a
    /// plain write.
    pub(crate) fn start_handset_update(
        &mut self,
        service: &Service,
        action: &str,
        arguments: &[(String, String)],
    ) -> Result<(), Fault> {
        let update = action == "DectDoUpdate" && service.matches(DECT);
        let Some((id, _, installing, _)) = self.handset_injection().filter(|_| update) else {
            return Ok(());
        };
        let wanted = arguments.iter().find(|(name, _)| name == "NewID");
        if wanted.is_none_or(|(_, value)| value != id) {
            return Err(Fault::new(INVALID_ARGS));
        }
        self.handset = Some(installing);
        Ok(())
    }

    /// Moves a running update of a handset on by one request.
    pub(crate) fn advance_handset_update(&mut self) {
        if let Some(left) = &mut self.handset {
            *left = left.saturating_sub(1);
        }
    }

    /// Sets the update state of the handset of the injected update in an
    /// entry of `GetSpecificDectEntry` or `GetGenericDectEntry`: an offer
    /// until the update is done, then a successful update without an offer,
    /// or a failed one that still offers it, as a FRITZ!Box 7690 answered.
    pub(crate) fn handset_entry(
        &self,
        service: &Service,
        action: &str,
        arguments: &[(String, String)],
        out: &mut [(String, String)],
    ) {
        let entry = matches!(action, "GetSpecificDectEntry" | "GetGenericDectEntry");
        let Some((id, version, _, fail)) = self.handset_injection() else {
            return;
        };
        // The ID is an input of the one, an output of the other.
        let ours = arguments
            .iter()
            .chain(out.iter())
            .any(|(name, value)| name == "NewID" && value == id);
        if !entry || !service.matches(DECT) || !ours {
            return;
        }
        let info = format!("Version {version}:\n· Improved stability");
        let (available, result, info) = match self.handset {
            Some(0) if !fail => ("0", "succeeded", String::new()),
            Some(0) => ("1", "failed", info),
            _ => ("1", "unknown", info),
        };
        for (name, value) in out.iter_mut() {
            let new = match name.as_str() {
                "NewUpdateAvailable" => available,
                "NewUpdateSuccessful" => result,
                "NewUpdateInfo" => &info,
                _ => continue,
            };
            new.clone_into(value);
        }
    }
}
