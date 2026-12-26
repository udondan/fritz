//! Installing the firmware update the device offers for a DECT handset:
//! `X_AVM-DE_Dect:DectDoUpdate` as a critical change with a plan, a token
//! and the audit log like any other, and
//! [waiting](Changer::wait_handset_update) until the handset runs it.
//!
//! The [plan](Changer::plan_handset_update) names the handset, its model,
//! the offered version and its release notes; there is no plan without an
//! offered update, or for a handset out of reach. The
//! [update](Changer::handset_update) is only sent while the device still
//! offers the version of the plan. It is sent once and never again on its
//! own: it is [accepted](State::Accepted) if the device answers the call,
//! and [unknown](State::Unknown) if the connection breaks before the
//! answer.
//!
//! Waiting only reads `GetSpecificDectEntry`. A FRITZ!Box 7690 with a
//! FRITZ!Fon C5 kept the entry as it was while the handset
//! [installed](State::Installing) the update for about two minutes, then
//! changed it in one step: no update offered and the last update
//! succeeded, which is [done](State::Updated). A last update that failed,
//! unless it had failed before, is [failed](State::Failed). The handset
//! stayed in reach the whole time. The DECT list of the web interface did
//! not follow the entry, so it is not read. No answer names the version a
//! handset runs.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::Serialize;
use tokio::time::Instant;
use tr064::{Action, Client, Service};

use super::reboot::Wait;
use super::{Changer, Error, Event, subject};
use crate::generic;
use crate::identity::Identity;
use crate::read::Values;
use crate::redact;
use crate::telephony::{self, Handset};

const SERVICE: &str = "X_AVM-DE_Dect1";
const ACTION: &str = "DectDoUpdate";
/// The getter of one handset by its ID.
const GETTER: &str = "GetSpecificDectEntry";
/// The input with the ID of the handset.
const ID: &str = "NewID";
/// The UPnP error of the device for a handset it does not know.
const INVALID_ARGS: u16 = 402;

/// What an update of a handset does.
pub const WARNING: &str = "the base station sends the new firmware to the handset, \
which installs it and restarts: leave it in reach and charged, and do not use it \
for a few minutes";

/// How to wait for an update of a handset: every 10 seconds, for at most
/// 10 minutes. It took about two minutes on a FRITZ!Fon C5.
pub const WAIT: Wait = Wait {
    interval: Duration::from_secs(10),
    budget: Duration::from_mins(10),
};

/// A planned update of a handset.
#[derive(Debug, Clone, Serialize)]
pub struct HandsetPlan {
    pub device: Identity,
    /// The handset as the device reports it.
    pub handset: Handset,
    /// The version the device offers for the handset, like `5.39`.
    pub offered: String,
    /// What is new in the offered version: the first section of the
    /// release notes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// The class of `DectDoUpdate`, like `critical: the name says update`.
    pub class: String,
    /// See [`WARNING`].
    pub warning: &'static str,
    /// The token to [update](Changer::handset_update) the handset with.
    pub token: String,
    /// Seconds the token is valid.
    pub expires_in: u64,
}

/// Where an update of a handset stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The device accepted the update.
    Accepted,
    /// The handset installs the update: the device still offers it.
    Installing,
    /// The device reports the update as successful and offers it no more.
    Updated,
    /// The device reports that the update failed.
    Failed,
    /// The update is not done within the time to wait.
    Timeout,
    /// The connection broke while the update was sent, so whether the
    /// device got it is unknown.
    Unknown,
}

impl State {
    /// What the state means, for people.
    pub fn meaning(self) -> &'static str {
        match self {
            Self::Accepted => "the device accepted the update of the handset",
            Self::Installing => "the handset installs the update",
            Self::Updated => "the handset installed the update",
            Self::Failed => "the device reports that the update of the handset failed",
            Self::Timeout => "the update of the handset is not done within the time to wait",
            Self::Unknown => {
                "the connection broke while the update was sent; the handset may or may not update"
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
            Self::Installing => "installing",
            Self::Updated => "updated",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::Unknown => "unknown",
        };
        f.write_str(name)
    }
}

