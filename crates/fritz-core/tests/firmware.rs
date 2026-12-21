//! The firmware state of the simulated devices, read with getters, and the
//! check for a new version.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use fritz_core::change;
use fritz_core::firmware::{self, Firmware, State};
use fritz_core::read::Reader;
use fritz_sim::{Answer, Fixture, Injection, Sim};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fritz-sim/fixtures/fritzbox-7690/8.25"
);
const REPEATER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fritz-sim/fixtures/fritz-repeater-2400/8.25"
);

/// A download URL with a token, which must never be shown.
const DOWNLOAD: &str = "https://download.example.com/fw.image?token=f4ke70ken";

async fn read(fixture: Fixture) -> (Firmware, Vec<String>) {
    let sim = Sim::start(fixture).await.unwrap();
    let client = sim.client().build().unwrap();
    let mut reader = Reader::new(client).await.unwrap();
    let firmware = firmware::firmware(&mut reader).await.unwrap();
    (firmware, called(&sim))
}

/// The actions the simulator answered, in order.
fn called(sim: &Sim) -> Vec<String> {
    sim.requests()
        .into_iter()
        .filter(|r| r.authorized)
        .filter_map(|r| r.action)
        .collect()
}

async fn check(sim: &Sim) -> Result<Firmware, fritz_core::generic::Error> {
    let client = sim.client().build().unwrap();
    let mut reader = Reader::new(client).await.unwrap();
    firmware::check(&mut reader).await
}

/// The repeater without the service `UserInterface`, in `dir`.
fn without_interface(dir: &Path) -> Fixture {
    let repeater = Path::new(REPEATER);
    let description = fs::read_to_string(repeater.join("tr64desc.xml")).unwrap();
    let start =
        description.find("<service>\n<serviceType>urn:dslforum-org:service:UserInterface:1");
    let start = start.unwrap();
    let end = start + description[start..].find("</service>\n").unwrap() + "</service>\n".len();
    let description = format!("{}{}", &description[..start], &description[end..]);
    fs::write(dir.join("tr64desc.xml"), description).unwrap();
    for sub in ["scpd", "responses/DeviceInfo1"] {
        fs::create_dir_all(dir.join(sub)).unwrap();
    }
    for file in [
        "scpd/deviceinfoSCPD.xml",
        "responses/DeviceInfo1/GetInfo.json",
    ] {
        fs::copy(repeater.join(file), dir.join(file)).unwrap();
    }
    Fixture::load(dir).unwrap()
}

fn ok(out: &[(&str, &str)]) -> Answer {
    Answer::Ok(
        out.iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    )
}

#[tokio::test]
async fn reads_a_device_without_an_update() {
    let (firmware, called) = read(Fixture::load(FIXTURE).unwrap()).await;
    assert_eq!(
        firmware,
        Firmware {
            state: State::NoUpdate,
            installed: Some("285.08.25".to_owned()),
            build_type: Some("Release".to_owned()),
            offered: None,
            info_url: None,
            update_state: Some("Stopped".to_owned()),
            auto_update: Some("all".to_owned()),
            provider_updates: Some(true),
            last_update_time: Some("2026-08-02T03:28:11+02:00".to_owned()),
            last_update_result: Some("succeeded".to_owned()),
            previous_version: Some("285.08.22".to_owned()),
        }
    );
    // Only the getters; never X_AVM-DE_CheckUpdate.
    assert_eq!(
        called,
        [
            "GetInfo",
            "GetInfo",
            "X_AVM-DE_GetInfo",
            "X_AVM-DE_GetTR069FirmwareDownloadEnabled"
        ]
    );
}

#[tokio::test]
async fn reads_whether_the_provider_may_install_updates() {
    for (version, mode, provider) in [("8.51", "all", true), ("8.55", "notify", false)] {
        let dir = Path::new(FIXTURE).with_file_name(version);
        let (firmware, _) = read(Fixture::load(&dir).unwrap()).await;
        assert_eq!(firmware.auto_update.as_deref(), Some(mode), "{version}");
        assert_eq!(firmware.provider_updates, Some(provider), "{version}");
    }
    // Without the right to read it.
    let fixture = Fixture::load(FIXTURE).unwrap().with_answer(
        "ManagementServer1",
        "X_AVM-DE_GetTR069FirmwareDownloadEnabled",
        None,
        Answer::Fault {
            code: 606,
            description: "Action not authorized".to_owned(),
        },
    );
    let (firmware, _) = read(fixture).await;
    assert_eq!(firmware.state, State::NoUpdate);
    assert_eq!(firmware.provider_updates, None);
}

