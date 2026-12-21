//! Installing a firmware update against the simulator.

use std::collections::BTreeMap;
use std::time::Duration;

use fritz_core::change::reboot::Wait;
use fritz_core::change::update::{PRECONDITIONS, State, WARNING};
use fritz_core::change::{Changer, Error, Permit, Settings};
use fritz_core::firmware;
use fritz_core::identity::{Identity, Targets};
use fritz_core::read::Reader;
use fritz_sim::{Answer, Fixture, Injection, Options, Sim};

const ROUTER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fritz-sim/fixtures/fritzbox-7690/8.25"
);

const UDN: &str = "uuid:00000000-0000-4000-8000-000000000001";
const SERIAL: &str = "AABBCC000001";
const ACTION: &str = "X_AVM-DE_DoUpdate";

const CRITICAL: Permit = Permit {
    write: true,
    critical: true,
};

/// Reads every 10 ms, for at most 5 seconds.
const FAST: Wait = Wait {
    interval: Duration::from_millis(10),
    budget: Duration::from_secs(5),
};

struct Setup {
    sim: Sim,
    dir: tempfile::TempDir,
    identity: Identity,
}

/// The answer of `UserInterface:GetInfo` of a device that offers 8.51, as
/// a FRITZ!Box 7690 with 8.25 answers it.
fn offering(version: &str, state: &str) -> Answer {
    let out = [
        ("NewPasswordRequired", "0"),
        ("NewPasswordUserSelectable", "1"),
        ("NewUpgradeAvailable", "1"),
        ("NewWarrantyDate", "0001-01-01T00:00:00"),
        ("NewX_AVM-DE_BuildType", "Release"),
        (
            "NewX_AVM-DE_DownloadURL",
            "http://download.avm.de/fritzbox/fritzbox-7690/deutschland/fritz.os/FRITZ.Box_7690-08.51.image",
        ),
        (
            "NewX_AVM-DE_InfoURL",
            "http://download.avm.de/fritzbox/fritzbox-7690/deutschland/fritz.os/info_de.txt",
        ),
        ("NewX_AVM-DE_SetupAssistantStatus", "1"),
        ("NewX_AVM-DE_UpdateState", state),
        ("NewX_AVM-DE_Version", version),
    ];
    Answer::Ok(
        out.into_iter()
            .map(|(n, v)| (n.to_owned(), v.to_owned()))
            .collect::<BTreeMap<_, _>>(),
    )
}

impl Setup {
    async fn with(fixture: Fixture) -> Self {
        Self::start(fixture, Options::default()).await
    }

    async fn start(fixture: Fixture, options: Options) -> Self {
        // Every log line is built, so that its fields are checked too.
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_test_writer()
            .try_init();
        Self {
            sim: Sim::start_with(fixture, options).await.unwrap(),
            dir: tempfile::tempdir().unwrap(),
            identity: Identity::of(UDN, SERIAL),
        }
    }

    /// A router that offers 8.51.
    async fn offered() -> Self {
        Self::offering("8.51", "Stopped").await
    }

    async fn offering(version: &str, state: &str) -> Self {
        Self::with(Self::offer(version, state)).await
    }

    /// A router that offers 8.51 over HTTPS, its certificate pinned.
    async fn offered_https() -> Self {
        let options = Options {
            https: true,
            ..Options::default()
        };
        Self::start(Self::offer("8.51", "Stopped"), options).await
    }

    fn offer(version: &str, state: &str) -> Fixture {
        Fixture::load(ROUTER).unwrap().with_answer(
            "UserInterface1",
            "GetInfo",
            None,
            offering(version, state),
        )
    }

    /// A router that offers no update, as recorded.
    async fn current() -> Self {
        Self::with(Fixture::load(ROUTER).unwrap()).await
    }

    fn changer(&self, permit: Permit) -> Changer {
        Changer::new(
            self.sim.client().build().unwrap(),
            Settings {
                permit,
                targets: Targets {
                    allow: vec![self.identity.clone()],
                    deny: Vec::new(),
                },
                dir: self.dir.path().to_owned(),
                source: "test",
            },
        )
    }

    /// The actions the simulator was asked to call.
    fn calls(&self) -> Vec<String> {
        self.sim
            .requests()
            .into_iter()
            .filter_map(|r| r.action)
            .collect()
    }

    /// How often the update was sent.
    fn sent(&self) -> usize {
        self.calls().iter().filter(|c| *c == ACTION).count()
    }

