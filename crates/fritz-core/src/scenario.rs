//! Scenarios: reads, changes and waits, run against a device one after the
//! other and [recorded](record) as a [`Transcript`]. Two transcripts of the
//! same scenario, like one of a real device and one of `fritz-sim`, can be
//! [compared](compare()), to align the simulator with the device.
//!
//! A scenario is a TOML file:
//!
//! ```toml
//! name = "guest network on"
//! # Outputs whose values change on their own: compared by presence only.
//! ignore = ["NewUpTime"]
//!
//! [[step]]
//! read = "WLANConfiguration3:GetInfo"
//!
//! [[step]]
//! change = "WLANConfiguration3:SetEnable"
//! arguments = { NewEnable = "1" }
//!
//! [[step]]
//! wait = "5s"
//! ```
//!
//! A step reads, changes or waits. `read` and `change` name the service and
//! the action, `arguments` gives the inputs as strings, and `wait` takes a
//! [duration](crate::duration::parse) like `500ms`, `5s` or `2m`.
//!
//! The whole scenario is checked before the first step runs: every
//! service and action, that reads only call actions the [policy] classifies
//! as [reads](Class::Read), not personal or secret ones, and that changes
//! pass every check of a [`Changer`]: the permit of the environment, the
//! arguments, and the allow and deny lists. A change is planned and applied
//! with the token of its plan, like any other, and audited.
//!
//! Values from the device are [redacted](crate::redact) as everywhere else,
//! but a transcript of a real device can still be personal, like a raw
//! capture.

pub mod compare;

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tr064::{Action, Service};

use crate::change::reboot::Probe;
use crate::change::{self, Changer};
use crate::generic;
use crate::policy::{self, Class};
use crate::redact;

pub use compare::{Comparison, Finding, compare};

/// Why a scenario was not loaded or run, or a transcript not read or
/// written.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file cannot be read or written.
    #[error("cannot use {}", path.display())]
    File { path: PathBuf, source: io::Error },
    /// The scenario is not valid TOML of a scenario.
    #[error("the scenario is not valid")]
    Syntax(#[from] toml::de::Error),
    /// The transcript is not valid JSON of a transcript.
    #[error("the transcript is not valid")]
    Transcript(#[from] serde_json::Error),
    /// The scenario has no steps.
    #[error("the scenario has no steps")]
    Empty,
    /// A step is not valid.
    #[error("step {number}: {reason}")]
    Step { number: usize, reason: String },
    /// A step is refused by the checks, before anything was called.
    #[error("step {number} ({step}) is refused")]
    Refused {
        number: usize,
        step: String,
        source: change::Error,
    },
    /// The run stopped, like when the token of a change cannot be saved.
    #[error(transparent)]
    Change(#[from] change::Error),
}

/// A step of a scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    /// Calls an action that reads.
    Read {
        service: String,
        action: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        arguments: BTreeMap<String, String>,
    },
    /// Plans and applies a change.
    Change {
        service: String,
        action: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        arguments: BTreeMap<String, String>,
    },
    /// Waits.
    Wait { milliseconds: u64 },
}

impl fmt::Display for Step {
    /// Like `read WLANConfiguration3:GetInfo`, `change
    /// WLANConfiguration3:SetEnable NewEnable=1` or `wait 5s`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, service, action, arguments) = match self {
            Self::Read {
                service,
                action,
                arguments,
            } => ("read", service, action, arguments),
            Self::Change {
                service,
                action,
                arguments,
            } => ("change", service, action, arguments),
            Self::Wait { milliseconds } if milliseconds % 1000 == 0 => {
                return write!(f, "wait {}s", milliseconds / 1000);
            }
            Self::Wait { milliseconds } => return write!(f, "wait {milliseconds}ms"),
        };
        write!(f, "{kind} {service}:{action}")?;
        for (name, value) in arguments {
            write!(f, " {name}={}", redact::value(name, value))?;
        }
        Ok(())
    }
}

impl Step {
    /// The step with its arguments as they may be shown and stored, see
    /// [`redact::value`].
    fn redacted(&self) -> Self {
        let hide = |arguments: &BTreeMap<String, String>| {
            arguments
                .iter()
                .map(|(name, value)| (name.clone(), redact::value(name, value)))
                .collect()
        };
        match self {
            Self::Read {
                service,
                action,
                arguments,
            } => Self::Read {
                service: service.clone(),
                action: action.clone(),
                arguments: hide(arguments),
            },
            Self::Change {
                service,
                action,
                arguments,
            } => Self::Change {
                service: service.clone(),
                action: action.clone(),
                arguments: hide(arguments),
            },
            Self::Wait { milliseconds } => Self::Wait {
                milliseconds: *milliseconds,
            },
        }
    }
}

