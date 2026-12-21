//! Installing the firmware update the device offers:
//! `UserInterface:X_AVM-DE_DoUpdate` as a critical change with a plan, a
//! token and the audit log like any other, and
//! [waiting](Changer::wait_update) until the device runs the new version.
//!
//! The [plan](Changer::plan_update) names the device, the installed and
//! the offered version; there is no plan without an offered update. The
//! [update](Changer::update) needs the version of the plan as well, and is
//! only sent while the device still offers exactly that version. It is sent
//! once and never again on its own: it is [accepted](State::Accepted) if
//! the device answers the call, [rejected](State::Rejected) if its answer
//! says that it does not update, and [unknown](State::Unknown) if the
//! connection breaks before the answer.
//!
//! Waiting only reads `DeviceInfo:GetInfo` and the getters of
//! `UserInterface`. The device [installs](State::Installing) the update,
//! [restarts](State::Restarting) and is back once it answers with a lower
//! uptime than before and the same serial number; then the update is
//! [done](State::Updated) if it runs the offered version, and
//! [not done](State::NotUpdated) if not. A device that presents another
//! certificate than the pinned one ends the wait at once with
//! [`State::CertificateChanged`]: its version is not read until the new
//! certificate is trusted. Every step is logged: as tracing events of this
//! module, and in the audit log.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::Serialize;
use tokio::time::Instant;
use tr064::{Action, Client, Service};

use super::reboot::{Info, Probe, Wait};
use super::{Changer, Error, Event, subject};
use crate::firmware::{self, Firmware};
use crate::generic;
use crate::identity::Identity;
use crate::read::Values;
use crate::redact;

mod wait;

const SERVICE: &str = "UserInterface1";
const ACTION: &str = "X_AVM-DE_DoUpdate";
/// The output with the state of the update process.
const UPDATE_STATE: &str = "NewX_AVM-DE_UpdateState";

/// What an update takes down.
pub const WARNING: &str = "the device downloads and installs the new firmware and \
restarts: internet, WLAN and telephony are down for several minutes, and so is \
everything connected through it; do not cut its power while it updates";

/// What to make sure of before the update is sent. `fritz` cannot check
/// them.
pub const PRECONDITIONS: &[&str] = &[
    "a current backup of the configuration, saved in the web interface of the device",
    "stable power for the device until the update is done",
    "a wired connection to the device, since WLAN goes down during the update",
    "a time when nobody needs internet, WLAN or telephony for a while",
];

/// How to wait for an update: every 10 seconds, for at most 30 minutes.
pub const WAIT: Wait = Wait {
    interval: Duration::from_secs(10),
    budget: Duration::from_mins(30),
};

/// A planned update.
#[derive(Debug, Clone, Serialize)]
pub struct UpdatePlan {
    pub device: Identity,
    /// The model, like `FRITZ!Box 7690`.
    pub model: Option<String>,
    /// The name of the device.
    pub name: Option<String>,
    /// The installed version, like `285.08.25`.
    pub installed: Option<String>,
    /// The kind of build of the installed version, like `Release`.
    pub build_type: Option<String>,
    /// The version the device offers and the update installs, like `8.51`.
    pub offered: String,
    /// The page with the changes of the offered version.
    pub info_url: Option<String>,
    /// The state of the update process, like `Stopped`.
    pub update_state: Option<String>,
    /// What the device does with new versions by itself, like `all`.
    pub auto_update: Option<String>,
    /// Whether the internet provider may install firmware by itself.
    pub provider_updates: Option<bool>,
    /// Seconds since the last start.
    pub uptime: Option<u64>,
    /// The class of `X_AVM-DE_DoUpdate`, like `critical: changes
    /// UserInterface`.
    pub class: String,
    /// See [`WARNING`].
    pub warning: &'static str,
    /// See [`PRECONDITIONS`].
    pub preconditions: &'static [&'static str],
    /// The token to [update](Changer::update) the device with.
    pub token: String,
    /// Seconds the token is valid.
    pub expires_in: u64,
}