/// A state an update of a handset reached, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Phase {
    pub state: State,
    /// Seconds since the update was sent.
    pub after: u64,
}

/// The outcome of an update of a handset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HandsetReport {
    pub device: Identity,
    /// The ID of the handset.
    pub id: String,
    pub name: Option<String>,
    pub model: Option<String>,
    pub outcome: State,
    /// The version the update installs.
    pub offered: String,
    /// Whether the device still offers an update for the handset, as it
    /// reported last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_available: Option<bool>,
    /// Whether the last update of the handset worked, as the device
    /// reported last: `succeeded` or `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_result: Option<String>,
    /// Seconds waited for the handset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waited: Option<u64>,
    /// The states the update went through.
    pub phases: Vec<Phase>,
    /// Why the outcome is [unknown](State::Unknown), or what failed last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// An update of a handset that was sent.
#[derive(Debug)]
pub struct HandsetUpdate {
    report: HandsetReport,
    /// The result of the last update before this one.
    result_before: Option<String>,
    getter: (Service, Action),
    /// When the update was sent.
    sent: Instant,
}

impl HandsetUpdate {
    /// The outcome of sending it: [accepted](State::Accepted) or
    /// [unknown](State::Unknown).
    pub fn report(&self) -> &HandsetReport {
        &self.report
    }
}

impl Changer {
    /// Plans the update the device offers for the handset `id`: checks it
    /// like any [plan](Self::plan), reads the handset and issues a token.
    ///
    /// # Errors
    ///
    /// The errors of [`plan`](Self::plan) and of reading the handset,
    /// [`Error::UnknownHandset`] if the device has no handset `id`, and
    /// [`Error::NoUpdate`] if it offers no update for it, or the handset is
    /// out of reach.
    pub async fn plan_handset_update(&mut self, id: &str) -> Result<HandsetPlan, Error> {
        let arguments = [(ID.to_owned(), id.to_owned())];
        let change = subject(SERVICE, ACTION, &arguments);
        self.checked(change).await?;
        let (_, handset, offered) = match self.offer(id).await {
            Ok(read) => read,
            Err(error) => return Err(self.refuse(change, error)),
        };
        let details = handset_details(&handset, &offered);
        // The token only starts the update of this version.
        let plan = self
            .plan_for(SERVICE, ACTION, &arguments, Some(&offered), Some(&details))
            .await?;
        tracing::info!(?details, "planned the update of a handset");
        Ok(HandsetPlan {
            device: plan.device,
            notes: handset.update_info.as_deref().and_then(notes),
            handset,
            offered,
            class: plan.class,
            warning: WARNING,
            token: plan.token,
            expires_in: plan.expires_in,
        })
    }

    /// Starts the update of the handset `id` with the token of its
    /// [plan](Self::plan_handset_update), once, if the device still offers
    /// the version of the plan.
    ///
    /// # Errors
    ///
    /// The errors of the checks, [`Error::UnknownHandset`],
    /// [`Error::NoUpdate`] if the device offers no update for the handset
    /// any more, [`Error::InvalidToken`] if it offers another version than
    /// the plan, [`Error::State`] if the update cannot be logged, and the
    /// errors of the call other than a broken connection, like a UPnP
    /// error.
    pub async fn handset_update(&mut self, token: &str, id: &str) -> Result<HandsetUpdate, Error> {
        let arguments = [(ID.to_owned(), id.to_owned())];
        let change = subject(SERVICE, ACTION, &arguments);
        let checked = self.checked(change).await?;
        let (getter, handset, offered) = match self.offer(id).await {
            Ok(read) => read,
            Err(error) => return Err(self.refuse(change, error)),
        };
        let mut report = HandsetReport {
            device: checked.identity.clone(),
            id: id.to_owned(),
            name: handset.name.clone(),
            model: handset.model.clone(),
            outcome: State::Accepted,
            offered: offered.clone(),
            update_available: handset.update_available,
            update_result: handset.update_result.clone(),
            waited: None,
            phases: Vec::new(),
            error: None,
        };
        let mut details = handset_details(&handset, &offered);
        details.insert("state".to_owned(), "sending".to_owned());
        tracing::info!(?details, "sending the update of a handset");
        self.log_details(Event::UpdateProgress, change, None, None, Some(&details))?;
        let sent = Instant::now();
        match self.send(&checked, change, token, Some(&offered)).await {
            Ok((service, _)) => {
                tracing::info!("the device answered the update of the handset");
                // Logged as sending already, so a failed log loses nothing.
                let sent = subject(&service, ACTION, &arguments);
                let details = report_details(&report);
                let _ = self.log_details(Event::Applied, sent, None, None, Some(&details));
            }
            Err(Error::Call(generic::Error::Tr064(
                error @ (tr064::Error::Http(_)
                | tr064::Error::Xml(_)
                | tr064::Error::InvalidResponse(_)),
            ))) => {
                tracing::warn!(%error, "the connection broke while the update of a handset was sent");
                report.outcome = State::Unknown;
                report.error = Some(error.to_string());
            }
            Err(error) => {
                tracing::warn!(%error, "the device refused the update of a handset");
                return Err(error);
            }
        }
        report.phases.push(Phase {
            state: report.outcome,
            after: 0,
        });
        Ok(HandsetUpdate {
            result_before: handset.update_result,
            report,
            getter,
            sent,
        })
    }