/// A scenario: a name, the outputs to compare by presence only, and the
/// steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scenario {
    pub name: String,
    /// Output names whose values change on their own, like `NewUpTime`.
    pub ignore: Vec<String>,
    pub steps: Vec<Step>,
}

/// A scenario as it is written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    name: String,
    #[serde(default)]
    ignore: Vec<String>,
    #[serde(default)]
    step: Vec<WrittenStep>,
}

/// A step as it is written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenStep {
    read: Option<String>,
    change: Option<String>,
    wait: Option<String>,
    #[serde(default)]
    arguments: BTreeMap<String, String>,
}

impl Scenario {
    /// Loads a scenario from a TOML file, see [`parse`](Self::parse).
    ///
    /// # Errors
    ///
    /// [`Error::File`] if the file cannot be read, and the errors of
    /// [`parse`](Self::parse).
    pub fn load(path: &Path) -> Result<Self, Error> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::File {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&text)
    }

    /// Parses a scenario from TOML. Checks what can be checked without a
    /// device: the fields, the references like `Service:Action`, and the
    /// durations.
    ///
    /// # Errors
    ///
    /// [`Error::Syntax`], [`Error::Empty`] or [`Error::Step`] if it is not
    /// valid.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let written: Written = toml::from_str(text)?;
        if written.step.is_empty() {
            return Err(Error::Empty);
        }
        let steps = written
            .step
            .into_iter()
            .enumerate()
            .map(|(i, step)| {
                step.parse().map_err(|reason| Error::Step {
                    number: i + 1,
                    reason,
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            name: written.name,
            ignore: written.ignore,
            steps,
        })
    }
}

impl WrittenStep {
    fn parse(self) -> Result<Step, String> {
        match (self.read, self.change, self.wait) {
            (Some(reference), None, None) => {
                let (service, action) = reference_of(&reference)?;
                Ok(Step::Read {
                    service,
                    action,
                    arguments: self.arguments,
                })
            }
            (None, Some(reference), None) => {
                let (service, action) = reference_of(&reference)?;
                Ok(Step::Change {
                    service,
                    action,
                    arguments: self.arguments,
                })
            }
            (None, None, Some(wait)) if self.arguments.is_empty() => {
                let duration = crate::duration::parse(&wait)?;
                Ok(Step::Wait {
                    milliseconds: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                })
            }
            _ => Err(
                "needs one of read, change and wait, and arguments only with read or change"
                    .to_owned(),
            ),
        }
    }
}

/// The service and the action of a reference like
/// `WLANConfiguration3:GetInfo`. The service can be any reference
/// [`Service::matches`] accepts, also one with colons.
fn reference_of(reference: &str) -> Result<(String, String), String> {
    match reference.rsplit_once(':') {
        Some((service, action)) if !service.is_empty() && !action.is_empty() => {
            Ok((service.to_owned(), action.to_owned()))
        }
        _ => Err(format!("{reference:?} is not like Service:Action")),
    }
}

/// The device a transcript was recorded from, as `DeviceInfo:GetInfo`
/// answers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// The model, like `FRITZ!Box 7690`.
    pub model: Option<String>,
    /// The installed firmware, like `285.08.25`.
    pub firmware: Option<String>,
}

impl fmt::Display for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let model = self.model.as_deref().unwrap_or("?");
        let firmware = self.firmware.as_deref().unwrap_or("?");
        write!(f, "{model} {firmware}")
    }
}

/// What a step got from the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    /// The output arguments of a read. For a change, the values a getter
    /// returns of its inputs afterwards, `verified` with `yes`, `no` or
    /// `unknown`, and the side effects like `GetInfo.NewStatus` with
    /// `Up -> Disabled`.
    Outputs { outputs: BTreeMap<String, String> },
    /// The device answered with a UPnP fault.
    Fault { code: u16, description: String },
    /// The call failed without an answer of the action: `connect`,
    /// `timeout` or `http` if no answer came, `http <status>` for an HTTP
    /// status, `auth` if the login failed, `tls` for another certificate,
    /// else `other`.
    Error { class: String, message: String },
    /// A wait is over.
    Waited,
}