/// Where an update stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The device accepted the update.
    Accepted,
    /// The device answered, but says it does not update.
    Rejected,
    /// The device answers and installs the update.
    Installing,
    /// The device stopped answering, to restart with the new version.
    Restarting,
    /// The device is back and runs the offered version.
    Updated,
    /// The device is back, but does not run the offered version.
    NotUpdated,
    /// The device reports that the update failed.
    Failed,
    /// The update is not done within the time to wait.
    Timeout,
    /// The device answers with another certificate than the pinned one,
    /// like a device whose update renewed it. Whether it runs the new
    /// version is not read: that needs the new certificate trusted first.
    CertificateChanged,
    /// The connection broke while the update was sent, so whether the
    /// device got it is unknown.
    Unknown,
}

impl State {
    /// What the state means, for people.
    pub fn meaning(self) -> &'static str {
        match self {
            Self::Accepted => "the device accepted the update",
            Self::Rejected => "the device does not start the update",
            Self::Installing => "the device installs the update",
            Self::Restarting => "the device stopped answering and restarts",
            Self::Updated => "the device restarted and runs the new version",
            Self::NotUpdated => "the device restarted, but does not run the new version",
            Self::Failed => "the device reports that the update failed",
            Self::Timeout => "the update is not done within the time to wait",
            Self::CertificateChanged => {
                "the device answers with another certificate than the pinned one; check it, trust it with `fritz tls trust`, then read the version with `fritz firmware`"
            }
            Self::Unknown => {
                "the connection broke while the update was sent; the device may or may not update"
            }
        }
    }

    /// Whether the update ended well: it is [done](Self::Updated), or, if
    /// not waited for, [accepted](Self::Accepted).
    pub fn is_success(self) -> bool {
        matches!(self, Self::Updated | Self::Accepted)
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Installing => "installing",
            Self::Restarting => "restarting",
            Self::Updated => "updated",
            Self::NotUpdated => "not_updated",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::CertificateChanged => "certificate_changed",
            Self::Unknown => "unknown",
        };
        f.write_str(name)
    }
}

/// A state an update reached, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Phase {
    pub state: State,
    /// Seconds since the update was sent.
    pub after: u64,
}

/// The outcome of an update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateReport {
    pub device: Identity,
    pub outcome: State,
    /// The version installed before the update.
    pub installed_before: Option<String>,
    /// The version the update installs.
    pub offered: String,
    /// The version installed once the device is back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed: Option<String>,
    /// The state of the update process the device reported last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_state: Option<String>,
    /// Whether the last update worked, as the device reports it once it is
    /// back: `succeeded` or `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_update_result: Option<String>,
    /// The uptime before the update, in seconds.
    pub uptime_before: Option<u64>,
    /// The uptime the device answers once it is back, in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime: Option<u64>,
    /// Seconds waited for the device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waited: Option<u64>,
    /// The states the update went through.
    pub phases: Vec<Phase>,
    /// Why the outcome is [unknown](State::Unknown), or what failed last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// An update that was sent.
#[derive(Debug)]
pub struct Update {
    report: UpdateReport,
    udn: String,
    /// The model before the update, like `FRITZ!Box 7690`.
    model: Option<String>,
    sources: Sources,
    /// When the update was sent.
    sent: Instant,
}

impl Update {
    /// The outcome of sending it: [accepted](State::Accepted),
    /// [rejected](State::Rejected) or [unknown](State::Unknown).
    pub fn report(&self) -> &UpdateReport {
        &self.report
    }
}

/// The getters read to plan an update and to wait for it.
#[derive(Debug)]
struct Sources {
    probe: Probe,
    interface: (Service, Action),
    extended: Option<(Service, Action)>,
}

impl Sources {
    async fn new(client: &Client) -> Result<Self, Error> {
        let probe = Probe::new(client).await?;
        let getter = |name: &'static str| async move {
            let (service, scpd) = generic::service(client, SERVICE).await?;
            let action = generic::action(&service, &scpd, name)?.clone();
            Ok::<_, generic::Error>((service, action))
        };
        let interface = getter("GetInfo").await?;
        // Older firmware has no extended getter; it only adds details.
        let extended = getter("X_AVM-DE_GetInfo").await.ok();
        Ok(Self {
            probe,
            interface,
            extended,
        })
    }

    /// The firmware, like [`firmware::firmware`] reads it.
    async fn firmware(&self, client: &Client) -> Result<(Info, Firmware), Error> {
        let info = self.probe.read(client).await?;
        let (service, action) = &self.interface;
        let interface = generic::call(client, service, action, &[]).await?;
        // Older firmware has no extended getter; it only adds details.
        let mut extended = Vec::new();
        if let Some((service, action)) = &self.extended {
            extended = generic::call(client, service, action, &[]).await?;
        }
        let device = Values(
            [
                ("NewSoftwareVersion", info.version.clone()),
                ("NewModelName", info.model.clone()),
            ]
            .into_iter()
            .filter_map(|(name, value)| Some((name.to_owned(), value?)))
            .collect(),
        );
        let firmware = firmware::build(&device, Some(&Values(interface)), &Values(extended));
        Ok((info, firmware))
    }
}