    /// The lines of the audit log.
    fn audit(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.dir.path().join("audit.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// The events in the audit log.
    fn events(&self) -> Vec<String> {
        self.audit()
            .iter()
            .map(|e| e["event"].as_str().unwrap().to_owned())
            .collect()
    }
}

#[tokio::test]
async fn installs_the_offered_update_and_waits_until_the_device_runs_it() {
    let setup = Setup::offered().await;
    setup.sim.inject(Injection::update("285.08.51", 4, 4));
    let mut changer = setup.changer(CRITICAL);

    let plan = changer.plan_update().await.unwrap();
    assert_eq!(plan.device, setup.identity);
    assert_eq!(plan.model.as_deref(), Some("FRITZ!Box 7690"));
    assert_eq!(plan.installed.as_deref(), Some("285.08.25"));
    assert_eq!(plan.offered, "8.51");
    assert_eq!(plan.build_type.as_deref(), Some("Release"));
    assert_eq!(plan.update_state.as_deref(), Some("Stopped"));
    assert_eq!(plan.auto_update.as_deref(), Some("all"));
    assert_eq!(plan.provider_updates, Some(true));
    assert_eq!(plan.uptime, Some(760_415));
    assert_eq!(plan.class, "critical: changes UserInterface");
    assert_eq!(plan.warning, WARNING);
    assert_eq!(plan.preconditions, PRECONDITIONS);
    assert_eq!(plan.expires_in, 300);
    assert_eq!(setup.sent(), 0);

    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let report = update.report();
    assert_eq!(report.outcome, State::Accepted);
    assert_eq!(report.installed_before.as_deref(), Some("285.08.25"));
    assert_eq!(report.update_state.as_deref(), Some("Started"));
    assert_eq!(report.uptime_before, Some(760_415));
    assert_eq!(setup.sent(), 1);
    assert_eq!(
        setup.events(),
        ["planned", "update_progress", "sending", "applied"]
    );

    let mut seen = Vec::new();
    let report = changer
        .wait_update(&update, FAST, |state| seen.push(state))
        .await
        .unwrap();
    assert_eq!(
        seen,
        [State::Installing, State::Restarting, State::Updated],
        "{report:?}"
    );
    assert_eq!(report.outcome, State::Updated);
    assert!(report.outcome.is_success());
    assert_eq!(report.device, setup.identity);
    assert_eq!(report.installed.as_deref(), Some("285.08.51"));
    assert_eq!(report.uptime, Some(0));
    assert_eq!(report.last_update_result.as_deref(), Some("succeeded"));
    assert_eq!(report.error, None);
    assert!(report.waited.is_some());
    let phases: Vec<State> = report.phases.iter().map(|p| p.state).collect();
    assert_eq!(
        phases,
        [
            State::Accepted,
            State::Installing,
            State::Restarting,
            State::Updated
        ]
    );

    // Sent once, then only read; the snapshots of the plan and the update
    // call getters alone, never the check for a new version.
    assert_eq!(setup.sent(), 1);
    let calls = setup.calls();
    assert!(
        !calls.iter().any(|c| c == "X_AVM-DE_CheckUpdate"),
        "{calls:?}"
    );
    let sent = calls.iter().position(|c| c == ACTION).unwrap();
    assert!(
        calls[sent + 1..].iter().all(|c| c.contains("Get")),
        "{calls:?}"
    );
    assert_eq!(
        setup.events(),
        [
            "planned",
            "update_progress",
            "sending",
            "applied",
            "update_progress",
            "update_progress",
            "update_progress",
            "update_finished"
        ]
    );
    let audit = setup.audit();
    let last = audit.last().unwrap();
    assert_eq!(last["verified"], true, "{last}");
    assert_eq!(last["details"]["outcome"], "updated", "{last}");
    assert_eq!(last["details"]["installed"], "285.08.51", "{last}");
    assert_eq!(audit[1]["details"]["auto_update"], "all", "{}", audit[1]);
    let provider = &audit[1]["details"]["provider_updates"];
    assert_eq!(provider, "true", "{}", audit[1]);
    let planned = &audit[0]["details"];
    assert_eq!(planned["installed"], "285.08.25", "{planned}");
    assert_eq!(planned["offered"], "8.51", "{planned}");
}

#[tokio::test]
async fn sees_the_update_when_the_device_restarts_too_fast_to_miss_an_answer() {
    let setup = Setup::offered().await;
    setup.sim.inject(Injection::update("285.08.51", 2, 0));
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let mut seen = Vec::new();
    let report = changer
        .wait_update(&update, FAST, |state| seen.push(state))
        .await
        .unwrap();
    assert_eq!(seen, [State::Installing, State::Updated]);
    assert_eq!(report.outcome, State::Updated);
    assert_eq!(setup.sent(), 1);
}

#[tokio::test]
async fn tells_when_the_device_comes_back_with_the_old_version() {
    let setup = Setup::offered().await;
    setup.sim.inject(Injection::Update {
        installed: None,
        installing: 2,
        down: 2,
        error: false,
        serial: None,
        model: None,
        certificate: false,
        state: None,
        fixture: None,
    });
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let report = changer.wait_update(&update, FAST, |_| {}).await.unwrap();
    assert_eq!(report.outcome, State::NotUpdated);
    assert!(!report.outcome.is_success());
    assert_eq!(report.installed.as_deref(), Some("285.08.25"));
    assert_eq!(report.last_update_result.as_deref(), Some("failed"));
    assert_eq!(setup.sent(), 1);
    let audit = setup.audit();
    assert_eq!(audit.last().unwrap()["verified"], false);
}

#[tokio::test]
async fn tells_when_the_update_fails_before_the_restart() {
    let setup = Setup::offered().await;
    setup.sim.inject(Injection::Update {
        installed: Some("285.08.51".to_owned()),
        installing: 2,
        down: 0,
        error: true,
        serial: None,
        model: None,
        certificate: false,
        state: None,
        fixture: None,
    });
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let mut seen = Vec::new();
    let report = changer
        .wait_update(&update, FAST, |state| seen.push(state))
        .await
        .unwrap();
    assert_eq!(seen, [State::Installing, State::Failed]);
    assert_eq!(report.outcome, State::Failed);
    assert_eq!(report.update_state.as_deref(), Some("Error"));
    assert_eq!(setup.sent(), 1);
    assert_eq!(setup.events().last().unwrap(), "update_finished");
}

#[tokio::test]
async fn stops_when_the_device_comes_back_with_another_certificate() {
    let setup = Setup::offered_https().await;
    let pinned = setup.sim.fingerprint().unwrap();
    setup.sim.inject(Injection::Update {
        installed: Some("285.08.51".to_owned()),
        installing: 1,
        down: 2,
        error: false,
        serial: None,
        model: None,
        certificate: true,
        state: None,
        fixture: None,
    });
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let mut seen = Vec::new();
    let report = changer
        .wait_update(&update, FAST, |state| seen.push(state))
        .await
        .unwrap();
    // The restart breaks off the connection; the next one sees the new
    // certificate. That is no device that is down: it stops at once, and
    // does not time out.
    assert_eq!(seen, [State::Installing, State::CertificateChanged]);
    assert_eq!(report.outcome, State::CertificateChanged);
    assert!(!report.outcome.is_success());
    assert_eq!(report.outcome.to_string(), "certificate_changed");
    assert!(report.outcome.meaning().contains("fritz tls trust"));
    let found = setup.sim.fingerprint().unwrap();
    assert_ne!(found, pinned);
    let error = report.error.unwrap();
    assert!(error.contains(&found.to_string()), "{error}");
    // Polls come every 10 ms: the wait ends well before its 5 seconds.
    assert_eq!(report.waited, Some(0));
    assert_eq!(setup.sent(), 1);
    assert_eq!(setup.events().last().unwrap(), "update_finished");
}

/// The bundled fixture of the device after its update.
const UPDATED: &str = "fritzbox-7690/8.51";

/// An action of FRITZ!OS 8.51 that 8.25 lacks.
const ONLY_IN_8_51: (&str, &str) = ("WANCommonInterfaceConfig1", "X_AVM-DE_GetAddonInfos");

/// The update as a FRITZ!Box 7690 ran it from FRITZ!OS 8.25 to 8.51: the
/// call and the next poll answer `Stopped`, then the device restarts and
/// comes back as the 8.51 fixture, with a new certificate if `certificate`.
fn as_recorded(certificate: bool) -> Injection {
    Injection::Update {
        installed: None,
        installing: 1,
        down: 2,
        error: false,
        serial: None,
        model: None,
        certificate,
        state: Some("Stopped".to_owned()),
        fixture: Some(UPDATED.to_owned()),
    }
}

/// Whether the device answers the action of 8.51 that 8.25 lacks.
async fn runs_8_51(sim: &Sim) -> bool {
    let client = sim.client().build().unwrap();
    let description = client.description().await.unwrap();
    let (service, action) = ONLY_IN_8_51;
    let service = description.service(service).unwrap();
    client.call(service, action, &[]).await.is_ok()
}

#[tokio::test]
async fn comes_back_as_the_device_with_the_new_firmware() {
    let setup = Setup::offered().await;
    assert!(!runs_8_51(&setup.sim).await);
    setup.sim.inject(as_recorded(false));
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let report = update.report();
    // The device answers the call with `Stopped`, not `Started`.
    assert_eq!(report.outcome, State::Accepted);
    assert_eq!(report.update_state.as_deref(), Some("Stopped"));

    let mut seen = Vec::new();
    let report = changer
        .wait_update(&update, FAST, |state| seen.push(state))
        .await
        .unwrap();
    assert_eq!(
        seen,
        [State::Installing, State::Restarting, State::Updated],
        "{report:?}"
    );
    // Both fixtures have the serial number of the same device.
    assert_eq!(report.device, setup.identity);
    assert_eq!(report.installed.as_deref(), Some("285.08.51"));
    assert_eq!(report.uptime, Some(0));
    assert_eq!(report.last_update_result.as_deref(), Some("succeeded"));
    assert_eq!(setup.sent(), 1);
    assert!(runs_8_51(&setup.sim).await);
}

/// The same device again, from FRITZ!OS 8.51 to 8.55.
#[tokio::test]
async fn comes_back_as_the_device_with_the_next_firmware() {
    let fixture = Fixture::bundled("fritzbox-7690/8.51").unwrap().with_answer(
        "UserInterface1",
        "GetInfo",
        None,
        offering("8.55", "Stopped"),
    );
    let setup = Setup::with(fixture).await;
    setup.sim.inject(Injection::Update {
        installed: None,
        installing: 1,
        down: 2,
        error: false,
        serial: None,
        model: None,
        certificate: false,
        state: Some("Stopped".to_owned()),
        fixture: Some("fritzbox-7690/8.55".to_owned()),
    });
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.55").await.unwrap();
    let report = changer.wait_update(&update, FAST, |_| {}).await.unwrap();
    assert_eq!(report.outcome, State::Updated, "{report:?}");
    assert_eq!(report.device, setup.identity);
    assert_eq!(report.installed.as_deref(), Some("285.08.55"));
    assert_eq!(setup.sent(), 1);
}

#[tokio::test]
async fn replays_the_update_of_the_device_with_its_new_certificate() {
    let setup = Setup::offered_https().await;
    let pinned = setup.sim.fingerprint().unwrap();
    setup.sim.inject(as_recorded(true));
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    assert_eq!(update.report().update_state.as_deref(), Some("Stopped"));
    let mut seen = Vec::new();
    let report = changer
        .wait_update(&update, FAST, |state| seen.push(state))
        .await
        .unwrap();
    // As on the device: the wait stops at the new certificate.
    assert_eq!(seen, [State::Installing, State::CertificateChanged]);
    assert_eq!(report.outcome, State::CertificateChanged);
    assert_eq!(setup.sent(), 1);

    // Once the new certificate is trusted, the device runs 8.51.
    let found = setup.sim.fingerprint().unwrap();
    assert_ne!(found, pinned);
    // The device may still restart: the first connections break off.
    let mut reader = None;
    for _ in 0..5 {
        if let Ok(ready) = Reader::new(setup.sim.client().build().unwrap()).await {
            reader = Some(ready);
            break;
        }
    }
    let mut reader = reader.expect("the device answers after its restart");
    let firmware = firmware::firmware(&mut reader).await.unwrap();
    assert_eq!(firmware.installed.as_deref(), Some("285.08.51"));
    assert_eq!(firmware.state, firmware::State::NoUpdate);
    assert_eq!(
        setup.sim.state("DeviceInfo1", "SerialNumber").as_deref(),
        Some(SERIAL)
    );
    assert!(runs_8_51(&setup.sim).await);
}

#[test]
#[should_panic(expected = "no bundled fixture fritzbox-7690/0.00")]
fn refuses_an_update_to_a_fixture_that_is_not_bundled() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let sim = runtime
        .block_on(Sim::start(Fixture::load(ROUTER).unwrap()))
        .unwrap();
    sim.inject(Injection::Update {
        installed: None,
        installing: 1,
        down: 2,
        error: false,
        serial: None,
        model: None,
        certificate: false,
        state: None,
        fixture: Some("fritzbox-7690/0.00".to_owned()),
    });
}

#[tokio::test]
async fn times_out_when_the_device_does_not_come_back() {
    let setup = Setup::offered().await;
    setup
        .sim
        .inject(Injection::update("285.08.51", 0, u32::MAX));
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let wait = Wait {
        interval: Duration::from_millis(10),
        budget: Duration::from_millis(100),
    };
    let mut seen = Vec::new();
    let report = changer
        .wait_update(&update, wait, |state| seen.push(state))
        .await
        .unwrap();
    assert_eq!(seen, [State::Installing, State::Restarting, State::Timeout]);
    assert_eq!(report.outcome, State::Timeout);
    assert!(report.error.is_some(), "{report:?}");
    assert_eq!(setup.sent(), 1);
    assert_eq!(setup.events().last().unwrap(), "update_finished");
}

#[tokio::test]
async fn times_out_when_the_device_keeps_installing() {
    let setup = Setup::offered().await;
    setup
        .sim
        .inject(Injection::update("285.08.51", u32::MAX, 0));
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let wait = Wait {
        interval: Duration::from_millis(10),
        budget: Duration::from_millis(60),
    };
    let mut seen = Vec::new();
    let report = changer
        .wait_update(&update, wait, |state| seen.push(state))
        .await
        .unwrap();
    // It never stopped answering, also not on the last poll.
    assert_eq!(seen, [State::Installing, State::Timeout]);
    assert_eq!(report.outcome, State::Timeout);
    assert_eq!(report.update_state.as_deref(), Some("Started"));
}

#[tokio::test]
async fn refuses_when_the_device_offers_no_update() {
    let setup = Setup::current().await;
    let mut changer = setup.changer(CRITICAL);
    let error = changer.plan_update().await.unwrap_err();
    assert!(matches!(error, Error::NoUpdate(_)), "{error:?}");
    assert_eq!(setup.events(), ["refused"]);
    let error = changer.update("token", "8.51").await.unwrap_err();
    assert!(matches!(error, Error::NoUpdate(_)), "{error:?}");
    assert_eq!(setup.sent(), 0);
}

#[tokio::test]
async fn refuses_while_the_device_installs_an_update() {
    let setup = Setup::offering("8.51", "Started").await;
    let mut changer = setup.changer(CRITICAL);
    let error = changer.plan_update().await.unwrap_err();
    assert!(matches!(error, Error::NoUpdate(_)), "{error:?}");
    assert_eq!(setup.sent(), 0);
}

#[tokio::test]
async fn refuses_another_version_than_the_plan_showed() {
    let setup = Setup::offered().await;
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let error = changer.update(&plan.token, "8.50").await.unwrap_err();
    assert!(
        matches!(&error, Error::OtherVersion { expected, offered } if expected == "8.50" && offered == "8.51"),
        "{error:?}"
    );
    assert_eq!(setup.sent(), 0);
    assert_eq!(setup.events(), ["planned", "refused"]);
    // The token still works with the version of the plan.
    let update = changer.update(&plan.token, "285.08.51").await.unwrap();
    assert_eq!(update.report().outcome, State::Accepted);
    assert_eq!(setup.sent(), 1);
}

#[tokio::test]
async fn needs_the_permit_for_critical_changes() {
    let setup = Setup::offered().await;
    for permit in [
        Permit {
            write: true,
            critical: false,
        },
        Permit {
            write: false,
            critical: true,
        },
    ] {
        let mut changer = setup.changer(permit);
        let error = changer.plan_update().await.unwrap_err();
        assert!(matches!(error, Error::NotPermitted { .. }), "{error:?}");
        let error = changer.update("token", "8.51").await.unwrap_err();
        assert!(matches!(error, Error::NotPermitted { .. }), "{error:?}");
    }
    assert_eq!(setup.sent(), 0);
}

#[tokio::test]
async fn needs_a_device_on_the_allow_list() {
    let setup = Setup::offered().await;
    let mut changer = Changer::new(
        setup.sim.client().build().unwrap(),
        Settings {
            permit: CRITICAL,
            targets: Targets {
                allow: vec![Identity::of(UDN, "AABBCC0000FF")],
                deny: Vec::new(),
            },
            dir: setup.dir.path().to_owned(),
            source: "test",
        },
    );
    assert!(changer.plan_update().await.is_err());
    assert!(changer.update("token", "8.51").await.is_err());
    assert_eq!(setup.sent(), 0);
}

#[tokio::test]
async fn needs_the_token_of_the_plan_and_uses_it_once() {
    let setup = Setup::offered().await;
    let mut changer = setup.changer(CRITICAL);
    let error = changer.update("wrong", "8.51").await.unwrap_err();
    assert!(matches!(error, Error::InvalidToken), "{error:?}");
    assert_eq!(setup.sent(), 0);

    // The token of a restart does not start an update.
    let reboot = changer.plan_reboot().await.unwrap();
    let error = changer.update(&reboot.token, "8.51").await.unwrap_err();
    assert!(matches!(error, Error::InvalidToken), "{error:?}");
    assert_eq!(setup.sent(), 0);

    let plan = changer.plan_update().await.unwrap();
    changer.update(&plan.token, "8.51").await.unwrap();
    // The simulator still offers the update: only the token stops it.
    let error = changer.update(&plan.token, "8.51").await.unwrap_err();
    assert!(matches!(error, Error::InvalidToken), "{error:?}");
    assert_eq!(setup.sent(), 1);
}

#[tokio::test]
async fn tells_when_it_is_unknown_whether_the_device_got_the_update() {
    let broken = [
        (Injection::disconnect("UserInterface1", ACTION), "HTTP"),
        (Injection::truncate("UserInterface1", ACTION), "XML"),
    ];
    for (injection, error) in broken {
        let setup = Setup::offered().await;
        setup.sim.inject(injection);
        let mut changer = setup.changer(CRITICAL);
        let plan = changer.plan_update().await.unwrap();
        let update = changer.update(&plan.token, "8.51").await.unwrap();
        let report = update.report();
        assert_eq!(report.outcome, State::Unknown);
        assert!(
            report.error.as_deref().unwrap().contains(error),
            "{report:?}"
        );
        assert_eq!(
            setup.events(),
            ["planned", "update_progress", "sending", "failed"]
        );
        // Waiting only reads: the device did not get the update, so it
        // does not restart.
        let wait = Wait {
            interval: Duration::from_millis(10),
            budget: Duration::from_millis(60),
        };
        let waited = changer.wait_update(&update, wait, |_| {}).await.unwrap();
        assert_eq!(waited.outcome, State::Timeout);
        assert!(
            waited.error.as_deref().unwrap().contains(error),
            "{waited:?}"
        );
        assert_eq!(setup.sent(), 1);
        assert_eq!(setup.events().last().unwrap(), "update_finished");
    }
}

#[tokio::test]
async fn tells_when_the_device_refuses_the_update() {
    let setup = Setup::offered().await;
    let mut out = BTreeMap::new();
    out.insert("NewUpgradeAvailable".to_owned(), "1".to_owned());
    out.insert("NewX_AVM-DE_UpdateState".to_owned(), "Error".to_owned());
    let fixture = Fixture::load(ROUTER)
        .unwrap()
        .with_answer(
            "UserInterface1",
            "GetInfo",
            None,
            offering("8.51", "Stopped"),
        )
        .with_answer("UserInterface1", ACTION, None, Answer::Ok(out));
    let setup = Setup {
        sim: Sim::start(fixture).await.unwrap(),
        ..setup
    };
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    assert_eq!(update.report().outcome, State::Rejected);
    assert_eq!(update.report().update_state.as_deref(), Some("Error"));
    let report = changer.wait_update(&update, FAST, |_| {}).await.unwrap();
    assert_eq!(report.outcome, State::Rejected);
    assert_eq!(setup.sent(), 1);
    assert_eq!(
        setup.events(),
        [
            "planned",
            "update_progress",
            "sending",
            "failed",
            "update_finished"
        ]
    );
}

#[tokio::test]
async fn passes_on_errors_of_the_device() {
    for code in [501, 866] {
        let setup = Setup::offered().await;
        setup
            .sim
            .inject(Injection::fault("UserInterface1", ACTION, code));
        let mut changer = setup.changer(CRITICAL);
        let plan = changer.plan_update().await.unwrap();
        let error = changer.update(&plan.token, "8.51").await.unwrap_err();
        assert!(matches!(error, Error::Call(_)), "{error:?}");
        assert_eq!(setup.sent(), 1);
        assert_eq!(
            setup.events(),
            ["planned", "update_progress", "sending", "failed"]
        );
    }
}

#[tokio::test]
async fn refuses_when_the_firmware_cannot_be_read_before_the_update() {
    let setup = Setup::offered().await;
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    setup
        .sim
        .inject(Injection::fault("DeviceInfo1", "GetInfo", 501));
    let error = changer.update(&plan.token, "8.51").await.unwrap_err();
    assert!(matches!(error, Error::Call(_)), "{error:?}");
    assert_eq!(setup.sent(), 0);
    assert_eq!(setup.events(), ["planned", "refused"]);
}

#[tokio::test]
async fn refuses_to_plan_when_the_firmware_cannot_be_read() {
    let setup = Setup::offered().await;
    setup
        .sim
        .inject(Injection::fault("UserInterface1", "GetInfo", 501));
    let mut changer = setup.changer(CRITICAL);
    let error = changer.plan_update().await.unwrap_err();
    assert!(matches!(error, Error::Call(_)), "{error:?}");
    assert_eq!(setup.sent(), 0);
    assert_eq!(setup.events(), ["refused"]);
}

#[tokio::test]
async fn updates_when_the_updates_by_the_provider_cannot_be_read() {
    let setup = Setup::offered().await;
    setup.sim.inject(Injection::fault(
        "ManagementServer1",
        "X_AVM-DE_GetTR069FirmwareDownloadEnabled",
        606,
    ));
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    assert_eq!(plan.provider_updates, None);
    changer.update(&plan.token, "8.51").await.unwrap();
    assert_eq!(setup.sent(), 1);
}

#[tokio::test]
async fn refuses_another_device_after_the_restart() {
    let setup = Setup::offered().await;
    setup.sim.inject(Injection::Update {
        installed: Some("285.08.51".to_owned()),
        installing: 1,
        down: 1,
        error: false,
        serial: Some("AABBCC000002".to_owned()),
        model: None,
        certificate: false,
        state: None,
        fixture: None,
    });
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let error = changer
        .wait_update(&update, FAST, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(error, Error::OtherDevice(_)), "{error:?}");
    assert_eq!(setup.sent(), 1);
    let audit = setup.audit();
    let last = audit.last().unwrap();
    assert_eq!(last["event"], "update_finished");
    assert_eq!(last["details"]["outcome"], "failed", "{last}");
}

#[tokio::test]
async fn refuses_another_model_after_the_restart() {
    let setup = Setup::offered().await;
    setup.sim.inject(Injection::Update {
        installed: Some("285.08.51".to_owned()),
        installing: 1,
        down: 1,
        error: false,
        serial: None,
        model: Some("FRITZ!Box 7590".to_owned()),
        certificate: false,
        state: None,
        fixture: None,
    });
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let error = changer
        .wait_update(&update, FAST, |_| {})
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "another model answers after the restart: \"FRITZ!Box 7590\", not \"FRITZ!Box 7690\""
    );
    assert_eq!(setup.sent(), 1);
    let audit = setup.audit();
    let last = audit.last().unwrap();
    assert_eq!(last["event"], "update_finished");
    assert_eq!(last["details"]["outcome"], "failed", "{last}");
}