#[tokio::test]
async fn reads_an_offered_update() {
    let fixture = Fixture::load(FIXTURE).unwrap().with_answer(
        "UserInterface1",
        "GetInfo",
        None,
        ok(&[
            ("NewUpgradeAvailable", "1"),
            ("NewX_AVM-DE_BuildType", "Release"),
            ("NewX_AVM-DE_DownloadURL", DOWNLOAD),
            ("NewX_AVM-DE_InfoURL", "https://example.com/info.txt"),
            ("NewX_AVM-DE_UpdateState", "UpdateAvailable"),
            ("NewX_AVM-DE_Version", "285.08.30"),
        ]),
    );
    let (firmware, _) = read(fixture).await;
    assert_eq!(firmware.state, State::Available);
    assert_eq!(firmware.offered.as_deref(), Some("285.08.30"));
    assert_eq!(
        firmware.info_url.as_deref(),
        Some("https://example.com/info.txt")
    );
    let json = serde_json::to_string(&firmware).unwrap();
    assert!(!json.contains("f4ke70ken"), "{json}");
}

#[tokio::test]
async fn reads_a_repeater_without_the_extended_getter() {
    let fixture = Fixture::load(REPEATER).unwrap().with_answer(
        "UserInterface1",
        "X_AVM-DE_GetInfo",
        None,
        Answer::Fault {
            code: 401,
            description: "Invalid Action".to_owned(),
        },
    );
    let (firmware, _) = read(fixture).await;
    assert_eq!(
        firmware,
        Firmware {
            state: State::NoUpdate,
            installed: Some("169.08.25".to_owned()),
            build_type: Some("Release".to_owned()),
            update_state: Some("Stopped".to_owned()),
            ..Firmware::default()
        }
    );
}

#[tokio::test]
async fn reports_unknown_without_the_rights() {
    let sim = Sim::start(Fixture::load(FIXTURE).unwrap()).await.unwrap();
    sim.inject(Injection::fault("UserInterface1", "GetInfo", 606));
    let client = sim.client().build().unwrap();
    let mut reader = Reader::new(client).await.unwrap();
    let firmware = firmware::firmware(&mut reader).await.unwrap();
    assert_eq!(firmware.state, State::Unknown);
    assert_eq!(firmware.installed.as_deref(), Some("285.08.25"));
    assert_eq!(firmware.offered, None);
    // The extended getter still answers.
    assert_eq!(firmware.auto_update.as_deref(), Some("all"));
}

#[tokio::test]
async fn reports_devices_without_the_service_as_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let (firmware, called) = read(without_interface(dir.path())).await;
    assert_eq!(
        firmware,
        Firmware {
            state: State::Unsupported,
            installed: Some("169.08.25".to_owned()),
            ..Firmware::default()
        }
    );
    assert_eq!(called, ["GetInfo"]);
}

#[tokio::test]
async fn checks_for_a_new_version_before_reading() {
    let fixture = Fixture::load(FIXTURE).unwrap();
    let sim = Sim::start(fixture).await.unwrap();
    let firmware = check(&sim).await.unwrap();
    assert_eq!(firmware.state, State::NoUpdate);
    assert_eq!(
        called(&sim),
        [
            "X_AVM-DE_CheckUpdate",
            "GetInfo",
            "GetInfo",
            "X_AVM-DE_GetInfo",
            "X_AVM-DE_GetTR069FirmwareDownloadEnabled"
        ]
    );
}

#[tokio::test]
async fn fails_when_the_check_fails() {
    let sim = Sim::start(Fixture::load(FIXTURE).unwrap()).await.unwrap();
    sim.inject(Injection::fault(
        "UserInterface1",
        "X_AVM-DE_CheckUpdate",
        820,
    ));
    let error = check(&sim).await.unwrap_err();
    assert!(error.to_string().contains("820"), "{error}");
    assert_eq!(called(&sim), ["X_AVM-DE_CheckUpdate"]);
}

