//! The firmware of a device: the installed version, the update the device
//! offers, automatic updates, whether the provider may install updates, and
//! the last update, read with the getters of `DeviceInfo`, `UserInterface` and
//! `ManagementServer` only.
//!
//! [`check`] first asks the device to look for a new version
//! (`X_AVM-DE_CheckUpdate`), which only reads, see
//! [`policy`](crate::policy). The download URL of an update is never read
//! into the result, since it may carry tokens.

use std::time::Duration;

use serde::Serialize;
use tokio::time::{Instant, sleep};

use crate::generic::Error;
use crate::read::{Reader, Values};

/// The service with the update state.
const SERVICE: &str = "UserInterface";

/// The service of the remote management by the provider (TR-069).
pub(crate) const PROVIDER_SERVICE: &str = "ManagementServer1";

/// The getter that tells whether the provider may install firmware.
pub(crate) const PROVIDER_GETTER: &str = "X_AVM-DE_GetTR069FirmwareDownloadEnabled";

/// How often [`check`] reads the state while the device still looks for a
/// new version.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// How long [`check`] waits at most for the device to finish its check.
pub const CHECK_BUDGET: Duration = Duration::from_secs(30);

/// The action that asks the device to look for a new version.
const CHECK: &str = "X_AVM-DE_CheckUpdate";

/// The input of [`CHECK`] on older firmware: the lab version to look for.
const LABOR: &str = "NewX_AVM-DE_LaborVersion";

/// The update state while the device installs an update or looks for one.
const STARTED: &str = "Started";

/// Whether the device offers an update.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// The device offers an update.
    Available,
    /// The device says that there is no update.
    #[serde(rename = "none")]
    NoUpdate,
    /// The device does not tell, for example because its last check failed
    /// or the user may not read the state.
    #[default]
    Unknown,
    /// The device has no service for updates, like some repeaters.
    Unsupported,
}

/// The firmware and its updates. Values the device does not report are
/// `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Firmware {
    pub state: State,
    /// The installed version, like `285.08.25`.
    pub installed: Option<String>,
    /// The kind of build of the installed version, like `Release`.
    pub build_type: Option<String>,
    /// The version the device offers.
    pub offered: Option<String>,
    /// The page with the changes of the offered version.
    pub info_url: Option<String>,
    /// The state of the update process, like `Stopped`, `UpdateAvailable`
    /// or `Error`.
    pub update_state: Option<String>,
    /// What the device does with new versions by itself: `off`, `check` or
    /// `notify` (both only notify), `important` or `all`.
    pub auto_update: Option<String>,
    /// Whether the internet provider may install firmware by remote
    /// management (TR-069), whatever `auto_update` says.
    pub provider_updates: Option<bool>,
    /// When the last update was installed.
    pub last_update_time: Option<String>,
    /// Whether the last update worked: `succeeded` or `failed`.
    pub last_update_result: Option<String>,
    /// The version before the last update.
    pub previous_version: Option<String>,
}

/// Reads the firmware state.
///
/// # Errors
///
/// The errors of reading other than missing parts, see
/// [`Reader::try_read`].
pub async fn firmware(reader: &mut Reader) -> Result<Firmware, Error> {
    let info = reader.try_read("DeviceInfo1", "GetInfo", &[]).await?;
    let info = info.unwrap_or_default();
    if reader.services(SERVICE).is_empty() {
        return Ok(Firmware {
            state: State::Unsupported,
            installed: info.text("NewSoftwareVersion"),
            ..Firmware::default()
        });
    }
    let interface = reader.try_read("UserInterface1", "GetInfo", &[]).await?;
    let getter = reader.try_read("UserInterface1", "X_AVM-DE_GetInfo", &[]);
    let extended = getter.await?.unwrap_or_default();
    let provider = reader.try_read(PROVIDER_SERVICE, PROVIDER_GETTER, &[]);
    let provider = provider.await?.unwrap_or_default();
    Ok(Firmware {
        provider_updates: provider_updates(&provider),
        ..build(&info, interface.as_ref(), &extended)
    })
}

/// Asks the device to look for a new version on its update server, then
/// reads the firmware state like [`firmware`]. A device without the service
/// `UserInterface` is not asked. The device answers at once and looks in the
/// background, with the update state `Started` meanwhile: the state is read
/// again every [`CHECK_INTERVAL`] until the check is done, for at most
/// [`CHECK_BUDGET`]. A check that is not done by then gives the state
/// [`State::Unknown`], unless the device offered an update already.
///
/// # Errors
///
/// The errors of the check, like a fault if the device cannot reach its
/// update server, and those of [`firmware`].
pub async fn check(reader: &mut Reader) -> Result<Firmware, Error> {
    check_within(reader, CHECK_INTERVAL, CHECK_BUDGET).await
}

/// [`check`], reading every `interval` for at most `budget`.
///
/// # Errors
///
/// Those of [`check`].
pub async fn check_within(
    reader: &mut Reader,
    interval: Duration,
    budget: Duration,
) -> Result<Firmware, Error> {
    if reader.services(SERVICE).is_empty() {
        return firmware(reader).await;
    }
    tracing::info!("asking the device for a new firmware version");
    // Older firmware asks which lab version to look for; empty looks for
    // release versions.
    let (_, scpd) = reader.service("UserInterface1").await?;
    let labor = scpd
        .action(CHECK)
        .is_some_and(|a| a.inputs().any(|i| i.name == LABOR));
    let arguments: &[(&str, &str)] = if labor { &[(LABOR, "")] } else { &[] };
    reader
        .read("UserInterface1", CHECK, arguments)
        .await
        .inspect_err(|error| tracing::warn!(%error, "the check for a new version failed"))?;
    let start = Instant::now();
    let mut firmware = firmware(reader).await?;
    while firmware.update_state.as_deref() == Some(STARTED) {
        if start.elapsed() >= budget {
            tracing::warn!(?budget, "the device did not finish its check");
            break;
        }
        tracing::debug!("the device still looks for a new version");
        sleep(interval).await;
        firmware = self::firmware(reader).await?;
    }
    let offered = firmware.offered.as_deref();
    tracing::info!(?firmware.state, ?offered, "checked for a new firmware version");
    Ok(firmware)
}