#[tokio::test]
async fn refuses_an_update_that_is_not_newer() {
    for (version, reason) in [
        ("8.25", "not newer than the installed 285.08.25"),
        ("8.22", "not newer than the installed 285.08.25"),
        ("8.51-beta", "cannot compare"),
    ] {
        let setup = Setup::offering(version, "Stopped").await;
        let error = setup.changer(CRITICAL).plan_update().await.unwrap_err();
        assert!(error.to_string().contains(reason), "{version}: {error}");
        assert_eq!(setup.sent(), 0);
        assert_eq!(setup.events(), ["refused"]);
    }
}

#[tokio::test]
async fn keeps_reading_until_the_firmware_can_be_read_after_the_restart() {
    let setup = Setup::offered().await;
    setup.sim.inject(Injection::update("285.08.51", 1, 1));
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    setup
        .sim
        .inject(Injection::fault("UserInterface1", "X_AVM-DE_GetInfo", 501));
    let wait = Wait {
        interval: Duration::from_millis(10),
        budget: Duration::from_millis(200),
    };
    let report = changer.wait_update(&update, wait, |_| {}).await.unwrap();
    assert_eq!(report.outcome, State::Timeout);
    assert_eq!(report.uptime, Some(0));
    assert!(
        report.error.as_deref().unwrap().contains("501"),
        "{report:?}"
    );
    assert_eq!(setup.sent(), 1);
}