impl Changer {
    /// Plans the update the device offers: checks it like any
    /// [plan](Self::plan), reads the firmware and issues a token.
    ///
    /// # Errors
    ///
    /// The errors of [`plan`](Self::plan) and of reading the device, and
    /// [`Error::NoUpdate`] if the device offers no update or already
    /// installs one.
    pub async fn plan_update(&mut self) -> Result<UpdatePlan, Error> {
        let change = subject(SERVICE, ACTION, &[]);
        self.checked(change).await?;
        let (info, firmware) = match self.read_firmware().await {
            Ok(read) => read,
            Err(error) => return Err(self.refuse(change, error)),
        };
        let offered = match installable(&firmware, None) {
            Ok(offered) => offered,
            Err(error) => return Err(self.refuse(change, error)),
        };
        // The token only starts the update of this version.
        let details = BTreeMap::from([
            ("installed".to_owned(), display(firmware.installed.as_ref())),
            ("offered".to_owned(), offered.clone()),
            (
                "update_state".to_owned(),
                display(firmware.update_state.as_ref()),
            ),
            (
                "uptime".to_owned(),
                display(info.uptime.map(|u| u.to_string()).as_ref()),
            ),
        ]);
        let plan = self
            .plan_for(SERVICE, ACTION, &[], Some(&offered), Some(&details))
            .await?;
        let description = self.client.description().await?;
        // One line each: coverage counts the lines of a log call.
        tracing::info!(?firmware, uptime = ?info.uptime, "planned the firmware update");
        Ok(UpdatePlan {
            device: plan.device,
            model: info.model,
            name: description
                .device
                .friendly_name
                .map(|v| redact::value("friendlyName", &v)),
            installed: firmware.installed,
            build_type: firmware.build_type,
            offered,
            info_url: firmware.info_url,
            update_state: firmware.update_state,
            auto_update: firmware.auto_update,
            provider_updates: firmware.provider_updates,
            uptime: info.uptime,
            class: plan.class,
            warning: WARNING,
            preconditions: PRECONDITIONS,
            token: plan.token,
            expires_in: plan.expires_in,
        })
    }

