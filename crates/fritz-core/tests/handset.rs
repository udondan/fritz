//! Installing the firmware update of a DECT handset against the simulator.

use std::time::Duration;

use fritz_core::change::handset::{State, WARNING};
use fritz_core::change::reboot::Wait;
use fritz_core::change::{Changer, Error, Permit, Settings};
use fritz_core::identity::{Identity, Targets};
use fritz_sim::{Fixture, Injection, Sim};

const ROUTER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fritz-sim/fixtures/fritzbox-7690/8.55"
);

const UDN: &str = "uuid:00000000-0000-4000-8000-000000000001";
const SERIAL: &str = "AABBCC000001";
const ACTION: &str = "DectDoUpdate";

const CRITICAL: Permit = Permit {
    write: true,
    critical: true,
};

/// Reads every 10 ms, for at most 5 seconds.
const FAST: Wait = Wait {
    interval: Duration::from_millis(10),
    budget: Duration::from_secs(5),
};

/// For tests that wait until the time is over: a busy computer still
/// finishes some reads within it.
const SHORT: Wait = Wait {
    interval: Duration::from_millis(10),
    budget: Duration::from_secs(1),
};

struct Setup {
    sim: Sim,
    dir: tempfile::TempDir,
    identity: Identity,
}

/// An update to 5.39 for the handset 1, done after `installing` requests.
fn update(installing: u32, fail: bool) -> Injection {
    Injection::HandsetUpdate {
        id: "1".to_owned(),
        version: "5.39".to_owned(),
        installing,
        fail,
    }
}

impl Setup {
    async fn new() -> Self {
        // Every log line is built, so that its fields are checked too.
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_test_writer()
            .try_init();
        Self {
            sim: Sim::start(Fixture::load(ROUTER).unwrap()).await.unwrap(),
            dir: tempfile::tempdir().unwrap(),
            identity: Identity::of(UDN, SERIAL),
        }
    }

