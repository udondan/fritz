//! The internet access of a host under the parental controls, and the
//! access profiles of the device.
//!
//! The host list tells for each host whether it may use the internet,
//! whether it is blocked by hand and its access profile. The service
//! `X_AVM-DE_HostFilter` tells the same for one IPv4 address, and in
//! addition the online time the profile allows and the ticket time left.
//! Only its getters are called. Profile and host names are untrusted
//! strings.

use std::net::Ipv4Addr;

use serde::Serialize;

use crate::generic::Error;
use crate::lists::{self, Item, normal_mac};
use crate::read::{Reader, Values};
use crate::status::Host;

/// The service of the parental controls.
const SERVICE: &str = "X_AVM-DE_HostFilter1";

/// An access profile of the parental controls.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Profile {
    /// Like `filtprof1`.
    pub id: String,
    /// The name the user gave it. The built-in profiles for guests and
    /// without restrictions have none.
    pub name: Option<String>,
    /// `Standard`, `Guest`, `Unrestricted` or `Personal`.
    pub kind: Option<String>,
}

impl Profile {
    /// The name, or without one the kind, or else the ID.
    #[must_use]
    pub fn label(&self) -> &str {
        self.name
            .as_deref()
            .or(self.kind.as_deref())
            .unwrap_or(&self.id)
    }
}

/// The internet access of a host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Access {
    /// `granted`, `denied` or `error`, from the block and the profile
    /// together.
    pub internet: Option<String>,
    /// Whether the internet is blocked for the host by hand, regardless of
    /// its profile.
    pub blocked: Option<bool>,
    /// The access profile of the host. Only the ID if the device does not
    /// list the profile.
    pub profile: Option<Profile>,
    /// The online time the profile allows today, in seconds, without the
    /// time of tickets. Left out without a limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_budget: Option<u64>,
    /// The online time used of it, in seconds. Only with a budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_used: Option<u64>,
    /// The online time left of the budget, in seconds. Only with a budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_remaining: Option<u64>,
    /// Whether the hosts of the profile share the budget. Only with a
    /// budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_shared: Option<bool>,
    /// The time left of a ticket that extends the online time, in seconds.
    /// Left out without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket_remaining: Option<u64>,
    /// The number of tickets redeemed in advance. Left out without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tickets_in_advance: Option<u32>,
}

/// Reads the access profiles. `None` if the device has no parental
/// controls or does not let the user read them.
///
/// # Errors
///
/// The errors of reading other than missing parts, see
/// [`Reader::try_read`], and [`Error::InvalidDocument`] for a list that
/// cannot be parsed.
pub async fn profiles(reader: &mut Reader) -> Result<Option<Vec<Profile>>, Error> {
    let Some(values) = reader.try_read(SERVICE, "GetFilterProfiles", &[]).await? else {
        return Ok(None);
    };
    let xml = values.text("NewFilterProfileList").unwrap_or_default();
    parse_profiles(&xml).map(Some)
}

/// Parses the list of access profiles:
/// `<FilterProfileList><FilterProfile><FilterProfileID>…`. An empty text is
/// an empty list.
///
/// # Errors
///
/// [`Error::InvalidDocument`] if it is not such a list.
pub fn parse_profiles(xml: &str) -> Result<Vec<Profile>, Error> {
    if xml.trim().is_empty() {
        return Ok(Vec::new());
    }
    let items = lists::items(xml, "profile list", "FilterProfileList", "FilterProfile")?;
    Ok(items
        .into_iter()
        .filter_map(|item| {
            Some(Profile {
                id: item.text("FilterProfileID")?,
                name: item.text("Name"),
                kind: item.text("FilterProfileType"),
            })
        })
        .collect())
}

