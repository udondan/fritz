//! `fritz hosts`: the host table, or one host with all details, found by
//! its name or address, and with `--access` its internet access.
//! `fritz profiles`: the access profiles of the parental controls.

use std::io::Write;
use std::slice;

use anyhow::{Context as _, bail};
use clap::{ArgGroup, Args};
use fritz_core::access::{self, Access, Profile};
use fritz_core::host::{self, Attachment, Detail, Lookup};
use fritz_core::read::Reader;
use fritz_core::status::{self, Host};

use super::{duration, host_table, pairs, rates, reader, shortfall, table, yes_no};
use crate::context::Context;
use crate::output::{Format, show};

/// The filters of `fritz hosts`.
#[derive(Debug, Args)]
#[command(group = ArgGroup::new("one").args(["name", "mac", "ip"]))]
pub(crate) struct HostsArgs {
    /// Only the hosts with this name, ignoring case: the hosts with exactly
    /// this name, or if there are none, the hosts whose name contains it.
    /// One host is shown with all details.
    #[arg(conflicts_with_all = ["mac", "ip", "search"])]
    name: Option<String>,
    /// The host with this MAC address, with all details.
    #[arg(long, value_name = "MAC", value_parser = Lookup::mac, conflicts_with_all = ["ip", "search"])]
    mac: Option<Lookup>,
    /// The host with this IPv4 address, with all details.
    #[arg(long, value_name = "IP", value_parser = Lookup::ip, conflicts_with = "search")]
    ip: Option<Lookup>,
    /// Only the hosts whose name, IP or MAC address contains this text,
    /// ignoring case.
    #[arg(long, value_name = "TEXT")]
    search: Option<String>,
    /// Only the hosts that are connected now.
    #[arg(long)]
    active: bool,
    /// Also the internet access of the one host: allowed or blocked, its
    /// access profile, and the online time and ticket time left where the
    /// device reports them. Needs a host by name, --mac or --ip.
    #[arg(long, requires = "one")]
    access: bool,
}

/// Prints the hosts that match the filters, or one host with all details.
/// Fails if a lookup by name or address finds no host.
pub(crate) async fn hosts(
    context: &Context,
    args: HostsArgs,
    format: Format,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let mut reader = reader(context).await?;
    let which = if args.active { "active host" } else { "host" };
    if let Some(lookup) = args.mac.or(args.ip) {
        let detail = host::lookup(&mut reader, &lookup)
            .await
            .context("cannot read the host")?
            .filter(|d| !args.active || d.host.active)
            .with_context(|| format!("no {which} has {lookup}"))?;
        let detail = complete(context, &mut reader, detail, args.access).await?;
        return show(&detail, format, out, host_detail);
    }
    let mut hosts = status::hosts(&mut reader)
        .await
        .context("cannot read the hosts")?;
    eprint!("{}", shortfall(&hosts));
    hosts.hosts.retain(|h| {
        (!args.active || h.active) && args.search.as_deref().is_none_or(|s| host::contains(h, s))
    });
    if let Some(name) = &args.name {
        hosts.hosts = host::named(hosts.hosts, name);
        match hosts.hosts.pop() {
            None => bail!("no {which} is named {name:?}"),
            Some(found) if hosts.hosts.is_empty() => {
                let detail = host::detail(&mut reader, found)
                    .await
                    .context("cannot read the host")?;
                let detail = complete(context, &mut reader, detail, args.access).await?;
                return show(&detail, format, out, host_detail);
            }
            Some(_) if args.access => bail!(
                "{} {which}s are named {name:?}, give one by --mac or --ip",
                hosts.hosts.len() + 1
            ),
            Some(found) => hosts.hosts.push(found),
        }
    }
    add_addressing(context, &mut hosts.hosts).await;
    show(&hosts, format, out, host_table)
}

/// Adds to one host how it got its address, and with `access` its
/// internet access.
async fn complete(
    context: &Context,
    reader: &mut Reader,
    mut detail: Detail,
    access: bool,
) -> anyhow::Result<Detail> {
    if access {
        host::add_access(reader, &mut detail)
            .await
            .context("cannot read the internet access of the host")?;
    }
    add_addressing(context, slice::from_mut(&mut detail.host)).await;
    Ok(detail)
}