    /// Waits until an update of a handset is done: reads `GetSpecificDectEntry` every interval until the device
    /// offers no update for it and reports the last update as successful,
    /// or reports it as failed. Calls `progress` with every new state.
    /// Never sends the update again. Also waits after an
    /// [unknown](State::Unknown) answer, since the handset may update
    /// anyway; one that does not within the budget ends in
    /// [`State::Timeout`] then. A read that fails, like one that times out,
    /// is read again.
    pub async fn wait_handset_update(
        &self,
        update: &HandsetUpdate,
        wait: Wait,
        mut progress: impl FnMut(State),
    ) -> HandsetReport {
        let mut report = update.report.clone();
        let start = Instant::now();
        let deadline = start + wait.budget;
        let mut polls = 0_u64;
        // After an unknown answer, nothing shows yet that it installs.
        if report.outcome == State::Accepted {
            self.handset_step(update, &mut report, State::Installing, &mut progress);
        }
        while let Some(limit) = next_read(deadline, wait.interval).await {
            polls += 1;
            let handset = match self.read_handset(update, &report.id, limit, polls).await {
                Ok(handset) => handset,
                Err(error) => {
                    report.error = Some(error);
                    continue;
                }
            };
            if let Some(state) = observe(update, &mut report, &handset) {
                self.handset_step(update, &mut report, state, &mut progress);
                return self.finish_handset(report, start, polls);
            }
            if report.phases.last().map(|p| p.state) != Some(State::Installing) {
                self.handset_step(update, &mut report, State::Installing, &mut progress);
            }
        }
        report.outcome = State::Timeout;
        self.handset_step(update, &mut report, State::Timeout, &mut progress);
        self.finish_handset(report, start, polls)
    }

    /// Reads the handset while waiting, within `limit`; the error text if
    /// that fails.
    async fn read_handset(
        &self,
        update: &HandsetUpdate,
        id: &str,
        limit: Duration,
        polls: u64,
    ) -> Result<Handset, String> {
        let read = tokio::time::timeout(limit, entry(&self.client, &update.getter, id));
        match read.await {
            Ok(Ok(handset)) => {
                tracing::debug!(polls, ?handset, "read the handset");
                Ok(handset)
            }
            Ok(Err(error)) => {
                tracing::debug!(polls, %error, "cannot read the handset");
                Err(error.to_string())
            }
            Err(_) => {
                tracing::debug!(polls, "no answer in time");
                Err("no answer in time".to_owned())
            }
        }
    }

    /// The getter of the handset, the handset and the version the device
    /// offers for it, if it offers one and the handset is in reach.
    async fn offer(&self, id: &str) -> Result<((Service, Action), Handset, String), Error> {
        let (service, scpd) = generic::service(&self.client, SERVICE).await?;
        let action = generic::action(&service, &scpd, GETTER)?.clone();
        let getter = (service, action);
        let handset = entry(&self.client, &getter, id).await?;
        let offered = offered(&handset)?;
        if !handset.active {
            return Err(Error::NoUpdate(format!(
                "the handset {id} is out of reach; put it in reach of the base station first"
            )));
        }
        Ok((getter, handset, offered))
    }