/// Reads the internet access of `host`: from its item in the host list,
/// found by MAC address, or by IP address for a host without one, and,
/// while the host is active, from the parental controls for its IPv4
/// address, which also tell the online time. An inactive host can keep an
/// address the device has given to another host since, so the parental
/// controls are not asked for it, and values the host list has win. The
/// profile is named from the list of profiles.
///
/// # Errors
///
/// Like [`profiles`], and the errors of reading the host list.
pub async fn access(reader: &mut Reader, host: &Host) -> Result<Access, Error> {
    let listed = listed(reader, host).await?.unwrap_or_default();
    let ip = host
        .ip
        .as_deref()
        .filter(|ip| host.active && ip.parse::<Ipv4Addr>().is_ok());
    let (entry, wan) = match ip {
        Some(ip) => {
            let input = [("NewIPv4Address", ip)];
            let entry = reader.try_read(SERVICE, "GetHostEntryByIP", &input).await?;
            let wan = reader.try_read(SERVICE, "GetWANAccessByIP", &input).await?;
            (entry.unwrap_or_default(), wan.unwrap_or_default())
        }
        None => (Values::default(), Values::default()),
    };
    let profile = listed
        .text("X_AVM-DE_FilterProfileID")
        .or_else(|| entry.text("NewFilterProfileID"));
    let profile = match profile {
        Some(id) => Some(named(reader, id).await?),
        None => None,
    };
    let time_budget = entry.number("NewTimeMax").filter(|max: &u64| *max > 0);
    let time_used = time_budget.and(entry.number("NewTimeUsed"));
    Ok(Access {
        internet: listed
            .text("X_AVM-DE_WANAccess")
            .or_else(|| wan.text("NewWANAccess"))
            .or_else(|| entry.text("NewWANAccess")),
        blocked: listed
            .flag("X_AVM-DE_Disallow")
            .or_else(|| wan.flag("NewDisallow")),
        profile,
        time_budget,
        time_used,
        time_remaining: time_budget
            .zip(time_used)
            .map(|(max, used)| max.saturating_sub(used)),
        time_shared: time_budget.and(entry.flag("NewIsTimeShared")),
        ticket_remaining: entry
            .number("NewTicketValid")
            .filter(|minutes: &u64| *minutes > 0)
            .map(|minutes| minutes * 60),
        tickets_in_advance: entry
            .number("NewTicketsInAdvance")
            .filter(|tickets: &u32| *tickets > 0),
    })
}

/// The item of `host` in the host list, by MAC address, or by IP address
/// for a host without one if only one item has it. `None` if the device has no host list or the
/// list not the host.
async fn listed(reader: &mut Reader, host: &Host) -> Result<Option<Item>, Error> {
    let xml = reader
        .document(
            "Hosts1",
            "X_AVM-DE_GetHostListPath",
            "NewX_AVM-DE_HostListPath",
        )
        .await?;
    let Some(xml) = xml else { return Ok(None) };
    let items = lists::items(&xml, "host list", "List", "Item")?;
    let mac = host.mac.as_deref().map(normal_mac);
    let by_mac =
        |item: &Item| mac.is_some() && item.text("MACAddress").map(|m| normal_mac(&m)) == mac;
    let by_ip = |item: &Item| host.ip.is_some() && item.text("IPAddress") == host.ip;
    let found = if mac.is_some() {
        items.iter().find(|i| by_mac(i))
    } else {
        // Several rows can share an IP address: then none of them is sure
        // to be the host.
        let mut rows = items.iter().filter(|i| by_ip(i));
        match (rows.next(), rows.next()) {
            (Some(one), None) => Some(one),
            _ => None,
        }
    };
    Ok(found.cloned())
}

/// The profile with the ID `id`, named from the list of profiles. Only the
/// ID if the list does not have it.
async fn named(reader: &mut Reader, id: String) -> Result<Profile, Error> {
    let profiles = profiles(reader).await?.unwrap_or_default();
    Ok(profiles
        .into_iter()
        .find(|p| p.id == id)
        .unwrap_or(Profile {
            id,
            ..Profile::default()
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_profiles() {
        let profile = |name: Option<&str>, kind: Option<&str>| Profile {
            id: "filtprof1".to_owned(),
            name: name.map(str::to_owned),
            kind: kind.map(str::to_owned),
        };
        assert_eq!(profile(Some("Kids"), Some("Personal")).label(), "Kids");
        assert_eq!(profile(None, Some("Guest")).label(), "Guest");
        assert_eq!(profile(None, None).label(), "filtprof1");
    }

    #[test]
    fn parses_profiles() {
        let xml = "<FilterProfileList>\
            <FilterProfile><FilterProfileID>filtprof2</FilterProfileID><Name></Name>\
            <FilterProfileType>Guest</FilterProfileType></FilterProfile>\
            <FilterProfile><Name>no ID</Name></FilterProfile>\
            <FilterProfile><FilterProfileID>filtprof7</FilterProfileID><Name>Kids</Name>\
            <FilterProfileType>Personal</FilterProfileType><TimeTable /></FilterProfile>\
            </FilterProfileList>";
        let profiles = parse_profiles(xml).unwrap();
        assert_eq!(
            profiles,
            [
                Profile {
                    id: "filtprof2".to_owned(),
                    name: None,
                    kind: Some("Guest".to_owned()),
                },
                Profile {
                    id: "filtprof7".to_owned(),
                    name: Some("Kids".to_owned()),
                    kind: Some("Personal".to_owned()),
                },
            ]
        );
        assert_eq!(parse_profiles(" ").unwrap(), Vec::new());
        assert!(parse_profiles("<List/>").is_err());
    }
}