    /// A router that offers an update for the handset 1.
    async fn offered(installing: u32, fail: bool) -> Self {
        let setup = Self::new().await;
        setup.sim.inject(update(installing, fail));
        setup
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

    /// How often the update was sent.
    fn sent(&self) -> usize {
        let requests = self.sim.requests().into_iter();
        requests
            .filter(|r| r.action.as_deref() == Some(ACTION))
            .count()
    }

    /// The lines of the audit log.
    fn audit(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.dir.path().join("audit.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// The events in the audit log, with the state of progress events.
    fn events(&self) -> Vec<String> {
        self.audit()
            .iter()
            .map(|e| {
                let event = e["event"].as_str().unwrap();
                match e["details"]["state"].as_str() {
                    Some(state) if event == "update_progress" => format!("{event}:{state}"),
                    _ => event.to_owned(),
                }
            })
            .collect()
    }
}

#[tokio::test]
async fn installs_the_update_and_waits_until_the_handset_runs_it() {
    let setup = Setup::offered(6, false).await;
    let mut changer = setup.changer(CRITICAL);

    let plan = changer.plan_handset_update("1").await.unwrap();
    assert_eq!(plan.device, setup.identity);
    assert_eq!(plan.handset.id.as_deref(), Some("1"));
    assert_eq!(plan.handset.model.as_deref(), Some("FRITZ!Fon C5"));
    assert_eq!(plan.handset.name.as_deref(), Some("name-1"));
    assert!(plan.handset.active);
    assert_eq!(plan.offered, "5.39");
    assert_eq!(
        plan.notes.as_deref(),
        Some("Version 5.39:\n· Improved stability")
    );
    assert!(plan.class.starts_with("critical"), "{}", plan.class);
    assert_eq!(plan.warning, WARNING);
    assert_eq!(plan.expires_in, 300);
    assert_eq!(setup.sent(), 0);

    let update = changer.handset_update(&plan.token, "1").await.unwrap();
    assert_eq!(update.report().outcome, State::Accepted);
    assert_eq!(setup.sent(), 1);

    let mut seen = Vec::new();
    let report = changer
        .wait_handset_update(&update, FAST, |state| seen.push(state))
        .await;
    assert_eq!(report.outcome, State::Updated, "{report:?}");
    assert_eq!(seen, [State::Installing, State::Updated]);
    assert_eq!(report.update_available, Some(false));
    assert_eq!(report.update_result.as_deref(), Some("succeeded"));
    assert_eq!(report.model.as_deref(), Some("FRITZ!Fon C5"));
    assert!(report.waited.is_some());
    assert_eq!(report.error, None);
    let phases: Vec<State> = report.phases.iter().map(|p| p.state).collect();
    assert_eq!(phases, [State::Accepted, State::Installing, State::Updated]);
    // Sent once, never again.
    assert_eq!(setup.sent(), 1);
    assert_eq!(
        setup.events(),
        [
            "planned",
            "update_progress:sending",
            "sending",
            "applied",
            "update_progress:installing",
            "update_progress:updated",
            "update_finished",
        ]
    );
    let finished = setup.audit().pop().unwrap();
    assert_eq!(finished["verified"], true);
    assert_eq!(finished["details"]["offered"], "5.39");
    assert_eq!(finished["details"]["handset"], "1");

    // The handset offers no update now.
    let error = changer.plan_handset_update("1").await.unwrap_err();
    assert!(matches!(error, Error::NoUpdate(_)), "{error:?}");
}

#[tokio::test]
async fn reports_a_failed_update() {
    let setup = Setup::offered(3, true).await;
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_handset_update("1").await.unwrap();
    let update = changer.handset_update(&plan.token, "1").await.unwrap();
    let report = changer.wait_handset_update(&update, FAST, |_| {}).await;
    assert_eq!(report.outcome, State::Failed);
    assert_eq!(report.update_result.as_deref(), Some("failed"));
    assert_eq!(report.update_available, Some(true));
    assert!(report.error.is_some());
    assert!(!report.outcome.is_success());
    assert_eq!(setup.audit().pop().unwrap()["verified"], false);
}

#[tokio::test]
async fn times_out_when_the_handset_does_not_finish() {
    let setup = Setup::offered(u32::MAX, false).await;
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_handset_update("1").await.unwrap();
    let update = changer.handset_update(&plan.token, "1").await.unwrap();
    let report = changer.wait_handset_update(&update, SHORT, |_| {}).await;
    assert_eq!(report.outcome, State::Timeout);
    assert_eq!(report.phases.last().unwrap().state, State::Timeout);
    assert_eq!(setup.sent(), 1);
}

#[tokio::test]
async fn reads_again_when_a_read_fails() {
    let setup = Setup::offered(6, false).await;
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_handset_update("1").await.unwrap();
    let update = changer.handset_update(&plan.token, "1").await.unwrap();
    setup.sim.inject(Injection::fault(
        "X_AVM-DE_Dect1",
        "GetSpecificDectEntry",
        501,
    ));
    let waiting = changer.wait_handset_update(&update, SHORT, |_| {});
    let report = waiting.await;
    assert_eq!(report.outcome, State::Timeout);
    // It read again after the failed reads; on a busy computer the last
    // read may run out of time instead.
    let reads = setup.sim.requests().into_iter();
    let reads = reads.filter(|r| r.action.as_deref() == Some("GetSpecificDectEntry"));
    assert!(reads.count() > 3);
    let error = report.error.unwrap();
    assert!(
        error.contains("501") || error == "no answer in time",
        "{error}"
    );
}

#[tokio::test]
async fn times_out_when_the_device_does_not_answer() {
    let setup = Setup::offered(6, false).await;
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_handset_update("1").await.unwrap();
    let update = changer.handset_update(&plan.token, "1").await.unwrap();
    setup.sim.inject(Injection::Delay(Duration::from_secs(5)));
    let report = changer.wait_handset_update(&update, SHORT, |_| {}).await;
    assert_eq!(report.outcome, State::Timeout);
    assert_eq!(report.error.as_deref(), Some("no answer in time"));
}

#[tokio::test]
async fn waits_after_a_broken_connection() {
    let setup = Setup::offered(6, false).await;
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_handset_update("1").await.unwrap();
    setup
        .sim
        .inject(Injection::disconnect("X_AVM-DE_Dect1", ACTION));
    let update = changer.handset_update(&plan.token, "1").await.unwrap();
    assert_eq!(update.report().outcome, State::Unknown);
    assert!(update.report().error.is_some());
    // The call broke off before the device got it: nothing changes.
    let report = changer.wait_handset_update(&update, SHORT, |_| {}).await;
    assert_eq!(report.outcome, State::Timeout);
    assert_eq!(report.phases[0].state, State::Unknown);
}

#[tokio::test]
async fn refuses_without_an_offer() {
    let setup = Setup::new().await;
    let mut changer = setup.changer(CRITICAL);
    let error = changer.plan_handset_update("1").await.unwrap_err();
    assert!(matches!(error, Error::NoUpdate(_)), "{error:?}");
    assert!(error.to_string().contains("handset 1"), "{error}");
    let error = changer.handset_update("token", "1").await.unwrap_err();
    assert!(matches!(error, Error::NoUpdate(_)), "{error:?}");
    assert_eq!(setup.sent(), 0);
    assert_eq!(setup.events(), ["refused", "refused"]);
}

#[tokio::test]
async fn refuses_unknown_handsets() {
    let setup = Setup::offered(1, false).await;
    let mut changer = setup.changer(CRITICAL);
    let error = changer.plan_handset_update("7").await.unwrap_err();
    assert!(
        matches!(&error, Error::UnknownHandset(id) if id == "7"),
        "{error:?}"
    );
    assert_eq!(error.to_string(), "the device has no handset with the ID 7");
    assert_eq!(setup.sent(), 0);
}

#[tokio::test]
async fn refuses_handsets_out_of_reach() {
    let fixture = Fixture::load(ROUTER).unwrap();
    let mut entry = fixture
        .answer("X_AVM-DE_Dect1", "GetGenericDectEntry", Some(0))
        .unwrap()
        .clone();
    if let fritz_sim::Answer::Ok(out) = &mut entry {
        out.insert("NewActive".to_owned(), "0".to_owned());
    }
    let fixture = fixture.with_answer("X_AVM-DE_Dect1", "GetGenericDectEntry", Some(0), entry);
    let setup = Setup {
        sim: Sim::start(fixture).await.unwrap(),
        dir: tempfile::tempdir().unwrap(),
        identity: Identity::of(UDN, SERIAL),
    };
    setup.sim.inject(update(1, false));
    let mut changer = setup.changer(CRITICAL);
    let error = changer.plan_handset_update("1").await.unwrap_err();
    assert!(error.to_string().contains("out of reach"), "{error}");
}

#[tokio::test]
async fn needs_the_critical_permit_and_a_valid_token() {
    let setup = Setup::offered(1, false).await;
    let write_only = Permit {
        write: true,
        critical: false,
    };
    let error = setup
        .changer(write_only)
        .plan_handset_update("1")
        .await
        .unwrap_err();
    assert!(matches!(error, Error::NotPermitted { .. }), "{error:?}");

    let mut changer = setup.changer(CRITICAL);
    let error = changer.handset_update("made-up", "1").await.unwrap_err();
    assert!(matches!(error, Error::InvalidToken), "{error:?}");
    // A token for one handset does not update another.
    let plan = changer.plan_handset_update("1").await.unwrap();
    let error = changer.handset_update(&plan.token, "2").await.unwrap_err();
    assert!(matches!(error, Error::UnknownHandset(_)), "{error:?}");
    assert_eq!(setup.sent(), 0);
}

#[tokio::test]
async fn binds_the_token_to_the_offered_version() {
    let setup = Setup::offered(1, false).await;
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_handset_update("1").await.unwrap();
    setup.sim.clear_injections();
    setup.sim.inject(Injection::HandsetUpdate {
        id: "1".to_owned(),
        version: "5.40".to_owned(),
        installing: 1,
        fail: false,
    });
    let error = changer.handset_update(&plan.token, "1").await.unwrap_err();
    assert!(matches!(error, Error::InvalidToken), "{error:?}");
    assert_eq!(setup.sent(), 0);
}

#[tokio::test]
async fn fails_when_the_device_refuses_the_update() {
    let setup = Setup::offered(1, false).await;
    let mut changer = setup.changer(CRITICAL);
    let plan = changer.plan_handset_update("1").await.unwrap();
    setup
        .sim
        .inject(Injection::fault("X_AVM-DE_Dect1", ACTION, 501));
    let error = changer.handset_update(&plan.token, "1").await.unwrap_err();
    assert!(error.to_string().contains("501"), "{error}");
    assert_eq!(setup.events().last().unwrap(), "failed");
}