/// Whether the provider may install firmware, from the answer of
/// [`PROVIDER_GETTER`].
pub(crate) fn provider_updates(provider: &Values) -> Option<bool> {
    provider.flag("NewTR069FirmwareDownloadEnabled")
}

/// The firmware from the answers of `DeviceInfo:GetInfo`,
/// `UserInterface:GetInfo`, if the device gave one, and
/// `UserInterface:X_AVM-DE_GetInfo`, without
/// [`provider_updates`](Firmware::provider_updates).
pub(crate) fn build(info: &Values, interface: Option<&Values>, extended: &Values) -> Firmware {
    let state = interface.map_or(State::Unknown, state);
    let interface = interface.cloned().unwrap_or_default();
    let installed = info
        .text("NewSoftwareVersion")
        .or_else(|| extended.text("NewX_AVM-DE_CurrentFwVersion"));
    // Devices that never updated report a time in the year 1.
    let time = extended.text("NewX_AVM-DE_UpdateTime");
    let result = extended.text("NewX_AVM-DE_UpdateSuccessful");
    // Like `285.08.22,129542`: the version and its build number.
    let previous = extended.text("NewX_AVM-DE_LastFwVersion");
    Firmware {
        state,
        installed,
        build_type: interface.text("NewX_AVM-DE_BuildType"),
        offered: interface.text("NewX_AVM-DE_Version"),
        info_url: interface.text("NewX_AVM-DE_InfoURL"),
        update_state: interface.text("NewX_AVM-DE_UpdateState"),
        auto_update: extended.text("NewX_AVM-DE_AutoUpdateMode"),
        provider_updates: None,
        last_update_time: time.filter(|t| !t.starts_with("0001-")),
        last_update_result: result.filter(|r| r != "unknown"),
        previous_version: previous.map(|v| v.split(',').next().unwrap_or_default().to_owned()),
    }
}

/// Whether an update is offered, by the flag `NewUpgradeAvailable` and the
/// update state. A failed check, or one that is still running, makes it
/// unknown, never `none`.
fn state(interface: &Values) -> State {
    let flag = interface.flag("NewUpgradeAvailable");
    let update = interface.get("NewX_AVM-DE_UpdateState");
    if flag == Some(true) || update == Some("UpdateAvailable") {
        State::Available
    } else if matches!(update, Some("Error" | "Unknown" | STARTED)) {
        State::Unknown
    } else if flag == Some(false) || update == Some("NoUpdate") {
        State::NoUpdate
    } else {
        State::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::values;

    #[test]
    fn tells_the_state() {
        for (flag, update, expected) in [
            ("1", "Stopped", State::Available),
            ("0", "UpdateAvailable", State::Available),
            ("0", "Stopped", State::NoUpdate),
            ("", "NoUpdate", State::NoUpdate),
            ("0", "Error", State::Unknown),
            ("", "Unknown", State::Unknown),
            ("", "Stopped", State::Unknown),
            ("0", "Started", State::Unknown),
            ("1", "Started", State::Available),
            ("", "", State::Unknown),
        ] {
            let interface = values(&[
                ("NewUpgradeAvailable", flag),
                ("NewX_AVM-DE_UpdateState", update),
            ]);
            assert_eq!(state(&interface), expected, "{flag} {update}");
        }
    }

    #[test]
    fn reports_missing_answers_as_unknown() {
        let firmware = build(&Values::default(), None, &Values::default());
        assert_eq!(firmware, Firmware::default());
        assert_eq!(firmware.state, State::Unknown);
        let json = serde_json::to_value(&firmware).unwrap();
        assert_eq!(json["state"], "unknown");
        // All fields, with explicit nulls.
        assert_eq!(json.as_object().unwrap().len(), 11);
        assert!(json["offered"].is_null());
    }

    #[test]
    fn leaves_out_placeholders() {
        let extended = values(&[
            ("NewX_AVM-DE_CurrentFwVersion", "134.07.32"),
            ("NewX_AVM-DE_UpdateTime", "0001-01-01T00:00:00"),
            ("NewX_AVM-DE_UpdateSuccessful", "unknown"),
            ("NewX_AVM-DE_LastFwVersion", "134.07.31"),
        ]);
        let firmware = build(&Values::default(), None, &extended);
        assert_eq!(firmware.installed.as_deref(), Some("134.07.32"));
        assert_eq!(firmware.last_update_time, None);
        assert_eq!(firmware.last_update_result, None);
        assert_eq!(firmware.previous_version.as_deref(), Some("134.07.31"));
    }

    #[test]
    fn names_the_states_in_json() {
        let names: Vec<String> = [
            State::Available,
            State::NoUpdate,
            State::Unknown,
            State::Unsupported,
        ]
        .iter()
        .map(|s| serde_json::to_string(s).unwrap())
        .collect();
        assert_eq!(
            names,
            [
                "\"available\"",
                "\"none\"",
                "\"unknown\"",
                "\"unsupported\""
            ]
        );
    }
}