impl Outcome {
    /// The outcome of a call that failed.
    fn failed(error: &generic::Error) -> Self {
        match error {
            generic::Error::Fault { fault, description } => Self::Fault {
                code: fault.code(),
                description: redact::value("", description),
            },
            generic::Error::Tr064(tr064::Error::Upnp { code, description }) => Self::Fault {
                code: *code,
                description: redact::value("", description),
            },
            generic::Error::Tr064(error) => Self::Error {
                class: class(error),
                message: redact::value("", &error.to_string()),
            },
            error => Self::Error {
                class: "other".to_owned(),
                message: redact::value("", &error.to_string()),
            },
        }
    }

    /// The outcome of an applied change.
    fn changed(outcome: &change::Outcome) -> Self {
        let mut outputs: BTreeMap<String, String> = outcome
            .checks
            .iter()
            .filter_map(|c| Some((c.argument.clone(), c.actual.clone()?)))
            .collect();
        let verified = match outcome.verified {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unknown",
        };
        outputs.insert("verified".to_owned(), verified.to_owned());
        for effect in &outcome.side_effects {
            let before = effect.before.as_deref().unwrap_or("(none)");
            let after = effect.after.as_deref().unwrap_or("(none)");
            outputs.insert(
                format!("{}.{}", effect.getter, effect.argument),
                format!("{before} -> {after}"),
            );
        }
        Self::Outputs { outputs }
    }

    /// The kind in a few words, like `outputs`, `fault 820` or `error
    /// connect`.
    pub fn summary(&self) -> String {
        match self {
            Self::Outputs { .. } => "outputs".to_owned(),
            Self::Fault { code, .. } => format!("fault {code}"),
            Self::Error { class, .. } => format!("error {class}"),
            Self::Waited => "waited".to_owned(),
        }
    }
}

/// The class of an error of a call without an answer of the action.
fn class(error: &tr064::Error) -> String {
    match error {
        tr064::Error::Http(error) => http_class(error.is_connect(), error.is_timeout()).to_owned(),
        tr064::Error::Status { status, .. } => format!("http {status}"),
        tr064::Error::CredentialsRequired
        | tr064::Error::AuthenticationFailed
        | tr064::Error::UnsupportedAuth(_) => "auth".to_owned(),
        tr064::Error::CertificateMismatch { .. } => "tls".to_owned(),
        _ => "other".to_owned(),
    }
}

/// The class of a request that got no answer.
fn http_class(connect: bool, timeout: bool) -> &'static str {
    match (connect, timeout) {
        (true, _) => "connect",
        (false, true) => "timeout",
        (false, false) => "http",
    }
}

/// A step that ran, with what it got and how long it took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub step: Step,
    pub outcome: Outcome,
    /// Milliseconds the step took.
    pub elapsed_ms: u64,
}

/// A recorded run of a scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    /// The name of the scenario.
    pub scenario: String,
    /// The outputs to compare by presence only.
    pub ignore: Vec<String>,
    /// The version of `fritz` that recorded it.
    pub fritz: String,
    /// When the run started, in seconds since the Unix epoch.
    pub started: u64,
    pub device: Device,
    pub steps: Vec<Entry>,
}

impl Transcript {
    /// Reads a transcript from a JSON file.
    ///
    /// # Errors
    ///
    /// [`Error::File`] if the file cannot be read, [`Error::Transcript`] if
    /// it is not a transcript.
    pub fn load(path: &Path) -> Result<Self, Error> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::File {
            path: path.to_owned(),
            source,
        })?;
        Ok(serde_json::from_str(&text)?)
    }

    /// Writes the transcript to a JSON file.
    ///
    /// # Errors
    ///
    /// [`Error::File`] if the file cannot be written.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        std::fs::write(path, text).map_err(|source| Error::File {
            path: path.to_owned(),
            source,
        })
    }
}

/// A step that passed the checks.
enum Checked {
    Read {
        service: Service,
        action: Action,
        arguments: Vec<(String, String)>,
    },
    Change {
        service: String,
        action: String,
        arguments: Vec<(String, String)>,
    },
    Wait(Duration),
}