/// The lines of the audit log in `dir`.
fn audit(dir: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(dir.join("audit.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn logs_the_check_in_the_audit_log() {
    let sim = Sim::start(Fixture::load(FIXTURE).unwrap()).await.unwrap();
    let state = tempfile::tempdir().unwrap();
    let client = sim.client().build().unwrap();
    let mut reader = Reader::new(client).await.unwrap();
    let firmware = change::check_firmware(&mut reader, state.path(), "test")
        .await
        .unwrap();
    assert_eq!(firmware.state, State::NoUpdate);
    sim.inject(Injection::fault(
        "UserInterface1",
        "X_AVM-DE_CheckUpdate",
        820,
    ));
    let error = change::check_firmware(&mut reader, state.path(), "test")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("820"), "{error}");

    let (device, _) = change::identity(&sim.client().build().unwrap())
        .await
        .unwrap();
    let lines = audit(state.path());
    assert_eq!(lines.len(), 2, "{lines:?}");
    let checked = &lines[0];
    assert_eq!(checked["event"], "firmware_checked", "{checked}");
    assert_eq!(checked["source"], "test", "{checked}");
    assert_eq!(checked["service"], "UserInterface1", "{checked}");
    assert_eq!(checked["action"], "X_AVM-DE_CheckUpdate", "{checked}");
    assert_eq!(checked["device"], device.to_string(), "{checked}");
    assert_eq!(checked["details"]["state"], "none", "{checked}");
    assert_eq!(checked["details"]["installed"], "285.08.25", "{checked}");
    assert!(checked["details"].get("offered").is_none(), "{checked}");
    assert!(checked.get("error").is_none(), "{checked}");
    let failed = &lines[1];
    assert!(
        failed["error"].as_str().unwrap().contains("820"),
        "{failed}"
    );
    assert!(failed.get("details").is_none(), "{failed}");
}

#[tokio::test]
async fn checks_even_when_the_audit_log_cannot_be_written() {
    let sim = Sim::start(Fixture::load(FIXTURE).unwrap()).await.unwrap();
    let state = tempfile::tempdir().unwrap();
    // A file where the directory should be.
    let file = state.path().join("file");
    fs::write(&file, "").unwrap();
    let client = sim.client().build().unwrap();
    let mut reader = Reader::new(client).await.unwrap();
    let firmware = change::check_firmware(&mut reader, &file, "test")
        .await
        .unwrap();
    assert_eq!(firmware.state, State::NoUpdate);
}

#[tokio::test]
async fn logs_nothing_for_devices_without_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let sim = Sim::start(without_interface(dir.path())).await.unwrap();
    let state = tempfile::tempdir().unwrap();
    let client = sim.client().build().unwrap();
    let mut reader = Reader::new(client).await.unwrap();
    let firmware = change::check_firmware(&mut reader, state.path(), "test")
        .await
        .unwrap();
    assert_eq!(firmware.state, State::Unsupported);
    assert!(!state.path().join("audit.jsonl").exists());
}

#[tokio::test]
async fn does_not_check_devices_without_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let sim = Sim::start(without_interface(dir.path())).await.unwrap();
    let firmware = check(&sim).await.unwrap();
    assert_eq!(firmware.state, State::Unsupported);
    assert_eq!(called(&sim), ["GetInfo"]);
}

async fn check_within(sim: &Sim, budget: Duration) -> Firmware {
    let client = sim.client().build().unwrap();
    let mut reader = Reader::new(client).await.unwrap();
    let interval = Duration::from_millis(1);
    firmware::check_within(&mut reader, interval, budget)
        .await
        .unwrap()
}

#[tokio::test]
async fn waits_until_the_device_finished_its_check() {
    let sim = Sim::start(Fixture::load(FIXTURE).unwrap()).await.unwrap();
    sim.inject(Injection::Check {
        checking: 4,
        offered: Some("285.08.60".to_owned()),
    });
    let firmware = check_within(&sim, Duration::from_secs(30)).await;
    assert_eq!(firmware.state, State::Available);
    assert_eq!(firmware.offered.as_deref(), Some("285.08.60"));
    assert_eq!(firmware.update_state.as_deref(), Some("UpdateAvailable"));
    let infos = called(&sim).iter().filter(|a| *a == "GetInfo").count();
    assert!(infos > 2, "read only once: {:?}", called(&sim));
}

#[tokio::test]
async fn finds_no_update_after_waiting() {
    let sim = Sim::start(Fixture::load(FIXTURE).unwrap()).await.unwrap();
    sim.inject(Injection::Check {
        checking: 2,
        offered: None,
    });
    let firmware = check_within(&sim, Duration::from_secs(30)).await;
    assert_eq!(firmware.state, State::NoUpdate);
    assert_eq!(firmware.update_state.as_deref(), Some("NoUpdate"));
}

#[tokio::test]
async fn reports_unknown_when_the_check_does_not_finish() {
    let sim = Sim::start(Fixture::load(FIXTURE).unwrap()).await.unwrap();
    sim.inject(Injection::Check {
        checking: u32::MAX,
        offered: None,
    });
    let firmware = check_within(&sim, Duration::ZERO).await;
    assert_eq!(firmware.state, State::Unknown);
    assert_eq!(firmware.update_state.as_deref(), Some("Started"));
}

#[tokio::test]
async fn checks_older_firmware_for_release_versions() {
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../fritz-sim/fixtures/fritzwlan-repeater-1750e/7.32"
    );
    let sim = Sim::start(Fixture::load(fixture).unwrap()).await.unwrap();
    check(&sim).await.unwrap();
    let request = sim
        .requests()
        .into_iter()
        .filter(|r| r.authorized)
        .find(|r| r.action.as_deref() == Some("X_AVM-DE_CheckUpdate"))
        .unwrap();
    let labor = ("NewX_AVM-DE_LaborVersion".to_owned(), String::new());
    assert_eq!(request.arguments, [labor]);
}