/// Prints the access profiles of the parental controls. Fails if the
/// device has none or does not let the user read them.
pub(crate) async fn profiles(
    context: &Context,
    format: Format,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let mut reader = reader(context).await?;
    let profiles = access::profiles(&mut reader)
        .await
        .context("cannot read the access profiles")?
        .context("the device has no access profiles, or the user may not read them")?;
    show(&profiles, format, out, |p, out| profile_table(p, out))
}

/// The access profiles, one row each.
fn profile_table(profiles: &[Profile], out: &mut impl Write) -> anyhow::Result<()> {
    let rows = profiles.iter().map(|p| {
        vec![
            p.id.clone(),
            p.name.clone().unwrap_or_default(),
            p.kind.clone().unwrap_or_default(),
        ]
    });
    table(&["ID", "NAME", "TYPE"], rows, out)
}

/// Adds how the hosts got their addresses, from the web interface, see
/// [`host::add_addressing`]. Without a login to the web interface, or if
/// reading fails, the hosts stay as they are: the rest of the hosts does not
/// need the web interface.
pub(crate) async fn add_addressing(context: &Context, hosts: &mut [Host]) {
    let Ok(session) = context.session().await else {
        return;
    };
    let read = host::add_addressing(&session, hosts).await;
    // Ends the session even if reading failed.
    let logout = session.logout().await;
    if let Err(error) = read.and(logout) {
        tracing::debug!(%error, "no addressing of the hosts");
    }
}

/// One host with all details, a line for each.
fn host_detail(detail: &Detail, out: &mut impl Write) -> anyhow::Result<()> {
    let host = &detail.host;
    let access = detail.access.as_ref();
    let internet = access
        .and_then(|a| a.internet.clone())
        .or_else(|| host.internet_access.clone());
    pairs(
        &[
            ("Name", host.name.clone()),
            ("IP", host.ip.clone()),
            ("MAC", host.mac.clone()),
            ("Active", Some(yes_no(host.active))),
            ("Last seen", host.last_seen.clone()),
            ("Address source", host.address_source.clone()),
            ("Permanent address", host.permanent_address.map(yes_no)),
            ("Lease remaining", detail.lease_remaining.map(duration)),
            ("Interface", host.interface.clone()),
            ("Speed", host.speed.map(|s| format!("{s} Mbit/s"))),
            ("Guest", host.guest.map(yes_no)),
            ("Internet", internet),
            ("Blocked", access.and_then(|a| a.blocked).map(yes_no)),
            (
                "Profile",
                access.and_then(|a| a.profile.as_ref()).map(profile),
            ),
            ("Online time", access.and_then(online_time)),
            (
                "Ticket left",
                access.and_then(|a| a.ticket_remaining).map(duration),
            ),
            (
                "Tickets ahead",
                access
                    .and_then(|a| a.tickets_in_advance)
                    .map(|n| n.to_string()),
            ),
            ("Attached to", detail.attached_to.as_ref().map(attachment)),
        ],
        out,
    )
}

/// A profile by its name and ID, like `Kids (filtprof7361)`, or its ID
/// alone.
fn profile(profile: &Profile) -> String {
    let label = profile.label();
    if label == profile.id {
        label.to_owned()
    } else {
        format!("{label} ({})", profile.id)
    }
}

/// The online time of a budget, like `30m of 2h 0m used, 1h 30m left,
/// shared`, or only the budget if the device does not say how much is
/// used. `None` without a budget.
fn online_time(access: &Access) -> Option<String> {
    let budget = access.time_budget?;
    let shared = if access.time_shared == Some(true) {
        ", shared"
    } else {
        ""
    };
    let Some(used) = access.time_used else {
        return Some(format!("{} budget{shared}", duration(budget)));
    };
    let left = access.time_remaining.unwrap_or_default();
    Some(format!(
        "{} of {} used, {} left{shared}",
        duration(used),
        duration(budget),
        duration(left)
    ))
}

/// The node a host is connected to and how, like
/// `device-50, WLAN 5 GHz ↓ 866.7 Mbit/s  ↑ 433.3 Mbit/s`.
fn attachment(attachment: &Attachment) -> String {
    // A LAN link reports no rates, as 0.
    let rates = rates(attachment.rate_down, attachment.rate_up).filter(|_| {
        attachment.rate_down.unwrap_or_default() + attachment.rate_up.unwrap_or_default() > 0
    });
    let link = [attachment.kind.clone(), attachment.band.clone(), rates]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let node = attachment.node.as_deref().unwrap_or("?");
    if link.is_empty() {
        node.to_owned()
    } else {
        format!("{node}, {link}")
    }
}

