//! Recording scenarios against the simulator, and comparing transcripts.

use std::collections::BTreeMap;

use fritz_core::change::{self, Changer, Permit, Settings};
use fritz_core::generic;
use fritz_core::identity::{Identity, Targets};
use fritz_core::scenario::{
    Device, Entry, Error, Finding, Outcome, Scenario, Step, Transcript, compare, record,
};
use fritz_sim::{Fixture, Injection, Sim};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fritz-sim/fixtures/fritzbox-7690/8.25"
);

const WRITE: Permit = Permit {
    write: true,
    critical: false,
};

/// Turns the guest network on, between two reads of it.
const GUEST_ON: &str = r#"
name = "guest network on"
ignore = ["NewUpTime"]

[[step]]
read = "WLANConfiguration3:GetInfo"

[[step]]
change = "WLANConfiguration3:SetEnable"
arguments = { NewEnable = "1" }

[[step]]
wait = "10ms"

[[step]]
read = "WLANConfiguration3:GetInfo"
"#;

struct Setup {
    sim: Sim,
    dir: tempfile::TempDir,
}

impl Setup {
    async fn new() -> Self {
        Self {
            sim: Sim::start(Fixture::load(FIXTURE).unwrap()).await.unwrap(),
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn changer(&self, permit: Permit) -> Changer {
        let identity = Identity::of("uuid:00000000-0000-4000-8000-000000000001", "AABBCC000001");
        Changer::new(
            self.sim.client().build().unwrap(),
            Settings {
                permit,
                targets: Targets {
                    allow: vec![identity],
                    deny: Vec::new(),
                },
                dir: self.dir.path().to_owned(),
                source: "test",
            },
        )
    }

    /// Records the scenario with the permit to write.
    async fn record(&self, text: &str) -> Result<Transcript, Error> {
        let scenario = Scenario::parse(text).unwrap();
        record(&mut self.changer(WRITE), &scenario, "1.2.3", |_, _| {}).await
    }

    /// The actions the simulator was asked to call.
    fn calls(&self) -> Vec<String> {
        self.sim
            .requests()
            .into_iter()
            .filter_map(|r| r.action)
            .collect()
    }
}

fn outputs(entry: &Entry) -> &BTreeMap<String, String> {
    match &entry.outcome {
        Outcome::Outputs { outputs } => outputs,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn records_reads_changes_and_waits() {
    let setup = Setup::new().await;
    // Like a device that reports a network it turns on as up.
    setup.sim.inject(Injection::side_effect(
        "WLANConfiguration3",
        "SetEnable",
        "Status",
        "Up",
    ));
    let scenario = Scenario::parse(GUEST_ON).unwrap();
    let mut progress = Vec::new();
    let transcript = record(&mut setup.changer(WRITE), &scenario, "1.2.3", |n, e| {
        progress.push((n, e.step.to_string()));
    })
    .await
    .unwrap();

    assert_eq!(transcript.scenario, "guest network on");
    assert_eq!(transcript.ignore, ["NewUpTime"]);
    assert_eq!(transcript.fritz, "1.2.3");
    assert!(transcript.started > 0);
    assert_eq!(transcript.device.model.as_deref(), Some("FRITZ!Box 7690"));
    assert_eq!(transcript.device.firmware.as_deref(), Some("285.08.25"));
    assert_eq!(
        progress,
        [
            (1, "read WLANConfiguration3:GetInfo".to_owned()),
            (
                2,
                "change WLANConfiguration3:SetEnable NewEnable=1".to_owned()
            ),
            (3, "wait 10ms".to_owned()),
            (4, "read WLANConfiguration3:GetInfo".to_owned()),
        ]
    );
    let steps = &transcript.steps;
    assert_eq!(outputs(&steps[0])["NewEnable"], "0");
    assert_eq!(outputs(&steps[0])["NewSSID"], "wlan-2");
    assert_eq!(
        outputs(&steps[1]),
        &BTreeMap::from([
            ("NewEnable".to_owned(), "1".to_owned()),
            ("verified".to_owned(), "yes".to_owned()),
            ("GetInfo.NewStatus".to_owned(), "Disabled -> Up".to_owned()),
        ])
    );
    assert_eq!(steps[2].outcome, Outcome::Waited);
    assert!(steps[2].elapsed_ms >= 10);
    assert_eq!(outputs(&steps[3])["NewEnable"], "1");
    assert_eq!(
        setup.sim.state("WLANConfiguration3", "Enable").as_deref(),
        Some("1")
    );
    // Planned and applied like any change, and audited.
    let audit = std::fs::read_to_string(setup.dir.path().join("audit.jsonl")).unwrap();
    assert!(audit.contains("\"event\":\"planned\""), "{audit}");
    assert!(audit.contains("\"event\":\"applied\""), "{audit}");
}

#[tokio::test]
async fn records_faults_and_errors_and_goes_on() {
    let setup = Setup::new().await;
    setup
        .sim
        .inject(Injection::fault("WLANConfiguration3", "GetInfo", 820));
    setup
        .sim
        .inject(Injection::fault("WLANConfiguration3", "SetEnable", 866));
    setup
        .sim
        .inject(Injection::disconnect("Hosts1", "GetHostNumberOfEntries"));
    let text = r#"
name = "faults"
[[step]]
read = "WLANConfiguration3:GetInfo"
[[step]]
change = "WLANConfiguration3:SetEnable"
arguments = { NewEnable = "1" }
[[step]]
read = "Hosts1:GetHostNumberOfEntries"
[[step]]
read = "DeviceInfo1:GetInfo"
"#;
    let transcript = setup.record(text).await.unwrap();
    let steps = &transcript.steps;
    assert!(
        matches!(steps[0].outcome, Outcome::Fault { code: 820, .. }),
        "{:?}",
        steps[0].outcome
    );
    assert!(
        matches!(steps[1].outcome, Outcome::Fault { code: 866, .. }),
        "{:?}",
        steps[1].outcome
    );
    match &steps[2].outcome {
        Outcome::Error { class, .. } => assert_eq!(class, "http"),
        other => panic!("{other:?}"),
    }
    assert_eq!(outputs(&steps[3])["NewModelName"], "FRITZ!Box 7690");
}

/// Refuses the scenario, and returns why and the actions called.
async fn refused(text: &str, permit: Permit) -> (usize, change::Error, Vec<String>) {
    let setup = Setup::new().await;
    let scenario = Scenario::parse(text).unwrap();
    let error = record(&mut setup.changer(permit), &scenario, "1", |_, _| {})
        .await
        .unwrap_err();
    match error {
        Error::Refused { number, source, .. } => (number, source, setup.calls()),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn refuses_reads_of_actions_that_do_not_only_read() {
    for (step, class) in [
        (
            "read = \"WLANConfiguration3:SetEnable\"\narguments = { NewEnable = \"1\" }",
            "write",
        ),
        ("read = \"X_AVM-DE_OnTel1:GetCallList\"", "personal"),
        ("read = \"WLANConfiguration3:GetSecurityKeys\"", "secret"),
    ] {
        let text =
            format!("name = \"x\"\n[[step]]\nread = \"DeviceInfo1:GetInfo\"\n[[step]]\n{step}\n");
        let (number, error, calls) = refused(&text, WRITE).await;
        assert_eq!(number, 2);
        match error {
            change::Error::Call(generic::Error::Refused { class: c, .. }) => {
                assert_eq!(c.name(), class);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(calls, Vec::<String>::new());
    }
}

#[tokio::test]
async fn refuses_changes_without_the_permit() {
    let (number, error, calls) = refused(GUEST_ON, Permit::default()).await;
    assert_eq!(number, 2);
    assert!(
        matches!(error, change::Error::NotPermitted { .. }),
        "{error:?}"
    );
    assert_eq!(calls, Vec::<String>::new());
}

#[tokio::test]
async fn refuses_unknown_services_actions_and_arguments() {
    for (step, expected) in [
        ("read = \"Nothing1:GetInfo\"", "no service matches"),
        ("read = \"DeviceInfo1:GetNothing\"", "has no action"),
        (
            "read = \"DeviceInfo1:GetInfo\"\narguments = { NewIndex = \"0\" }",
            "has no input",
        ),
        ("change = \"DeviceInfo1:SetNothing\"", "has no action"),
    ] {
        let text = format!("name = \"x\"\n[[step]]\n{step}\n");
        let (number, error, calls) = refused(&text, WRITE).await;
        assert_eq!(number, 1);
        assert!(error.to_string().contains(expected), "{error}");
        // Only a change reads the identity of the device for the check.
        if step.starts_with("read") {
            assert!(calls.is_empty(), "{calls:?}");
        } else {
            assert!(!calls.iter().any(|c| c != "GetInfo"), "{calls:?}");
        }
    }
}

#[tokio::test]
async fn stops_when_a_change_cannot_be_planned() {
    let setup = Setup::new().await;
    let file = setup.dir.path().join("file");
    std::fs::write(&file, "").unwrap();
    let mut changer = setup.changer(WRITE);
    let mut settings_dir = Changer::new(
        setup.sim.client().build().unwrap(),
        Settings {
            permit: WRITE,
            targets: Targets {
                allow: vec![changer.identity().await.unwrap()],
                deny: Vec::new(),
            },
            // Tokens cannot be saved in a file.
            dir: file,
            source: "test",
        },
    );
    let scenario = Scenario::parse(GUEST_ON).unwrap();
    let error = record(&mut settings_dir, &scenario, "1", |_, _| {})
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Change(change::Error::State { .. })),
        "{error:?}"
    );
    assert!(!setup.calls().contains(&"SetEnable".to_owned()));
}

#[test]
fn parses_scenarios() {
    let scenario = Scenario::parse(GUEST_ON).unwrap();
    assert_eq!(scenario.name, "guest network on");
    assert_eq!(scenario.steps.len(), 4);
    assert_eq!(scenario.steps[2], Step::Wait { milliseconds: 10 });
    let urn = "name = \"x\"\n[[step]]\nread = \"urn:dslforum-org:service:DeviceInfo:1:GetInfo\"\n";
    assert_eq!(
        Scenario::parse(urn).unwrap().steps[0],
        Step::Read {
            service: "urn:dslforum-org:service:DeviceInfo:1".to_owned(),
            action: "GetInfo".to_owned(),
            arguments: BTreeMap::new(),
        }
    );
}

#[test]
fn rejects_invalid_scenarios() {
    let error = |text: &str| Scenario::parse(text).unwrap_err().to_string();
    assert_eq!(error("name = \"x\"\n"), "the scenario has no steps");
    assert_eq!(
        error("name = \"x\"\nfoo = 1\n"),
        "the scenario is not valid"
    );
    let mixed = "name = \"x\"\n[[step]]\nread = \"A:B\"\nwait = \"1s\"\n";
    assert!(
        error(mixed).starts_with("step 1: needs one of"),
        "{}",
        error(mixed)
    );
    let waiting = "name = \"x\"\n[[step]]\nwait = \"1s\"\narguments = { A = \"1\" }\n";
    assert!(error(waiting).starts_with("step 1: needs one of"));
    for reference in ["GetInfo", ":GetInfo", "DeviceInfo1:"] {
        let text = format!("name = \"x\"\n[[step]]\nchange = \"{reference}\"\n");
        assert_eq!(
            error(&text),
            format!("step 1: {reference:?} is not like Service:Action")
        );
    }
    let long = "name = \"x\"\n[[step]]\nread = \"A:B\"\n[[step]]\nwait = \"2h\"\n";
    assert_eq!(
        error(long),
        "step 2: \"2h\" has an unknown unit, use ms, s or m"
    );
}

#[test]
fn loads_scenarios_from_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scenario.toml");
    assert!(matches!(Scenario::load(&path), Err(Error::File { .. })));
    std::fs::write(&path, GUEST_ON).unwrap();
    assert_eq!(Scenario::load(&path).unwrap().steps.len(), 4);
}

fn transcript(steps: Vec<Entry>) -> Transcript {
    Transcript {
        scenario: "test".to_owned(),
        ignore: Vec::new(),
        fritz: "1.2.3".to_owned(),
        started: 1,
        device: Device {
            model: Some("FRITZ!Box 7690".to_owned()),
            firmware: Some("285.08.25".to_owned()),
        },
        steps,
    }
}

fn read(outputs: &[(&str, &str)], elapsed_ms: u64) -> Entry {
    Entry {
        step: Step::Read {
            service: "WLANConfiguration3".to_owned(),
            action: "GetInfo".to_owned(),
            arguments: BTreeMap::new(),
        },
        outcome: Outcome::Outputs {
            outputs: outputs
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
        },
        elapsed_ms,
    }
}

fn fault(code: u16) -> Entry {
    Entry {
        outcome: Outcome::Fault {
            code,
            description: "Invalid Action".to_owned(),
        },
        ..read(&[], 5)
    }
}

fn messages(findings: &[Finding]) -> Vec<String> {
    findings.iter().map(ToString::to_string).collect()
}

#[test]
fn saves_and_loads_transcripts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.json");
    let saved = transcript(vec![read(&[("NewEnable", "1")], 5), fault(820)]);
    saved.save(&path).unwrap();
    assert_eq!(Transcript::load(&path).unwrap(), saved);
    let text = std::fs::read_to_string(&path).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["steps"][0]["step"]["kind"], "read");
    assert_eq!(json["steps"][1]["outcome"]["kind"], "fault");

    let missing = dir.path().join("missing/a.json");
    assert!(matches!(saved.save(&missing), Err(Error::File { .. })));
    assert!(matches!(
        Transcript::load(&missing),
        Err(Error::File { .. })
    ));
    std::fs::write(&path, "{}").unwrap();
    assert!(matches!(Transcript::load(&path), Err(Error::Transcript(_))));
}

#[test]
fn compares_equal_transcripts() {
    let a = transcript(vec![read(&[("NewEnable", "1")], 5), fault(820)]);
    let comparison = compare(&a, &a.clone());
    assert!(comparison.equal);
    assert_eq!(comparison.differences, []);
    assert_eq!(comparison.notes, []);
}

#[test]
fn compares_values_and_names() {
    let a = transcript(vec![read(
        &[("NewEnable", "1"), ("NewSSID", "a"), ("NewChannel", "6")],
        5,
    )]);
    let b = transcript(vec![read(
        &[("NewEnable", "0"), ("NewStatus", "Up"), ("NewChannel", "6")],
        5,
    )]);
    let comparison = compare(&a, &b);
    assert!(!comparison.equal);
    assert_eq!(
        messages(&comparison.differences),
        [
            "step 1: read WLANConfiguration3:GetInfo: NewEnable: \"1\" vs \"0\"",
            "step 1: read WLANConfiguration3:GetInfo: NewSSID only in the first",
            "step 1: read WLANConfiguration3:GetInfo: NewStatus only in the second",
        ]
    );
}

#[test]
fn compares_ignored_values_by_presence() {
    let mut a = transcript(vec![read(
        &[("NewUpTime", "1"), ("GetInfo.NewUpTime", "1 -> 2")],
        5,
    )]);
    let b = transcript(vec![read(
        &[("NewUpTime", "9"), ("GetInfo.NewUpTime", "8 -> 9")],
        5,
    )]);
    assert_eq!(compare(&a, &b).differences.len(), 2);
    a.ignore = vec!["NewUpTime".to_owned()];
    assert!(compare(&a, &b).equal);
    assert!(compare(&b, &a).equal);
    // Present on one side only.
    let c = transcript(vec![read(&[("GetInfo.NewUpTime", "8 -> 9")], 5)]);
    assert_eq!(
        messages(&compare(&a, &c).differences),
        ["step 1: read WLANConfiguration3:GetInfo: NewUpTime only in the first"]
    );
}

#[test]
fn compares_scenario_names_and_huge_timings() {
    let a = transcript(vec![read(&[], u64::MAX)]);
    let mut b = transcript(vec![read(&[], 1)]);
    b.scenario = "other".to_owned();
    let comparison = compare(&a, &b);
    assert_eq!(
        messages(&comparison.differences),
        ["scenario \"test\" vs \"other\""]
    );
    assert_eq!(comparison.notes.len(), 1);
}

#[tokio::test]
async fn leaves_the_event_log_out_of_reads() {
    let setup = Setup::new().await;
    let transcript = setup
        .record("name = \"info\"\n[[step]]\nread = \"DeviceInfo1:GetInfo\"\n")
        .await
        .unwrap();
    let outputs = outputs(&transcript.steps[0]);
    assert!(outputs.contains_key("NewModelName"), "{outputs:?}");
    assert!(!outputs.contains_key("NewDeviceLog"), "{outputs:?}");
    assert_eq!(
        outputs.get("NewSerialNumber").map(String::as_str),
        Some(fritz_core::redact::HIDDEN)
    );
}

#[test]
fn compares_outcomes() {
    let ok = transcript(vec![read(&[("NewEnable", "1")], 5)]);
    let faulted = transcript(vec![fault(820)]);
    assert_eq!(
        messages(&compare(&ok, &faulted).differences),
        ["step 1: read WLANConfiguration3:GetInfo: outputs vs fault 820"]
    );
    assert_eq!(
        messages(&compare(&faulted, &transcript(vec![fault(401)])).differences),
        ["step 1: read WLANConfiguration3:GetInfo: fault 820 vs fault 401"]
    );
}

#[test]
fn stops_at_different_steps() {
    let one = transcript(vec![read(&[], 5)]);
    let two = transcript(vec![read(&[], 5), fault(820)]);
    let comparison = compare(&one, &two);
    assert_eq!(messages(&comparison.differences), ["1 steps vs 2"]);

    let wait = Entry {
        step: Step::Wait { milliseconds: 5 },
        outcome: Outcome::Waited,
        elapsed_ms: 5,
    };
    let a = transcript(vec![read(&[], 5), read(&[("A", "1")], 5)]);
    let b = transcript(vec![wait, read(&[("A", "2")], 5)]);
    assert_eq!(
        messages(&compare(&a, &b).differences),
        ["step 1: read WLANConfiguration3:GetInfo vs wait 5ms"]
    );
}

#[test]
fn notes_other_devices_and_slow_steps() {
    let a = transcript(vec![read(&[], 100), read(&[], 100), read(&[], 1000)]);
    let mut b = transcript(vec![read(&[], 2000), read(&[], 250), read(&[], 2500)]);
    b.device.firmware = Some("285.08.51".to_owned());
    let comparison = compare(&a, &b);
    assert!(comparison.equal);
    assert_eq!(
        messages(&comparison.notes),
        [
            "device: FRITZ!Box 7690 285.08.25 vs FRITZ!Box 7690 285.08.51",
            "step 1: read WLANConfiguration3:GetInfo: took 100 ms vs 2000 ms",
        ]
    );
}

#[tokio::test]
async fn hides_secret_arguments_in_progress_and_transcripts() {
    let setup = Setup::new().await;
    let text = r#"
name = "guest key"

[[step]]
change = "WLANConfiguration3:SetSecurityKeys"
arguments = { NewWEPKey0 = "", NewWEPKey1 = "", NewWEPKey2 = "", NewWEPKey3 = "", NewPreSharedKey = "", NewKeyPassphrase = "secret-passphrase" }
"#;
    let scenario = Scenario::parse(text).unwrap();
    let refused = record(&mut setup.changer(WRITE), &scenario, "1.2.3", |_, _| {})
        .await
        .unwrap_err();
    let shown = refused.to_string();
    assert!(shown.contains("NewKeyPassphrase=***"), "{shown}");

    let critical = Permit {
        write: true,
        critical: true,
    };
    let mut progress = Vec::new();
    let transcript = record(&mut setup.changer(critical), &scenario, "1.2.3", |_, e| {
        progress.push(e.step.to_string());
    })
    .await
    .unwrap();
    assert!(progress[0].contains("NewKeyPassphrase=***"), "{progress:?}");
    let stored = serde_json::to_string(&transcript).unwrap();
    assert!(!stored.contains("secret-passphrase"), "{stored}");
    // The device got the real value.
    let sent = setup
        .sim
        .requests()
        .into_iter()
        .find(|r| r.action.as_deref() == Some("SetSecurityKeys"))
        .unwrap();
    assert!(
        sent.arguments.contains(&(
            "NewKeyPassphrase".to_owned(),
            "secret-passphrase".to_owned()
        )),
        "{:?}",
        sent.arguments
    );
}
