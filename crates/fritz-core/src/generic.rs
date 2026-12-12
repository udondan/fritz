//! Generic access to the services of a device: describing their actions and
//! calling those that only read. Every call is checked against the
//! [policy] before anything is sent, and its answer is
//! [redacted](crate::redact).

use tr064::{Action, Client, Scpd, Service};

use crate::fault::Fault;
use crate::policy::{self, Class};
use crate::redact;

/// Why an action was not called.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Tr064(tr064::Error),
    /// The device answered with a fault about the user, like a missing
    /// right or a second factor.
    #[error("{fault}")]
    Fault { fault: Fault, description: String },
    #[error("{service} has no action {action}")]
    UnknownAction { service: String, action: String },
    #[error("{action} is {class}; only actions that read are called")]
    Refused { action: String, class: Class },
    #[error("{action} has no input {argument}")]
    UnknownArgument { action: String, argument: String },
    #[error("{action} needs the input {argument}")]
    MissingArgument { action: String, argument: String },
    #[error("{action} got the input {argument} more than once")]
    DuplicateArgument { action: String, argument: String },
    #[error("the {document} of the device is not valid: {reason}")]
    InvalidDocument {
        document: &'static str,
        reason: String,
    },
}

impl From<tr064::Error> for Error {
    fn from(error: tr064::Error) -> Self {
        match (Fault::of(&error), error) {
            (Some(fault), tr064::Error::Upnp { description, .. }) => {
                if let Some(wait) = fault.retry_after() {
                    let (status, retry_after_seconds) = (fault.status(), wait.as_secs());
                    tracing::debug!(status, retry_after_seconds, "the device asks to wait");
                }
                Self::Fault { fault, description }
            }
            (_, error) => Self::Tr064(error),
        }
    }
}

/// Finds a service by any reference [`Service::matches`] accepts, and reads
/// its SCPD. Both documents need no login.
///
/// # Errors
///
/// The errors of reading the device description and the SCPD, and of
/// finding the service.
pub async fn service(client: &Client, reference: &str) -> Result<(Service, Scpd), Error> {
    let description = client.description().await?;
    let service = description.service(reference)?.clone();
    let scpd = client.scpd(&service).await?;
    Ok((service, scpd))
}

/// The action of a service with the given name.
///
/// # Errors
///
/// [`Error::UnknownAction`] if the service has no such action.
pub fn action<'a>(service: &Service, scpd: &'a Scpd, name: &str) -> Result<&'a Action, Error> {
    scpd.action(name).ok_or_else(|| Error::UnknownAction {
        service: service.service_id.clone(),
        action: name.to_owned(),
    })
}

/// Checks a call before it is made: the action only reads, and the
/// arguments are exactly its inputs.
///
/// # Errors
///
/// [`Error::Refused`] for an action that does not only read, and
/// [`Error::UnknownArgument`] or [`Error::MissingArgument`] if the
/// arguments do not match the inputs.
pub fn check(
    service: &Service,
    action: &Action,
    arguments: &[(String, String)],
) -> Result<(), Error> {
    let class = policy::classify(service, action);
    if !class.is_read() {
        return Err(Error::Refused {
            action: action.name.clone(),
            class,
        });
    }
    check_arguments(action, arguments)
}

/// Checks that the arguments are exactly the inputs of an action.
///
/// # Errors
///
/// [`Error::UnknownArgument`], [`Error::MissingArgument`] or
/// [`Error::DuplicateArgument`] if they are
/// not.
pub fn check_arguments(action: &Action, arguments: &[(String, String)]) -> Result<(), Error> {
    if let Some((name, _)) = arguments
        .iter()
        .find(|(name, _)| !action.inputs().any(|a| &a.name == name))
    {
        return Err(Error::UnknownArgument {
            action: action.name.clone(),
            argument: name.clone(),
        });
    }
    if let Some(input) = action
        .inputs()
        .find(|a| !arguments.iter().any(|(name, _)| *name == a.name))
    {
        return Err(Error::MissingArgument {
            action: action.name.clone(),
            argument: input.name.clone(),
        });
    }
    if let Some((_, (name, _))) = arguments
        .iter()
        .enumerate()
        .find(|(i, (name, _))| arguments[..*i].iter().any(|(n, _)| n == name))
    {
        return Err(Error::DuplicateArgument {
            action: action.name.clone(),
            argument: name.clone(),
        });
    }
    Ok(())
}

/// Calls an action after [checking](check) it, and returns its output
/// arguments with secrets [hidden](redact::output).
///
/// # Errors
///
/// The errors of [`check`] and of the call.
pub async fn call(
    client: &Client,
    service: &Service,
    action: &Action,
    arguments: &[(String, String)],
) -> Result<Vec<(String, String)>, Error> {
    let out = send(client, service, action, arguments).await?;
    Ok(out
        .into_iter()
        .map(|(name, value)| {
            let value = redact::output(service, &name, &value);
            (name, value)
        })
        .collect())
}

/// Calls an action after [checking](check) it, and returns its output
/// arguments as they are. Only for values that never leave the crate, like
/// the session IDs in the paths of list documents.
/// The arguments in the order of the inputs in the SCPD, which some
/// devices expect in the SOAP envelope. Arguments that are no input come
/// last, in their order.
pub(crate) fn in_order<'a>(
    action: &Action,
    arguments: &'a [(String, String)],
) -> Vec<(&'a str, &'a str)> {
    let mut ordered: Vec<(&str, &str)> = arguments
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    ordered.sort_by_key(|(name, _)| {
        action
            .inputs()
            .position(|a| a.name == *name)
            .unwrap_or(usize::MAX)
    });
    ordered
}

pub(crate) async fn send(
    client: &Client,
    service: &Service,
    action: &Action,
    arguments: &[(String, String)],
) -> Result<Vec<(String, String)>, Error> {
    check(service, action, arguments)?;
    let arguments = in_order(action, arguments);
    Ok(client
        .call(service, &action.name, &arguments)
        .await?
        .into_iter()
        .collect())
}

#[cfg(test)]
mod tests {
    use tr064::{Argument, Direction};

    use super::*;

    #[test]
    fn puts_arguments_in_the_order_of_the_inputs() {
        let argument = |name: &str, direction| Argument {
            name: name.to_owned(),
            direction,
            related_state_variable: String::new(),
        };
        let action = Action {
            name: "SetThing".to_owned(),
            arguments: vec![
                argument("NewZeta", Direction::In),
                argument("NewOut", Direction::Out),
                argument("NewAlpha", Direction::In),
            ],
        };
        let given = [
            ("NewAlpha".to_owned(), "a".to_owned()),
            ("NewOther".to_owned(), "o".to_owned()),
            ("NewZeta".to_owned(), "z".to_owned()),
        ];
        assert_eq!(
            in_order(&action, &given),
            [("NewZeta", "z"), ("NewAlpha", "a"), ("NewOther", "o")]
        );
    }
}