#[cfg(test)]
mod tests {
    use fritz_core::status::Host;

    use super::super::tests::text;
    use super::*;

    #[test]
    fn prints_a_host_with_all_details() {
        let detail = Detail {
            host: Host {
                name: Some("device-2".to_owned()),
                ip: Some("192.0.2.2".to_owned()),
                mac: Some("AA:BB:CC:00:00:03".to_owned()),
                active: true,
                interface: Some("802.11".to_owned()),
                address_source: Some("DHCP".to_owned()),
                permanent_address: Some(true),
                last_seen: Some("2026-11-26T18:05:42Z".to_owned()),
                guest: Some(false),
                internet_access: Some("granted".to_owned()),
                speed: Some(866),
            },
            lease_remaining: Some(3 * 3600 + 120),
            attached_to: Some(Attachment {
                node: Some("device-50".to_owned()),
                kind: Some("WLAN".to_owned()),
                interface: Some("AP:5G:0".to_owned()),
                band: Some("5 GHz".to_owned()),
                rate_down: Some(866_700),
                rate_up: Some(433_300),
            }),
            access: None,
        };
        assert_eq!(
            text(|out| host_detail(&detail, out)),
            "Name               device-2\n\
             IP                 192.0.2.2\n\
             MAC                AA:BB:CC:00:00:03\n\
             Active             yes\n\
             Last seen          2026-11-26T18:05:42Z\n\
             Address source     DHCP\n\
             Permanent address  yes\n\
             Lease remaining    3h 2m\n\
             Interface          802.11\n\
             Speed              866 Mbit/s\n\
             Guest              no\n\
             Internet           granted\n\
             Attached to        device-50, WLAN 5 GHz ↓ 866.7 Mbit/s  ↑ 433.3 Mbit/s\n"
        );
        let lan = Attachment {
            node: Some("device-51".to_owned()),
            kind: Some("LAN".to_owned()),
            rate_down: Some(0),
            rate_up: Some(0),
            ..Attachment::default()
        };
        assert_eq!(attachment(&lan), "device-51, LAN");
        assert_eq!(attachment(&Attachment::default()), "?");
    }

    #[test]
    fn prints_the_internet_access_of_a_host() {
        let detail = Detail {
            host: Host {
                name: Some("device-10".to_owned()),
                internet_access: Some("granted".to_owned()),
                ..Host::default()
            },
            access: Some(Access {
                internet: Some("denied".to_owned()),
                blocked: Some(false),
                profile: Some(Profile {
                    id: "filtprof7361".to_owned(),
                    name: Some("Kids\u{1b}".to_owned()),
                    kind: Some("Personal".to_owned()),
                }),
                time_budget: Some(7200),
                time_used: Some(1800),
                time_remaining: Some(5400),
                time_shared: Some(true),
                ticket_remaining: Some(2700),
                tickets_in_advance: Some(2),
            }),
            ..Detail::default()
        };
        assert_eq!(
            text(|out| host_detail(&detail, out)),
            "Name               device-10\n\
             Active             no\n\
             Internet           denied\n\
             Blocked            no\n\
             Profile            Kids\u{FFFD} (filtprof7361)\n\
             Online time        30m of 2h 0m used, 1h 30m left, shared\n\
             Ticket left        45m\n\
             Tickets ahead      2\n"
        );
        let id = Profile {
            id: "filtprof1".to_owned(),
            ..Profile::default()
        };
        assert_eq!(profile(&id), "filtprof1");
        let alone = Access {
            time_budget: Some(60),
            ..Access::default()
        };
        assert_eq!(online_time(&alone).as_deref(), Some("1m budget"));
        assert_eq!(online_time(&Access::default()), None);
    }

    #[test]
    fn prints_the_access_profiles() {
        let profiles = [
            Profile {
                id: "filtprof1".to_owned(),
                name: Some("Standard".to_owned()),
                kind: Some("Standard".to_owned()),
            },
            Profile {
                id: "filtprof3".to_owned(),
                name: None,
                kind: None,
            },
        ];
        let printed = text(|out| profile_table(&profiles, out));
        assert!(
            printed.contains("filtprof1  Standard  Standard"),
            "{printed}"
        );
        assert!(printed.starts_with("ID"), "{printed}");
        assert!(printed.contains("filtprof3"), "{printed}");
    }
}