    /// Records a new state of an update of a handset: in the report, the
    /// trace, the audit log, and with `progress`.
    fn handset_step(
        &self,
        update: &HandsetUpdate,
        report: &mut HandsetReport,
        state: State,
        progress: &mut impl FnMut(State),
    ) {
        report.phases.push(Phase {
            state,
            after: update.sent.elapsed().as_secs(),
        });
        tracing::info!(%state, after = ?update.sent.elapsed(), "{}", state.meaning());
        let mut details = report_details(report);
        details.insert("state".to_owned(), state.to_string());
        let arguments = [(ID.to_owned(), report.id.clone())];
        // Progress only; the outcome is logged at the end.
        let _ = self.log_details(
            Event::UpdateProgress,
            subject(SERVICE, ACTION, &arguments),
            None,
            None,
            Some(&details),
        );
        progress(state);
    }

    /// Ends the wait: sets the time waited and logs the outcome.
    fn finish_handset(
        &self,
        mut report: HandsetReport,
        start: Instant,
        polls: u64,
    ) -> HandsetReport {
        report.waited = Some(start.elapsed().as_secs());
        tracing::info!(polls, "stopped waiting");
        let details = report_details(&report);
        let verified = match report.outcome {
            State::Updated => Some(true),
            State::Failed => Some(false),
            _ => None,
        };
        let arguments = [(ID.to_owned(), report.id.clone())];
        // The outcome is returned either way.
        let _ = self.log_details(
            Event::UpdateFinished,
            subject(SERVICE, ACTION, &arguments),
            report.error.clone(),
            verified,
            Some(&details),
        );
        tracing::info!(outcome = %report.outcome, ?details, "the update of the handset ended");
        report
    }
}

/// Reads the handset `id` with `GetSpecificDectEntry`.
async fn entry(
    client: &Client,
    (service, action): &(Service, Action),
    id: &str,
) -> Result<Handset, Error> {
    let arguments = [(ID.to_owned(), id.to_owned())];
    let out = match generic::call(client, service, action, &arguments).await {
        Ok(out) => out,
        Err(generic::Error::Tr064(error)) if error.upnp_code() == Some(INVALID_ARGS) => {
            return Err(Error::UnknownHandset(id.to_owned()));
        }
        Err(error) => return Err(error.into()),
    };
    let values = out
        .into_iter()
        .map(|(name, value)| {
            let value = redact::output(service, &name, &value);
            (name, value)
        })
        .collect();
    let mut handset = telephony::handset(&Values(values));
    // The ID is an input of the getter, not an output.
    handset.id.get_or_insert_with(|| id.to_owned());
    Ok(handset)
}

/// The version the device offers for a handset: the first line of the
/// release notes names it, like `Version 5.39:`.
fn offered(handset: &Handset) -> Result<String, Error> {
    let id = handset.id.as_deref().unwrap_or_default();
    if handset.update_available != Some(true) {
        return Err(Error::NoUpdate(format!(
            "the device offers no update for the handset {id}"
        )));
    }
    let version = handset.update_info.as_deref().and_then(|info| {
        let line = info.lines().find(|line| !line.trim().is_empty())?;
        let version = line.trim().strip_prefix("Version ")?.trim_end_matches(':');
        Some(version.trim().to_owned())
    });
    // It is shown in a command to copy into a shell.
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    match version {
        Some(version) if !version.is_empty() && version.chars().all(plain) => Ok(version),
        _ => Err(Error::NoUpdate(format!(
            "the device does not name the version it offers for the handset {id}"
        ))),
    }
}