    /// Starts the update with the token of its [plan](Self::plan_update),
    /// once, if the device still offers the version `expected` of the plan.
    /// Reads the firmware and the uptime first, to tell later whether the
    /// device updated.
    ///
    /// # Errors
    ///
    /// The errors of the checks, [`Error::InvalidToken`],
    /// [`Error::NoUpdate`] and [`Error::OtherVersion`] if the device offers
    /// no update or another version, [`Error::State`] if the update cannot
    /// be logged, and the errors of the call other than a broken
    /// connection, like a UPnP error.
    pub async fn update(&mut self, token: &str, expected: &str) -> Result<Update, Error> {
        let change = subject(SERVICE, ACTION, &[]);
        let checked = self.checked(change).await?;
        let (sources, info, firmware, offered) = match self.prepare_update(expected).await {
            Ok(prepared) => prepared,
            Err(error) => return Err(self.refuse(change, error)),
        };
        let mut report = UpdateReport {
            device: checked.identity.clone(),
            outcome: State::Accepted,
            installed_before: firmware.installed.clone(),
            offered: offered.clone(),
            installed: None,
            update_state: firmware.update_state.clone(),
            last_update_result: None,
            uptime_before: info.uptime,
            uptime: None,
            waited: None,
            phases: Vec::new(),
            error: None,
        };
        let mut details = report_details(&report);
        details.insert(
            "auto_update".to_owned(),
            display(firmware.auto_update.as_ref()),
        );
        details.insert(
            "provider_updates".to_owned(),
            display(firmware.provider_updates.map(|p| p.to_string()).as_ref()),
        );
        // It is not accepted yet.
        details.remove("outcome");
        details.insert("state".to_owned(), "sending".to_owned());
        tracing::info!(?details, "sending the firmware update");
        self.log_details(Event::UpdateProgress, change, None, None, Some(&details))?;
        let sent = Instant::now();
        match self.send(&checked, change, token, Some(&offered)).await {
            Ok((service, out)) => {
                let get = |name: &str| {
                    out.iter()
                        .find(|(n, _)| n == name)
                        .map(|(_, value)| redact::value(name, value))
                };
                let state = get(UPDATE_STATE);
                let available = get("NewUpgradeAvailable");
                tracing::info!(?state, ?available, "the device answered the update");
                report.outcome = match state.as_deref() {
                    Some("Error" | "NoUpdate") => State::Rejected,
                    _ => State::Accepted,
                };
                report.update_state = state;
                let mut details = report_details(&report);
                details.insert("upgrade_available".to_owned(), display(available.as_ref()));
                // Logged as sending already, so a failed log loses nothing.
                let sent = subject(&service, ACTION, &[]);
                let event = if report.outcome == State::Rejected {
                    Event::Failed
                } else {
                    Event::Applied
                };
                let _ = self.log_details(event, sent, None, None, Some(&details));
            }
            Err(Error::Call(generic::Error::Tr064(
                error @ (tr064::Error::Http(_)
                | tr064::Error::Xml(_)
                | tr064::Error::InvalidResponse(_)),
            ))) => {
                tracing::warn!(error = %chain(&error), "the connection broke while the firmware update was sent");
                report.outcome = State::Unknown;
                report.error = Some(chain(&error));
            }
            Err(error) => {
                tracing::warn!(error = %chain(&error), "the device refused the firmware update");
                return Err(error);
            }
        }
        report.phases.push(Phase {
            state: report.outcome,
            after: 0,
        });
        // Waiting can still tell whether an unknown update arrived.
        if report.outcome == State::Rejected {
            self.finish(&report);
        }
        let udn = self.identity.clone().map_or_default(|(_, udn)| udn);
        Ok(Update {
            report,
            udn,
            model: info.model,
            sources,
            sent,
        })
    }

    /// Logs the outcome of an update in the audit log.
    fn finish(&self, report: &UpdateReport) {
        let details = report_details(report);
        let verified = match report.outcome {
            State::Updated => Some(true),
            State::NotUpdated | State::Failed => Some(false),
            _ => None,
        };
        // The outcome is returned either way.
        let _ = self.log_details(
            Event::UpdateFinished,
            subject(SERVICE, ACTION, &[]),
            report.error.clone(),
            verified,
            Some(&details),
        );
        tracing::info!(outcome = %report.outcome, details = ?details, "the firmware update ended");
    }

    async fn read_firmware(&self) -> Result<(Info, Firmware), Error> {
        let sources = Sources::new(&self.client).await?;
        self.read_all(&sources).await
    }

    /// The firmware, with whether the provider may install updates.
    /// Waiting for an update leaves that out, since it reads often.
    async fn read_all(&self, sources: &Sources) -> Result<(Info, Firmware), Error> {
        let (info, mut firmware) = sources.firmware(&self.client).await?;
        firmware.provider_updates = provider_updates(&self.client).await;
        Ok((info, firmware))
    }

    /// The sources, what they read before an update and the offered
    /// version, if the device still offers `expected`.
    async fn prepare_update(
        &self,
        expected: &str,
    ) -> Result<(Sources, Info, Firmware, String), Error> {
        let sources = Sources::new(&self.client).await?;
        let (info, firmware) = self.read_all(&sources).await?;
        let offered = installable(&firmware, Some(expected))?;
        Ok((sources, info, firmware, offered))
    }
}