/// Runs a scenario against the device of `changer`, and records what the
/// device answers. Checks every step first, and calls nothing if one is
/// refused. A step whose call fails is recorded with the fault or error,
/// and the run goes on. Calls `progress` after each step, with its number
/// from 1.
///
/// # Errors
///
/// [`Error::Refused`] if a step does not pass the checks, the errors of
/// reading the model and firmware, and [`Error::Change`] if a change cannot
/// be planned or applied for another reason than its call, like a state
/// directory that cannot be written.
pub async fn record(
    changer: &mut Changer,
    scenario: &Scenario,
    version: &str,
    mut progress: impl FnMut(usize, &Entry),
) -> Result<Transcript, Error> {
    let mut checked = Vec::with_capacity(scenario.steps.len());
    for (i, step) in scenario.steps.iter().enumerate() {
        let step_checked = check(changer, step)
            .await
            .map_err(|source| Error::Refused {
                number: i + 1,
                step: step.to_string(),
                source,
            })?;
        checked.push(step_checked);
    }
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let client = changer.client();
    let info = Probe::new(client).await?.read(client).await?;
    let device = Device {
        model: info.model,
        firmware: info.version,
    };
    let mut steps = Vec::with_capacity(checked.len());
    for (i, (step, checked)) in scenario.steps.iter().zip(&checked).enumerate() {
        let start = Instant::now();
        let outcome = run(changer, checked).await?;
        let entry = Entry {
            step: step.redacted(),
            outcome,
            elapsed_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        progress(i + 1, &entry);
        steps.push(entry);
    }
    Ok(Transcript {
        scenario: scenario.name.clone(),
        ignore: scenario.ignore.clone(),
        fritz: version.to_owned(),
        started,
        device,
        steps,
    })
}

/// Checks a step before anything is called.
async fn check(changer: &mut Changer, step: &Step) -> Result<Checked, change::Error> {
    match step {
        Step::Read {
            service,
            action,
            arguments,
        } => {
            let arguments = pairs(arguments);
            let (service, scpd) = generic::service(changer.client(), service).await?;
            let action = generic::action(&service, &scpd, action)?.clone();
            let class = policy::classify(&service, &action);
            if class != Class::Read {
                let action = action.name;
                return Err(generic::Error::Refused { action, class }.into());
            }
            generic::check_arguments(&action, &arguments)?;
            Ok(Checked::Read {
                service,
                action,
                arguments,
            })
        }
        Step::Change {
            service,
            action,
            arguments,
        } => {
            let arguments = pairs(arguments);
            changer.validate(service, action, &arguments).await?;
            Ok(Checked::Change {
                service: service.clone(),
                action: action.clone(),
                arguments,
            })
        }
        Step::Wait { milliseconds } => Ok(Checked::Wait(Duration::from_millis(*milliseconds))),
    }
}

/// Runs a checked step.
async fn run(changer: &mut Changer, checked: &Checked) -> Result<Outcome, Error> {
    match checked {
        Checked::Read {
            service,
            action,
            arguments,
        } => Ok(
            match generic::call(changer.client(), service, action, arguments).await {
                // Like the event log of `DeviceInfo:GetInfo`: personal. The
                // serial number identifies the device and is hidden.
                Ok(outputs) => Outcome::Outputs {
                    outputs: outputs
                        .into_iter()
                        .filter(|(name, _)| !policy::is_personal_output(name))
                        .map(|(name, value)| {
                            let value = if name == "NewSerialNumber" {
                                redact::HIDDEN.to_owned()
                            } else {
                                value
                            };
                            (name, value)
                        })
                        .collect(),
                },
                Err(error) => Outcome::failed(&error),
            },
        ),
        Checked::Change {
            service,
            action,
            arguments,
        } => apply(changer, service, action, arguments).await,
        Checked::Wait(duration) => {
            tokio::time::sleep(*duration).await;
            Ok(Outcome::Waited)
        }
    }
}

/// Plans a change and applies it with the token of the plan.
async fn apply(
    changer: &mut Changer,
    service: &str,
    action: &str,
    arguments: &[(String, String)],
) -> Result<Outcome, Error> {
    let applied = match changer.plan(service, action, arguments).await {
        Ok(plan) => changer.apply(service, action, arguments, &plan.token).await,
        Err(error) => Err(error),
    };
    match applied {
        Ok(outcome) => Ok(Outcome::changed(&outcome)),
        Err(change::Error::Call(error)) => Ok(Outcome::failed(&error)),
        Err(error) => Err(error.into()),
    }
}

fn pairs(arguments: &BTreeMap<String, String>) -> Vec<(String, String)> {
    arguments
        .iter()
        .map(|(n, v)| (n.clone(), v.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change::{Check, SideEffect};
    use crate::fault::Fault;
    use crate::identity::Identity;

    fn error(class: &str, message: &str) -> Outcome {
        Outcome::Error {
            class: class.to_owned(),
            message: message.to_owned(),
        }
    }

    #[test]
    fn records_failed_calls() {
        let fault = generic::Error::Fault {
            fault: Fault::ConfirmationRequired,
            description: "second factor".to_owned(),
        };
        assert_eq!(
            Outcome::failed(&fault),
            Outcome::Fault {
                code: 866,
                description: "second factor".to_owned()
            }
        );
        let status = tr064::Error::Status {
            status: 500,
            url: "http://192.0.2.1".to_owned(),
        };
        assert_eq!(
            Outcome::failed(&generic::Error::Tr064(status)),
            error("http 500", "HTTP status 500 from http://192.0.2.1")
        );
        let auth = generic::Error::Tr064(tr064::Error::AuthenticationFailed);
        assert_eq!(
            Outcome::failed(&auth),
            error("auth", "the device rejected the credentials")
        );
        let tls = tr064::Error::CertificateMismatch {
            expected: tr064::Fingerprint::of(b"pinned"),
            found: tr064::Fingerprint::of(b"found"),
        };
        let message = tls.to_string();
        assert_eq!(
            Outcome::failed(&generic::Error::Tr064(tls)),
            error("tls", &message)
        );
        let invalid = generic::Error::Tr064(tr064::Error::InvalidResponse("empty".to_owned()));
        assert_eq!(
            Outcome::failed(&invalid),
            error("other", "invalid response: empty")
        );
        let unknown = generic::Error::UnknownAction {
            service: "DeviceInfo1".to_owned(),
            action: "Nothing".to_owned(),
        };
        assert_eq!(
            Outcome::failed(&unknown),
            error("other", "DeviceInfo1 has no action Nothing")
        );
    }

    #[test]
    fn classes_requests_without_an_answer() {
        assert_eq!(http_class(true, false), "connect");
        assert_eq!(http_class(true, true), "connect");
        assert_eq!(http_class(false, true), "timeout");
        assert_eq!(http_class(false, false), "http");
    }

    #[test]
    fn records_changes() {
        let mut outcome = change::Outcome {
            device: Identity::of("uuid:1", "1"),
            service: "WLANConfiguration1".to_owned(),
            action: "SetEnable".to_owned(),
            checks: vec![Check {
                argument: "NewEnable".to_owned(),
                expected: "1".to_owned(),
                actual: None,
            }],
            verified: None,
            side_effects: vec![SideEffect {
                getter: "GetInfo".to_owned(),
                argument: "NewChannel".to_owned(),
                before: None,
                after: None,
            }],
        };
        let mut outputs = BTreeMap::from([
            ("verified".to_owned(), "unknown".to_owned()),
            (
                "GetInfo.NewChannel".to_owned(),
                "(none) -> (none)".to_owned(),
            ),
        ]);
        assert_eq!(
            Outcome::changed(&outcome),
            Outcome::Outputs {
                outputs: outputs.clone()
            }
        );
        outcome.verified = Some(false);
        outputs.insert("verified".to_owned(), "no".to_owned());
        assert_eq!(Outcome::changed(&outcome), Outcome::Outputs { outputs });
    }

    #[test]
    fn shows_steps_and_devices() {
        assert_eq!(Step::Wait { milliseconds: 5000 }.to_string(), "wait 5s");
        assert_eq!(Step::Wait { milliseconds: 1500 }.to_string(), "wait 1500ms");
        let change = Step::Change {
            service: "WLANConfiguration3".to_owned(),
            action: "SetEnable".to_owned(),
            arguments: BTreeMap::from([("NewEnable".to_owned(), "1".to_owned())]),
        };
        assert_eq!(
            change.to_string(),
            "change WLANConfiguration3:SetEnable NewEnable=1"
        );
        assert_eq!(Device::default().to_string(), "? ?");
        assert_eq!(error("auth", "").summary(), "error auth");
        assert_eq!(Outcome::Waited.summary(), "waited");
    }
}