/// The first section of release notes, up to the next `Version` line.
fn notes(info: &str) -> Option<String> {
    let mut lines = info.lines();
    let first = lines.next()?;
    let rest = lines.take_while(|line| !line.trim_start().starts_with("Version "));
    let section: Vec<&str> = std::iter::once(first).chain(rest).collect();
    let section = section.join("\n");
    Some(section.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Sleeps until the next read, and returns how long that read may take, or
/// `None` once no time is left for it. A read gets an interval at least,
/// so that the last one is not cut short.
async fn next_read(deadline: Instant, interval: Duration) -> Option<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    tokio::time::sleep(interval.min(left)).await;
    // No time left for a read: it would only time out.
    let left = deadline.saturating_duration_since(Instant::now());
    (!left.is_zero()).then(|| left.max(interval))
}

/// Takes a read of the handset into the report, and returns the outcome
/// if the update is done.
fn observe(update: &HandsetUpdate, report: &mut HandsetReport, handset: &Handset) -> Option<State> {
    report.error = None;
    report.update_available = handset.update_available;
    report.update_result.clone_from(&handset.update_result);
    let state = done(update, handset)?;
    report.outcome = state;
    if state == State::Failed {
        report.error = Some("the device reports the update as failed".to_owned());
    }
    Some(state)
}

/// Whether a read of the handset shows that the update is done:
/// [updated](State::Updated) once the device reports the last update as
/// successful and offers none any more, [failed](State::Failed) once it
/// reports it as failed, unless it had failed before.
fn done(update: &HandsetUpdate, handset: &Handset) -> Option<State> {
    match handset.update_result.as_deref() {
        Some("succeeded") if handset.update_available == Some(false) => Some(State::Updated),
        Some("failed") if update.result_before.as_deref() != Some("failed") => Some(State::Failed),
        _ => None,
    }
}

/// The handset and the offered version, for the audit log.
fn handset_details(handset: &Handset, offered: &str) -> BTreeMap<String, String> {
    let mut details = BTreeMap::new();
    let mut put = |name: &str, value: Option<&String>| {
        if let Some(value) = value {
            details.insert(name.to_owned(), value.clone());
        }
    };
    put("handset", handset.id.as_ref());
    put("model", handset.model.as_ref());
    put("update_result", handset.update_result.as_ref());
    details.insert("offered".to_owned(), offered.to_owned());
    details.insert("active".to_owned(), handset.active.to_string());
    details
}

/// The values of a report for the audit log.
fn report_details(report: &HandsetReport) -> BTreeMap<String, String> {
    let mut details = BTreeMap::new();
    let mut put = |name: &str, value: Option<String>| {
        if let Some(value) = value {
            details.insert(name.to_owned(), value);
        }
    };
    put("outcome", Some(report.outcome.to_string()));
    put("handset", Some(report.id.clone()));
    put("model", report.model.clone());
    put("offered", Some(report.offered.clone()));
    put(
        "update_available",
        report.update_available.map(|a| a.to_string()),
    );
    put("update_result", report.update_result.clone());
    put("waited", report.waited.map(|w| w.to_string()));
    details
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offering(info: &str) -> Handset {
        Handset {
            id: Some("1".to_owned()),
            active: true,
            update_available: Some(true),
            update_info: Some(info.to_owned()),
            ..Handset::default()
        }
    }

    #[test]
    fn reads_the_offered_version() {
        let info = "Version 5.39:\n· New: dark mode\n\nVersion 5.38:\n· Fixed: audio";
        assert_eq!(offered(&offering(info)).unwrap(), "5.39");
        assert_eq!(offered(&offering("\n Version 5.40: \n")).unwrap(), "5.40");
        assert_eq!(notes(info).unwrap(), "Version 5.39:\n· New: dark mode");
        assert_eq!(notes(""), None);
        for info in ["", "New: dark mode", "Version :", "Version 5.39; rm -rf:"] {
            assert!(
                matches!(offered(&offering(info)), Err(Error::NoUpdate(_))),
                "{info:?}"
            );
        }
        let none = Handset {
            update_available: Some(false),
            ..offering(info)
        };
        assert!(matches!(offered(&none), Err(Error::NoUpdate(_))));
    }

    #[test]
    fn names_and_explains_the_states() {
        let states = [
            (State::Accepted, "accepted"),
            (State::Installing, "installing"),
            (State::Updated, "updated"),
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
        assert!(State::Updated.is_success());
        assert!(!State::Failed.is_success());
        assert_eq!(WAIT.budget, Duration::from_mins(10));
    }
}