/// Whether the provider may install updates; `None` if the device does not
/// tell. It only adds a detail, so no error of reading it stops an update.
async fn provider_updates(client: &Client) -> Option<bool> {
    let read = async {
        let (service, scpd) = generic::service(client, firmware::PROVIDER_SERVICE).await?;
        let action = generic::action(&service, &scpd, firmware::PROVIDER_GETTER)?;
        generic::call(client, &service, action, &[]).await
    };
    let answer = read
        .await
        .inspect_err(|error| tracing::debug!(%error, "cannot read the updates by the provider"));
    firmware::provider_updates(&Values(answer.ok()?))
}

/// The version the device offers, if it can install it: it offers an
/// update of a release build, names its version, which is newer than the
/// installed one, does not install one already, and, with `expected`,
/// offers that version.
fn installable(firmware: &Firmware, expected: Option<&str>) -> Result<String, Error> {
    let offered = offered(firmware)?;
    safe(firmware, &offered)?;
    if let Some(expected) = expected
        && !same_version(expected, &offered)
    {
        return Err(Error::OtherVersion {
            expected: expected.to_owned(),
            offered,
        });
    }
    Ok(offered)
}

/// The version the device offers, if it offers an update and names its
/// version in plain characters.
fn offered(firmware: &Firmware) -> Result<String, Error> {
    if firmware.state != firmware::State::Available {
        return Err(Error::NoUpdate(format!(
            "the device offers no update (update state {})",
            display(firmware.update_state.as_ref())
        )));
    }
    let Some(offered) = firmware.offered.clone().filter(|v| !v.trim().is_empty()) else {
        return Err(Error::NoUpdate(
            "the device does not name the version it offers".to_owned(),
        ));
    };
    // It is shown in a command to copy into a shell.
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    if !offered.chars().all(plain) {
        return Err(Error::NoUpdate(format!(
            "the device names an unexpected version: {offered:?}"
        )));
    }
    Ok(offered)
}

/// Checks that the device can install `offered` safely: it does not run an
/// update or a check already, `offered` is newer than the installed
/// version, and the device runs a release build.
fn safe(firmware: &Firmware, offered: &str) -> Result<(), Error> {
    if firmware.update_state.as_deref() == Some("Started") {
        return Err(Error::NoUpdate(
            "the device installs an update or looks for one already".to_owned(),
        ));
    }
    newer(firmware, offered)?;
    if firmware.build_type.as_deref() != Some("Release") {
        return Err(Error::NoUpdate(format!(
            "the build type is {}, not Release",
            display(firmware.build_type.as_ref())
        )));
    }
    Ok(())
}

/// Checks that `offered` is newer than the installed version, which both
/// end with two numbers to compare, like `285.08.25` and `8.51`.
fn newer(firmware: &Firmware, offered: &str) -> Result<(), Error> {
    let Some(installed) = firmware.installed.as_deref() else {
        return Err(Error::NoUpdate(
            "the device does not report the installed version".to_owned(),
        ));
    };
    let (Some(old), Some(new)) = (numbers(installed), numbers(offered)) else {
        return Err(Error::NoUpdate(format!(
            "cannot compare the installed version {installed} with the offered {offered}"
        )));
    };
    if new <= old {
        return Err(Error::NoUpdate(format!(
            "the device offers {offered}, which is not newer than the installed {installed}"
        )));
    }
    Ok(())
}