#[tokio::test]
async fn goes_on_waiting_when_the_device_answers_again_without_a_restart() {
    let setup = Setup::offered().await;
    setup.sim.inject(Injection::update("285.08.51", 100, 1));
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    // A short hiccup: reads fail for a moment, then answer as before.
    setup
        .sim
        .inject(Injection::fault("DeviceInfo1", "GetInfo", 501));
    let mut seen = Vec::new();
    let hiccup = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        setup.sim.clear_injections();
    };
    let (report, ()) = tokio::join!(
        changer.wait_update(&update, FAST, |state| seen.push(state)),
        hiccup
    );
    let report = report.unwrap();
    assert_eq!(report.outcome, State::Updated);
    assert_eq!(
        seen[..3],
        [State::Installing, State::Restarting, State::Installing],
        "{seen:?}"
    );
    assert_eq!(seen.last(), Some(&State::Updated));
    assert_eq!(setup.sent(), 1);
}

#[tokio::test]
async fn counts_a_device_that_answers_too_late_as_down() {
    let setup = Setup::offered().await;
    setup.sim.inject(Injection::update("285.08.51", 100, 0));
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    setup
        .sim
        .inject(Injection::Delay(Duration::from_millis(500)));
    let wait = Wait {
        interval: Duration::from_millis(10),
        budget: Duration::from_millis(100),
    };
    let mut seen = Vec::new();
    let report = changer
        .wait_update(&update, wait, |state| seen.push(state))
        .await
        .unwrap();
    assert_eq!(seen, [State::Installing, State::Restarting, State::Timeout]);
    assert_eq!(report.outcome, State::Timeout);
    assert_eq!(setup.sent(), 1);
}

