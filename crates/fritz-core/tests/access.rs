//! The internet access of hosts and the access profiles of the simulated
//! 7690.

use fritz_core::access::{self, Access, Profile};
use fritz_core::host::{self, Lookup};
use fritz_core::read::Reader;
use fritz_core::status::Host;
use fritz_sim::{Answer, Fixture, Injection, Sim};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fritz-sim/fixtures/fritzbox-7690/8.51"
);

async fn reader(sim: &Sim) -> Reader {
    Reader::new(sim.client().build().unwrap()).await.unwrap()
}

async fn sim() -> Sim {
    Sim::start(Fixture::load(FIXTURE).unwrap()).await.unwrap()
}

fn profile(id: &str, name: Option<&str>, kind: &str) -> Profile {
    Profile {
        id: id.to_owned(),
        name: name.map(str::to_owned),
        kind: Some(kind.to_owned()),
    }
}

#[tokio::test]
async fn lists_the_profiles() {
    let sim = sim().await;
    let mut reader = reader(&sim).await;
    let profiles = access::profiles(&mut reader).await.unwrap().unwrap();
    assert_eq!(
        profiles,
        [
            profile("filtprof2", None, "Guest"),
            profile("filtprof1", Some("Standard"), "Standard"),
            profile("filtprof3", None, "Unrestricted"),
            profile("filtprof7361", Some("name-2"), "Personal"),
            profile("filtprof5147", Some("name-3"), "Personal"),
        ]
    );

    // Without the right to read them.
    sim.inject(Injection::fault(
        "X_AVM-DE_HostFilter1",
        "GetFilterProfiles",
        606,
    ));
    assert_eq!(access::profiles(&mut reader).await.unwrap(), None);
}

#[tokio::test]
async fn reads_the_access_of_a_blocked_host() {
    let sim = sim().await;
    let mut reader = reader(&sim).await;
    let lookup = Lookup::mac("AA:BB:CC:00:00:15").unwrap();
    let mut detail = host::lookup(&mut reader, &lookup).await.unwrap().unwrap();
    host::add_access(&mut reader, &mut detail).await.unwrap();
    assert_eq!(
        detail.access,
        Some(Access {
            internet: Some("denied".to_owned()),
            blocked: Some(true),
            profile: Some(profile("filtprof7361", Some("name-2"), "Personal")),
            ..Access::default()
        })
    );
    // Only getters were called, and the host is inactive: its address may
    // belong to another host by now, so the parental controls are not asked.
    let actions: Vec<String> = sim
        .requests()
        .into_iter()
        .filter_map(|r| r.action)
        .collect();
    assert!(actions.iter().all(|a| a.contains("Get")), "{actions:?}");
    assert!(!actions.iter().any(|a| a.ends_with("ByIP")), "{actions:?}");
}

#[tokio::test]
async fn finds_a_host_with_a_mac_address_only_by_it() {
    let sim = sim().await;
    let mut reader = reader(&sim).await;
    // The address of a listed host, but a MAC address the list does not
    // have: the item of the other host is not taken.
    let host = Host {
        ip: Some("192.0.2.57".to_owned()),
        mac: Some("AA:BB:CC:00:FF:FF".to_owned()),
        ..Host::default()
    };
    let access = access::access(&mut reader, &host).await.unwrap();
    assert_eq!(access, Access::default());
}

#[tokio::test]
async fn finds_a_host_without_a_mac_address_by_an_ip_address_only_one_item_has() {
    let sim = sim().await;
    let mut reader = reader(&sim).await;
    let unique = Host {
        ip: Some("192.0.2.10".to_owned()),
        ..Host::default()
    };
    let access = access::access(&mut reader, &unique).await.unwrap();
    assert_eq!(access.internet.as_deref(), Some("granted"));
    assert_eq!(access.blocked, Some(false));
    // Two items of the host list have this address: neither is taken.
    let shared = Host {
        ip: Some("192.0.2.57".to_owned()),
        ..Host::default()
    };
    let access = access::access(&mut reader, &shared).await.unwrap();
    assert_eq!(access, Access::default());
}

#[tokio::test]
async fn reads_the_online_time_of_a_host() {
    let entry = Answer::Ok(
        [
            ("NewHostName", "device-10"),
            ("NewFilterProfileID", "filtprof7361"),
            ("NewTimeUsed", "1800"),
            ("NewTimeMax", "7200"),
            ("NewTicketsInAdvance", "2"),
            ("NewTicketValid", "45"),
            ("NewIsTimeShared", "1"),
            ("NewWANAccess", "granted"),
        ]
        .into_iter()
        .map(|(n, v)| (n.to_owned(), v.to_owned()))
        .collect(),
    );
    let fixture = Fixture::load(FIXTURE).unwrap().with_answer(
        "X_AVM-DE_HostFilter1",
        "GetHostEntryByIP",
        None,
        entry,
    );
    let sim = Sim::start(fixture).await.unwrap();
    let mut reader = reader(&sim).await;
    // Without the host list, from the parental controls alone.
    sim.inject(Injection::fault("Hosts1", "X_AVM-DE_GetHostListPath", 606));
    let host = Host {
        ip: Some("192.0.2.10".to_owned()),
        active: true,
        ..Host::default()
    };
    let access = access::access(&mut reader, &host).await.unwrap();
    assert_eq!(
        access,
        Access {
            internet: Some("granted".to_owned()),
            blocked: Some(false),
            profile: Some(profile("filtprof7361", Some("name-2"), "Personal")),
            time_budget: Some(7200),
            time_used: Some(1800),
            time_remaining: Some(5400),
            time_shared: Some(true),
            ticket_remaining: Some(45 * 60),
            tickets_in_advance: Some(2),
        }
    );
}

#[tokio::test]
async fn reads_what_the_device_tells_without_an_address() {
    let sim = sim().await;
    let mut reader = reader(&sim).await;
    // A host the host list has without a MAC address, found by its address,
    // and a profile the list of profiles does not have.
    sim.inject(Injection::fault(
        "X_AVM-DE_HostFilter1",
        "GetFilterProfiles",
        606,
    ));
    let host = Host {
        ip: Some("192.0.2.53".to_owned()),
        ..Host::default()
    };
    let access = access::access(&mut reader, &host).await.unwrap();
    assert_eq!(access.internet.as_deref(), Some("granted"));
    assert_eq!(
        access.profile,
        Some(Profile {
            id: "filtprof1".to_owned(),
            ..Profile::default()
        })
    );

    // Neither listed nor with an IPv4 address: nothing is known.
    let host = Host {
        mac: Some("AA:BB:CC:00:00:FF".to_owned()),
        ip: Some("2001:db8::1".to_owned()),
        ..Host::default()
    };
    assert_eq!(
        access::access(&mut reader, &host).await.unwrap(),
        Access::default()
    );
}