/// Whether two versions are the same, like `285.08.51`, `08.51` and
/// `8.51`: the last two numbers match. Versions that do not end with two
/// numbers have to be equal.
pub fn same_version(a: &str, b: &str) -> bool {
    match (numbers(a), numbers(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a.trim() == b.trim(),
    }
}

/// The last two numbers of a version, like `(8, 51)` of `285.08.51`.
/// `None` unless every part of it is a number.
pub(crate) fn numbers(version: &str) -> Option<(u32, u32)> {
    let parts = version.trim().split('.').map(|p| p.parse().ok());
    let parts: Vec<u32> = parts.collect::<Option<_>>()?;
    match parts[..] {
        [.., major, minor] => Some((major, minor)),
        _ => None,
    }
}

/// The values of a report for the audit log.
fn report_details(report: &UpdateReport) -> BTreeMap<String, String> {
    let mut details = BTreeMap::new();
    let mut put = |name: &str, value: Option<String>| {
        if let Some(value) = value {
            details.insert(name.to_owned(), value);
        }
    };
    put("outcome", Some(report.outcome.to_string()));
    put("installed_before", report.installed_before.clone());
    put("offered", Some(report.offered.clone()));
    put("installed", report.installed.clone());
    put("update_state", report.update_state.clone());
    put("last_update_result", report.last_update_result.clone());
    put("uptime_before", report.uptime_before.map(|u| u.to_string()));
    put("uptime", report.uptime.map(|u| u.to_string()));
    put("waited", report.waited.map(|w| w.to_string()));
    details
}

fn display(value: Option<&String>) -> String {
    value.map_or_else(|| "unknown".to_owned(), Clone::clone)
}

/// An error with all its causes, like `HTTP request failed: …: invalid
/// peer certificate`, so that a changed certificate shows in the log.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let message = cause.to_string();
        if !text.contains(&message) {
            text.push_str(": ");
            text.push_str(&message);
        }
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(same_version("285.08.51", "8.51"));
        assert!(same_version("08.51", "8.51"));
        assert!(same_version(" 8.51 ", "8.51"));
        assert!(!same_version("285.08.25", "8.51"));
        assert!(!same_version("285.08.51", "8.5"));
        assert!(same_version("8.51-beta", "8.51-beta"));
        assert!(!same_version("8.51-beta", "8.51"));
        assert!(!same_version("851", "8.51"));
        assert!(!same_version("", "8.51"));
    }

    fn offering(state: firmware::State, offered: &str, update_state: &str) -> Firmware {
        Firmware {
            state,
            installed: Some("285.08.25".to_owned()),
            build_type: Some("Release".to_owned()),
            offered: Some(offered.to_owned()),
            update_state: Some(update_state.to_owned()),
            ..Firmware::default()
        }
    }

    #[test]
    fn installs_only_an_offered_update() {
        let available = firmware::State::Available;
        let firmware = offering(available, "8.51", "Stopped");
        assert_eq!(installable(&firmware, None).unwrap(), "8.51");
        assert_eq!(installable(&firmware, Some("8.51")).unwrap(), "8.51");
        assert!(matches!(
            installable(&firmware, Some("8.52")),
            Err(Error::OtherVersion { .. })
        ));
        for firmware in [
            offering(firmware::State::NoUpdate, "8.51", "Stopped"),
            offering(firmware::State::Unknown, "8.51", "Error"),
            offering(available, "", "Stopped"),
            offering(available, "8.51", "Started"),
            // Not newer: the same version, or an older one.
            offering(available, "8.25", "Stopped"),
            offering(available, "08.25", "Stopped"),
            offering(available, "8.22", "Stopped"),
            offering(available, "7.99", "Stopped"),
            // Versions that cannot be compared.
            offering(available, "8.51-beta", "Stopped"),
            offering(available, "nonsense.08.51", "Stopped"),
            Firmware {
                installed: Some("unknown".to_owned()),
                ..firmware.clone()
            },
            Firmware {
                installed: None,
                ..firmware.clone()
            },
            // Other builds than a release.
            Firmware {
                build_type: Some("Labor".to_owned()),
                ..firmware.clone()
            },
            Firmware {
                build_type: None,
                ..firmware.clone()
            },
        ] {
            assert!(
                matches!(installable(&firmware, None), Err(Error::NoUpdate(_))),
                "{firmware:?}"
            );
        }
    }

    #[test]
    fn names_and_explains_the_states() {
        let states = [
            (State::Accepted, "accepted"),
            (State::Rejected, "rejected"),
            (State::Installing, "installing"),
            (State::Restarting, "restarting"),
            (State::Updated, "updated"),
            (State::NotUpdated, "not_updated"),
            (State::Failed, "failed"),
            (State::Timeout, "timeout"),
            (State::Unknown, "unknown"),
        ];
        for (state, name) in states {
            assert_eq!(state.to_string(), name);
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::json!(name)
            );
            assert_ne!(state.meaning(), "");
        }
        assert_eq!(WAIT.budget, Duration::from_mins(30));
    }

    #[test]
    fn tells_all_causes_of_an_error() {
        let error = std::io::Error::other("invalid peer certificate");
        let error = Error::State {
            path: "tokens.json".into(),
            source: error,
        };
        assert_eq!(
            chain(&error),
            "cannot use tokens.json: invalid peer certificate"
        );
    }
}