/// Copies the directory `from` into `to`, with every file and folder.
fn copy(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[tokio::test]
async fn updates_a_device_without_the_extended_firmware_getter() {
    // Older firmware has no `X_AVM-DE_GetInfo` in `UserInterface`.
    let dir = tempfile::tempdir().unwrap();
    copy(std::path::Path::new(ROUTER), dir.path());
    let scpd = dir.path().join("scpd/userifSCPD.xml");
    let xml = std::fs::read_to_string(&scpd).unwrap();
    let start = xml.find("<action>\n<name>X_AVM-DE_GetInfo</name>").unwrap();
    let end = start + xml[start..].find("</action>\n").unwrap() + "</action>\n".len();
    std::fs::write(&scpd, format!("{}{}", &xml[..start], &xml[end..])).unwrap();
    let fixture = Fixture::load(dir.path()).unwrap().with_answer(
        "UserInterface1",
        "GetInfo",
        None,
        offering("8.51", "Stopped"),
    );
    let setup = Setup::with(fixture).await;
    setup.sim.inject(Injection::update("285.08.51", 1, 1));
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let update = changer.update(&plan.token, "8.51").await.unwrap();
    let report = changer.wait_update(&update, FAST, |_| {}).await.unwrap();
    assert_eq!(report.outcome, State::Updated);
    assert_eq!(report.installed.as_deref(), Some("285.08.51"));
    assert_eq!(report.last_update_result, None);
    assert!(!setup.calls().iter().any(|c| c == "X_AVM-DE_GetInfo"));
    assert_eq!(setup.sent(), 1);
}

#[tokio::test]
async fn binds_the_token_to_the_version_of_the_plan() {
    let first = Setup::offered().await;
    let plan = first.changer(CRITICAL).plan_update().await.unwrap();
    assert_eq!(plan.offered, "8.51");

    // The same device offers another version by now.
    let later = Setup::offering("8.52", "Stopped").await;
    let mut changer = Changer::new(
        later.sim.client().build().unwrap(),
        Settings {
            permit: CRITICAL,
            targets: Targets {
                allow: vec![later.identity.clone()],
                deny: Vec::new(),
            },
            dir: first.dir.path().to_owned(),
            source: "test",
        },
    );
    let error = changer.update(&plan.token, "8.52").await.unwrap_err();
    assert!(matches!(error, Error::InvalidToken), "{error:?}");
    assert_eq!(later.sent(), 0);
}

#[tokio::test]
async fn the_token_of_an_update_applies_no_other_change() {
    let setup = Setup::offered().await;
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_update().await.unwrap();
    let error = changer
        .apply("UserInterface1", ACTION, &[], &plan.token)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidToken), "{error:?}");
    assert_eq!(setup.sent(), 0);
}

#[tokio::test]
async fn refuses_a_version_that_is_no_plain_version() {
    let setup = Setup::offering("8.51;reboot", "Stopped").await;
    let error = setup.changer(CRITICAL).plan_update().await.unwrap_err();
    assert!(matches!(error, Error::NoUpdate(_)), "{error:?}");
    assert!(error.to_string().contains("unexpected version"), "{error}");
    assert_eq!(setup.sent(), 0);
}
