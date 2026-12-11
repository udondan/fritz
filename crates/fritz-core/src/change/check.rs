//! The check for a new firmware version, logged in the audit log.
//!
//! A check only reads, but it makes the device ask its update server, so it
//! is logged like a change: where it came from, the device, and the state it
//! found or its error.

use std::collections::BTreeMap;
use std::path::Path;

use super::{Audit, Entry, Event, identity, now};
use crate::firmware::{self, Firmware};
use crate::generic::Error;
use crate::read::Reader;

/// The service the check calls.
const SERVICE: &str = "UserInterface1";
/// The action the check calls.
const ACTION: &str = "X_AVM-DE_CheckUpdate";

/// Checks for a new firmware version like [`firmware::check`], and logs the
/// check in `audit.jsonl` in `dir` with the event `firmware_checked`.
/// `source` says where the check came from, like `cli`. A log that cannot
/// be written is only warned about: the check is a read and still counts.
/// A device without the service `UserInterface` is not asked, and nothing
/// is logged.
///
/// # Errors
///
/// Those of [`firmware::check`], which are logged too.
pub async fn check_firmware(
    reader: &mut Reader,
    dir: &Path,
    source: &str,
) -> Result<Firmware, Error> {
    if reader.services("UserInterface").is_empty() {
        return firmware::check(reader).await;
    }
    let checked = firmware::check(reader).await;
    let device = identity(reader.client())
        .await
        .ok()
        .map(|(device, _)| device);
    let details = checked.as_ref().map_or_else(|_| BTreeMap::new(), details);
    let entry = Entry {
        time: now(),
        source,
        event: Event::FirmwareChecked,
        device: device.as_ref(),
        service: SERVICE,
        action: ACTION,
        arguments: &[],
        error: checked.as_ref().err().map(ToString::to_string),
        verified: None,
        details: Some(&details).filter(|d| !d.is_empty()),
    };
    let audit = Audit::new(dir.join("audit.jsonl"));
    let logged = audit.append(&entry);
    let _ = logged.inspect_err(|error| tracing::warn!(%error, "cannot log the firmware check"));
    checked
}

/// What the check found: the state, the versions and the update state.
fn details(firmware: &Firmware) -> BTreeMap<String, String> {
    let state = serde_json::to_value(firmware.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned));
    [
        ("state", state),
        ("installed", firmware.installed.clone()),
        ("offered", firmware.offered.clone()),
        ("update_state", firmware.update_state.clone()),
    ]
    .into_iter()
    .filter_map(|(name, value)| value.map(|value| (name.to_owned(), value)))
    .collect()
}
