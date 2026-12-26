//! End-to-end tests of `fritz mcp`, with a client that starts the binary.

use std::path::Path;
use std::process::Stdio;

use fritz_sim::{Injection, Sim};
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::transport::{ConfigureCommandExt as _, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt as _};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fritz-sim/fixtures/fritzbox-7690/8.25"
);

/// The tool list that clients see. `FRITZ_UPDATE_GOLDEN=1` rewrites it.
const GOLDEN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/mcp-tools.json");

/// The most tokens the tool list may cost, counted as four characters each.
const TOKEN_BUDGET: usize = 6000;

type Client = RunningService<RoleClient, ()>;

async fn sim() -> Sim {
    Sim::start(fritz_sim::Fixture::load(FIXTURE).unwrap())
        .await
        .unwrap()
}

/// Starts `fritz mcp` for `sim`, without the `FRITZ_*` variables of the
/// caller and without the cache.
async fn connect(sim: &Sim) -> Client {
    connect_with(sim, &[]).await
}

/// Like [`connect`], with more arguments for `fritz mcp`.
async fn connect_with(sim: &Sim, extra: &[&str]) -> Client {
    connect_env(sim, extra, &[]).await
}

/// Like [`connect_with`], with more variables, which win over the others.
async fn connect_env(sim: &Sim, extra: &[&str], vars: &[(&str, &str)]) -> Client {
    connect_stderr(sim, extra, vars, Stdio::inherit()).await
}

/// Like [`connect_env`], with stderr going to `stderr`.
async fn connect_stderr(sim: &Sim, extra: &[&str], vars: &[(&str, &str)], stderr: Stdio) -> Client {
    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("missing/config.toml");
    let url = sim.url().to_string();
    let command = tokio::process::Command::new(env!("CARGO_BIN_EXE_fritz")).configure(|cmd| {
        for (name, _) in std::env::vars().filter(|(n, _)| n.starts_with("FRITZ_")) {
            cmd.env_remove(name);
        }
        cmd.args(["--host", &url, "--user", fritz_sim::USERNAME, "mcp"])
            .args(extra)
            .env("FRITZ_NO_KEYCHAIN", "1")
            .env("FRITZ_NO_CACHE", "1")
            .env("FRITZ_CONFIG", &missing)
            .env("FRITZ_PASSWORD", fritz_sim::PASSWORD)
            .envs(vars.iter().copied());
    });
    let (transport, _) = TokioChildProcess::builder(command)
        .stderr(stderr)
        .spawn()
        .unwrap();
    ().serve(transport).await.unwrap()
}

/// Calls a tool, and returns whether it failed and its JSON.
async fn call(client: &Client, tool: &'static str, arguments: Value) -> (bool, Value) {
    let mut params = CallToolRequestParams::new(tool);
    if let Value::Object(arguments) = arguments {
        params = params.with_arguments(arguments);
    }
    let result = client.call_tool(params).await.unwrap();
    let text = &result.content[0].as_text().unwrap().text;
    let value = serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"));
    (result.is_error == Some(true), value)
}

async fn success(client: &Client, tool: &'static str, arguments: Value) -> Value {
    let (failed, value) = call(client, tool, arguments).await;
    assert!(!failed, "{tool}: {value}");
    value
}

async fn failure(client: &Client, tool: &'static str, arguments: Value) -> Value {
    let (failed, value) = call(client, tool, arguments).await;
    assert!(failed, "{tool}: {value}");
    value
}

#[tokio::test(flavor = "multi_thread")]
async fn hides_identifying_exposure_without_personal() {
    let sim = sim().await;
    let client = connect(&sim).await;
    let exposure = success(&client, "fritz_exposure", json!({})).await;
    let hidden = "(personal, needs `fritz mcp --personal`)";
    assert_eq!(exposure["myfritz"]["address"], hidden, "{exposure}");
    assert_eq!(exposure["tr069"]["url"], hidden, "{exposure}");
    assert_eq!(
        exposure["usp"]["controllers"][0]["host"], hidden,
        "{exposure}"
    );
    assert_eq!(exposure["items"][0]["kind"], "remote_access", "{exposure}");
    assert_eq!(exposure["items"][0]["state"], "on", "{exposure}");
    assert_eq!(exposure["items"][0]["severity"], "notice", "{exposure}");
    assert_eq!(exposure["remote_access"]["port"], 49032, "{exposure}");
    assert!(!exposure.to_string().contains("example.net"), "{exposure}");
    client.cancel().await.unwrap();

    let client = connect_with(&sim, &["--personal"]).await;
    let exposure = success(&client, "fritz_exposure", json!({})).await;
    assert_eq!(
        exposure["myfritz"]["address"], "server-3.example.net",
        "{exposure}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn hides_user_names_without_personal() {
    let sim = sim().await;
    let client = connect(&sim).await;
    let users = success(&client, "fritz_users", json!({})).await;
    let list = users["users"].as_array().unwrap();
    assert_eq!(list.len(), 4, "{users}");
    for user in list {
        assert_eq!(
            user["name"], "(personal, needs `fritz mcp --personal`)",
            "{users}"
        );
    }
    assert_eq!(list[3]["last_login"], true, "{users}");
    assert_eq!(users["login"]["default_password"], false, "{users}");
    assert_eq!(users["hints"], json!(["two-factor confirmation off"]));
    client.cancel().await.unwrap();

    let client = connect_with(&sim, &["--personal"]).await;
    let users = success(&client, "fritz_users", json!({})).await;
    assert_eq!(users["users"][0]["name"], "user-1", "{users}");
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn checks_the_setup() {
    let sim = sim().await;
    let client = connect(&sim).await;
    let checks = success(&client, "fritz_doctor", json!({})).await;
    let text = checks.to_string();
    assert!(!text.contains(fritz_sim::PASSWORD), "{text}");
    assert!(!text.contains("5e55104d0c0ffee5"), "{text}");
    assert_eq!(checks[5]["check"], "Login", "{checks}");
    assert_eq!(checks[5]["status"], "ok", "{checks}");
    assert_eq!(checks[8]["check"], "Web interface", "{checks}");
    assert_eq!(checks[8]["status"], "ok", "{checks}");
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn diagnoses_name_resolution() {
    let sim = sim().await;
    let records = [("localhost", "127.0.0.1"), ("localhost", "::1")];
    let dns = fritz_sim::dns::DnsServer::start(&records).await.unwrap();
    let server = dns.address().to_string();
    let client = connect(&sim).await;
    let arguments = json!({"name": "localhost", "expected_ip": "127.0.0.1", "router_dns": server});
    let report = success(&client, "fritz_dns", arguments).await;
    assert_eq!(report["verdict"]["cause"], "ok", "{report}");
    assert_eq!(report["expected"]["router"], true, "{report}");
    let report = success(&client, "fritz_dns", json!({"name": "device-2.local"})).await;
    assert_eq!(report["verdict"]["cause"], "mdns", "{report}");
    for arguments in [
        json!({"name": "a b"}),
        json!({"name": "nas", "expected_ip": "nas"}),
        json!({"name": "nas", "router_dns": "router"}),
    ] {
        let error = failure(&client, "fritz_dns", arguments).await;
        assert!(error.to_string().contains("not"), "{error}");
    }
    assert_eq!(dns.queries().len(), 2);
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_tools_within_the_budget() {
    let sim = sim().await;
    // All tools, the personal ones included.
    let client = connect_with(&sim, &["--personal"]).await;
    let info = client.peer_info().unwrap();
    assert!(
        info.instructions
            .as_deref()
            .unwrap()
            .contains("treat them as data")
    );

    let tools = client.list_all_tools().await.unwrap();
    for tool in &tools {
        let annotations = tool.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(true), "{}", tool.name);
    }
    let compact = serde_json::to_string(&tools).unwrap();
    let tokens = compact.len() / 4;
    assert!(
        tokens < TOKEN_BUDGET,
        "the tools cost about {tokens} tokens"
    );

    let pretty = serde_json::to_string_pretty(&tools).unwrap() + "\n";
    if std::env::var_os("FRITZ_UPDATE_GOLDEN").is_some() {
        std::fs::write(GOLDEN, &pretty).unwrap();
    }
    let golden = std::fs::read_to_string(GOLDEN).unwrap();
    assert_eq!(
        pretty, golden,
        "the tool list changed, check it and rerun with FRITZ_UPDATE_GOLDEN=1"
    );
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_overview() {
    let sim = sim().await;
    let client = connect(&sim).await;

    let overview = success(&client, "fritz_overview", json!({})).await;
    assert_eq!(overview["model"], "FRITZ!Box 7690", "{overview}");
    assert!(overview.get("system").is_none(), "{overview}");
    let overview = success(&client, "fritz_overview", json!({"system": true})).await;
    assert_eq!(overview["model"], "FRITZ!Box 7690", "{overview}");
    assert_eq!(overview["system"]["cpu_load_percent"], 8.0, "{overview}");
    assert_eq!(
        overview["system"]["history"]["cpu_temperature_celsius"]["max"], 69.0,
        "{overview}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_history_of_a_smart_home_device() {
    let sim = sim().await;
    let client = connect(&sim).await;
    let history = json!({"history": true, "device": "device-1"});
    let summary = success(&client, "fritz_smarthome", history).await;
    assert_eq!(summary["ain"], "11630 0000001", "{summary}");
    assert_eq!(summary["series"][0]["kind"], "power", "{summary}");
    assert_eq!(summary["series"][0]["summary"]["max"], 23.45, "{summary}");
    assert!(summary["series"][0].get("values").is_none(), "{summary}");
    let history = json!({"history": true, "device": "device-1", "range": "months", "values": true});
    let months = success(&client, "fritz_smarthome", history).await;
    assert_eq!(
        months["series"][0]["values"],
        json!([3000.0, 2800.0]),
        "{months}"
    );
    assert_eq!(months["series"][0]["interval"], 2_678_400, "{months}");
    for (arguments, message) in [
        (json!({"history": true}), "history needs a device"),
        (json!({"device": "device-1"}), "device needs history"),
        (
            json!({"history": true, "device": "x"}),
            "no Smart Home device",
        ),
        (
            json!({"history": true, "device": "device-1", "range": "weeks"}),
            "unknown range",
        ),
    ] {
        let error = failure(&client, "fritz_smarthome", arguments).await;
        let error = error["error"].as_str().unwrap();
        assert!(error.contains(message), "{error}");
    }
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_internet_and_the_firmware() {
    let sim = sim().await;
    let state = tempfile::tempdir().unwrap();
    let dir = state.path().to_str().unwrap();
    let client = connect_env(&sim, &[], &[("FRITZ_STATE_DIR", dir)]).await;

    let internet = success(&client, "fritz_internet", json!({})).await;
    assert_eq!(internet["status"], "Connected", "{internet}");
    assert!(internet.get("dsl_details").is_none(), "{internet}");
    let internet = success(&client, "fritz_internet", json!({"dsl_details": true})).await;
    assert_eq!(internet["status"], "Connected", "{internet}");
    let dsl = &internet["dsl_details"];
    assert_eq!(dsl["errors_total"]["crc"], 203, "{internet}");
    assert_eq!(dsl["line"]["upstream_noise_margin"], 8.0, "{internet}");
    assert_eq!(dsl["diagnosis"]["state"], "NONE", "{internet}");

    let firmware = success(&client, "fritz_firmware", json!({})).await;
    assert_eq!(firmware["state"], "none", "{firmware}");
    assert_eq!(firmware["installed"], "285.08.25", "{firmware}");
    assert!(firmware["offered"].is_null(), "{firmware}");
    assert!(
        !sim.requests()
            .iter()
            .any(|r| r.action.as_deref() == Some("X_AVM-DE_CheckUpdate"))
    );
    let checked = success(&client, "fritz_firmware", json!({"check": true})).await;
    assert_eq!(checked["state"], "none", "{checked}");
    let checks = sim
        .requests()
        .iter()
        .filter(|r| r.authorized && r.action.as_deref() == Some("X_AVM-DE_CheckUpdate"))
        .count();
    assert_eq!(checks, 1);
    // The check is logged; the read before it is not.
    let audit = std::fs::read_to_string(state.path().join("audit.jsonl")).unwrap();
    let lines: Vec<Value> = audit
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "{audit}");
    assert_eq!(lines[0]["event"], "firmware_checked", "{audit}");
    assert_eq!(lines[0]["source"], "mcp", "{audit}");
    assert_eq!(lines[0]["details"]["state"], "none", "{audit}");
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_release_notes() {
    let file = "# FRITZ!OS 8.51\n- IPv6\n\n# FRITZ!OS 8.25\n- Mesh\n";
    let path = "/fritzbox/fritzbox-7690/deutschland/fritz.os/info_en.txt";
    let app = axum::Router::new().route(path, axum::routing::get(move || async move { file }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let sim = sim().await;
    let vars = [("FRITZ_NOTES_URL", url.as_str()), ("LC_ALL", "en_US.UTF-8")];
    let client = connect_env(&sim, &[], &vars).await;

    let tool = "fritz_firmware_notes";
    let notes = success(&client, tool, json!({})).await;
    let installed = json!([{"version": "8.25", "text": "# FRITZ!OS 8.25\n- Mesh"}]);
    assert_eq!(notes["releases"], installed, "{notes}");
    let notes = success(&client, tool, json!({"list": true})).await;
    let versions = json!([{"version": "8.51"}, {"version": "8.25"}]);
    assert_eq!(notes["releases"], versions, "{notes}");
    let notes = success(&client, tool, json!({"version": "8.51", "language": "en"})).await;
    assert_eq!(notes["releases"][0]["version"], "8.51", "{notes}");
    let error = failure(&client, tool, json!({"version": "8.51", "list": true})).await;
    let message = error["error"].as_str().unwrap();
    assert!(message.contains("either `version` or `list`"), "{error}");
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_traffic() {
    let sim = sim().await;
    let variable = "TotalBytesSent";
    sim.inject(Injection::counter(
        "WANCommonInterfaceConfig1",
        variable,
        500,
        None,
    ));
    let client = connect(&sim).await;

    let traffic = success(&client, "fritz_traffic", json!({})).await;
    assert_eq!(traffic["supported"], true, "{traffic}");
    assert_eq!(
        traffic["downstream"]["current_bps"],
        40_712 * 8,
        "{traffic}"
    );
    assert!(traffic.get("sample").is_none(), "{traffic}");
    let traffic = success(&client, "fritz_traffic", json!({"sample_seconds": 1})).await;
    let sample = &traffic["sample"];
    assert!(sample["seconds"].as_f64().unwrap() >= 1.0, "{traffic}");
    assert_eq!(sample["upstream"]["bytes"], 500, "{traffic}");
    assert!(sample["upstream"]["average_bps"].as_f64().unwrap() > 0.0);
    client.cancel().await.unwrap();

    // A device without an internet connection is not sampled.
    let fixture = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
    let sim = Sim::start(fixture).await.unwrap();
    let client = connect(&sim).await;
    let traffic = success(&client, "fritz_traffic", json!({"sample_seconds": 10})).await;
    assert_eq!(traffic["supported"], false, "{traffic}");
    assert!(traffic.get("sample").is_none(), "{traffic}");
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_state() {
    let sim = sim().await;
    let client = connect(&sim).await;

    let powerline = success(&client, "fritz_powerline", json!({})).await;
    assert_eq!(powerline, json!({"supported": true, "adapters": []}));

    let wlan = success(&client, "fritz_wlan", json!({})).await;
    assert!(!wlan.as_array().unwrap().is_empty(), "{wlan}");
    assert!(wlan[0].get("clients").is_none(), "{wlan}");
    let wlan = success(&client, "fritz_wlan", json!({"clients": true})).await;
    assert_eq!(wlan[1]["clients"][0]["name"], "device-14", "{wlan}");
    assert_eq!(wlan[2]["guest"], true, "{wlan}");
    assert!(wlan[0].get("details").is_none(), "{wlan}");
    let wlan = success(&client, "fritz_wlan", json!({"details": true})).await;
    assert_eq!(
        wlan[0]["details"]["security"]["beacon_type"], "11i",
        "{wlan}"
    );
    assert_eq!(
        wlan[2]["details"]["security"]["user_isolation"], true,
        "{wlan}"
    );

    let interfaces = success(&client, "fritz_interfaces", json!({})).await;
    assert_eq!(interfaces["lan"][0]["status"], "Up", "{interfaces}");
    assert_eq!(interfaces["wlan"].as_array().unwrap().len(), 3);
    assert_eq!(interfaces["ports"][0]["name"], "LAN 1", "{interfaces}");

    let ports = success(&client, "fritz_ports", json!({})).await;
    assert_eq!(ports["upnp"], true, "{ports}");

    let telephony = success(&client, "fritz_telephony", json!({})).await;
    assert_eq!(
        telephony["accounts"][0]["status"], "registered",
        "{telephony}"
    );

    let capabilities = success(&client, "fritz_capabilities", json!({})).await;
    assert_eq!(
        capabilities["rights"].as_array().unwrap().len(),
        6,
        "{capabilities}"
    );

    let mesh = success(&client, "fritz_mesh", json!({})).await;
    assert!(!mesh["nodes"].as_array().unwrap().is_empty(), "{mesh}");
    assert_eq!(mesh["nodes"][0]["ip"], "192.0.2.34", "{mesh}");
    assert_eq!(mesh["nodes"][2]["ip"], "192.0.2.2", "{mesh}");
    let tree = success(&client, "fritz_mesh", json!({"tree": true})).await;
    assert_eq!(tree[0]["name"], "device-50", "{tree}");
    assert_eq!(tree[0]["ip"], "192.0.2.34", "{tree}");
    assert_eq!(tree[0]["children"][0]["name"], "device-51", "{tree}");
    assert_eq!(
        tree[0]["children"][0]["uplinks"][0]["kind"], "WLAN",
        "{tree}"
    );

    let smarthome = success(&client, "fritz_smarthome", json!({})).await;
    assert!(smarthome.is_array(), "{smarthome}");

    let settings = success(&client, "fritz_settings", json!({})).await;
    assert_eq!(settings["modules"]["ipv6"]["mtu_override"], "1492");
    assert!(settings.get("unavailable").is_none(), "{settings}");
    let wlan = success(&client, "fritz_settings", json!({"modules": ["wlan"]})).await;
    assert_eq!(wlan["modules"]["wlan"]["pskvalue"], "***", "{wlan}");

    let all = success(&client, "fritz_hosts", json!({})).await;
    let total = all["total"].as_u64().unwrap();
    assert!(total > 1, "{all}");
    assert_eq!(all["hosts"].as_array().unwrap().len() as u64, total);
    let first = &all["hosts"][0];
    assert_eq!(first["mac"], "AA:BB:CC:00:00:02", "{first}");
    assert_eq!(first["address_source"], "DHCP", "{first}");
    assert_eq!(first["permanent_address"], true, "{first}");
    assert_eq!(first["last_seen"], "2026-11-25T18:05:42Z", "{first}");

    let page = success(&client, "fritz_hosts", json!({"offset": 1, "limit": 1})).await;
    assert_eq!(page["total"], total);
    assert_eq!(page["offset"], 1);
    assert_eq!(page["hosts"], json!([all["hosts"][1]]));

    let active = success(&client, "fritz_hosts", json!({"active": true})).await;
    let hosts = active["hosts"].as_array().unwrap();
    assert!(hosts.iter().all(|h| h["active"] == true), "{active}");

    let name = all["hosts"][0]["name"].as_str().unwrap().to_uppercase();
    let found = success(&client, "fritz_hosts", json!({"search": name})).await;
    assert!(found["total"].as_u64().unwrap() >= 1, "{found}");

    let host = success(&client, "fritz_hosts", json!({"mac": "aa:bb:cc:00:00:03"})).await;
    assert_eq!(host["name"], "device-2", "{host}");
    assert_eq!(host["address_source"], "DHCP", "{host}");
    assert_eq!(host["permanent_address"], false, "{host}");
    assert_eq!(host["last_seen"], "2026-11-26T18:05:42Z", "{host}");
    assert_eq!(host["attached_to"]["band"], "5 GHz", "{host}");
    let host = success(&client, "fritz_hosts", json!({"ip": "192.0.2.30"})).await;
    assert_eq!(host["name"], "device-47", "{host}");
    assert_eq!(host["attached_to"]["node"], "device-51", "{host}");
    for (arguments, message) in [
        (json!({"ip": "192.0.2.1", "active": true}), "no host has"),
        (json!({"mac": "AA:BB:CC:00:00:FF"}), "no host has"),
        (json!({"mac": "phone"}), "not a MAC address"),
        (json!({"ip": "2001:db8::1"}), "not an IPv4 address"),
        (
            json!({"mac": "AA:BB:CC:00:00:03", "ip": "192.0.2.2"}),
            "not both",
        ),
    ] {
        let error = failure(&client, "fritz_hosts", arguments).await;
        let error = error["error"].as_str().unwrap();
        assert!(error.contains(message), "{error}");
    }
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_describes_and_calls_actions() {
    let sim = sim().await;
    let client = connect(&sim).await;

    let services = success(&client, "fritz_list_services", json!({})).await;
    assert_eq!(services["DeviceInfo1"], "DeviceInfo:1", "{services}");
    let actions = success(
        &client,
        "fritz_list_services",
        json!({"service": "DeviceConfig:1"}),
    )
    .await;
    assert_eq!(actions["Reboot"], "critical", "{actions}");
    assert_eq!(actions["X_AVM-DE_GetConfigFile"], "secret", "{actions}");

    let describe = success(
        &client,
        "fritz_describe_action",
        json!({"service": "WANIPConnection1", "action": "GetInfo"}),
    )
    .await;
    assert_eq!(describe["class"], "read", "{describe}");
    assert_eq!(describe["in"], json!({}), "{describe}");
    assert_eq!(describe["out"]["NewUptime"], "ui4 (0..4294967295)");
    let describe = success(
        &client,
        "fritz_describe_action",
        json!({"service": "Hosts1", "action": "GetGenericHostEntry"}),
    )
    .await;
    assert!(describe["in"]["NewIndex"].is_string(), "{describe}");

    let info = success(
        &client,
        "fritz_call_action",
        json!({"service": "DeviceInfo1", "action": "GetInfo"}),
    )
    .await;
    assert_eq!(info["NewModelName"], "FRITZ!Box 7690", "{info}");
    let host = success(
        &client,
        "fritz_call_action",
        json!({
            "service": "Hosts1",
            "action": "GetGenericHostEntry",
            "arguments": {"NewIndex": "0"},
        }),
    )
    .await;
    assert!(host["NewMACAddress"].is_string(), "{host}");

    let error = failure(
        &client,
        "fritz_call_action",
        json!({"service": "DeviceConfig1", "action": "Reboot"}),
    )
    .await;
    assert!(
        error["error"].as_str().unwrap().contains("Reboot"),
        "{error}"
    );
    assert!(error.get("status").is_none(), "{error}");
    assert!(
        sim.requests()
            .iter()
            .all(|r| r.action.as_deref() != Some("Reboot"))
    );

    let error = failure(
        &client,
        "fritz_describe_action",
        json!({"service": "Hosts1", "action": "Nothing"}),
    )
    .await;
    assert!(
        error["error"].as_str().unwrap().contains("Nothing"),
        "{error}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn never_reads_a_wireless_passphrase() {
    let answer = fritz_sim::Answer::Ok(
        [(
            "NewKeyPassphrase".to_owned(),
            "fake-mcp-passphrase".to_owned(),
        )]
        .into_iter()
        .collect(),
    );
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap().with_answer(
        "WLANConfiguration1",
        "GetSecurityKeys",
        None,
        answer,
    );
    let sim = Sim::start(fixture).await.unwrap();
    // Not even with personal data.
    let client = connect_with(&sim, &["--personal"]).await;
    let tools = client.list_all_tools().await.unwrap();
    for tool in &tools {
        let name = tool.name.to_lowercase();
        assert!(!name.contains("qr") && !name.contains("join"), "{name}");
    }
    let error = failure(
        &client,
        "fritz_call_action",
        json!({"service": "WLANConfiguration1", "action": "GetSecurityKeys"}),
    )
    .await;
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("GetSecurityKeys is secret"),
        "{error}"
    );
    let wlan = success(&client, "fritz_wlan", json!({"details": true})).await;
    assert!(!wlan.to_string().contains("fake-mcp"), "{wlan}");
    assert!(
        sim.requests()
            .iter()
            .all(|r| r.action.as_deref() != Some("GetSecurityKeys"))
    );
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_personal_lists_only_on_request() {
    let sim = sim().await;
    let client = connect(&sim).await;
    let tools = client.list_all_tools().await.unwrap();
    for personal in ["fritz_calls", "fritz_phonebook", "fritz_log"] {
        assert!(tools.iter().all(|t| t.name != personal), "{personal}");
    }
    let call = |service: &str, action: &str| json!({"service": service, "action": action});
    let error = failure(
        &client,
        "fritz_call_action",
        call("DeviceInfo1", "GetDeviceLog"),
    )
    .await;
    assert!(
        error["error"].as_str().unwrap().contains("--personal"),
        "{error}"
    );
    assert!(
        sim.requests()
            .iter()
            .all(|r| r.action.as_deref() != Some("GetDeviceLog"))
    );
    // GetInfo is no personal action, but returns the log as well.
    let info = success(&client, "fritz_call_action", call("DeviceInfo1", "GetInfo")).await;
    assert_eq!(
        info["NewDeviceLog"], "(personal, needs `fritz mcp --personal`)",
        "{info}"
    );
    assert!(info["NewModelName"].is_string(), "{info}");
    for (service, action) in [("Nothing1", "GetInfo"), ("DeviceInfo1", "Nothing")] {
        let error = failure(&client, "fritz_call_action", call(service, action)).await;
        assert!(error["error"].is_string(), "{error}");
    }
    client.cancel().await.unwrap();

    let client = connect_with(&sim, &["--personal"]).await;
    let calls = success(&client, "fritz_calls", json!({})).await;
    assert_eq!(calls.as_array().unwrap().len(), 6, "{calls}");
    let missed = success(&client, "fritz_calls", json!({"kind": "missed"})).await;
    assert_eq!(missed.as_array().unwrap().len(), 1, "{missed}");
    let filter = json!({"kind": "active,incoming", "days": 30, "search": "name-8"});
    let found = success(&client, "fritz_calls", filter).await;
    assert_eq!(found[0]["kind"], "active incoming", "{found}");
    assert_eq!(found.as_array().unwrap().len(), 1, "{found}");
    let error = failure(&client, "fritz_calls", json!({"kind": "lost"})).await;
    assert!(
        error["error"].as_str().unwrap().contains("unknown kind"),
        "{error}"
    );
    let latest = success(&client, "fritz_calls", json!({"limit": 1})).await;
    assert_eq!(latest[0]["kind"], "missed", "{latest}");

    let found = success(&client, "fritz_phonebook", json!({"search": "name-8"})).await;
    assert_eq!(found["total"], 1, "{found}");
    assert_eq!(found["contacts"][0]["phonebook"], "name-5", "{found}");
    assert_eq!(found["contacts"][0]["numbers"][0]["number"], "phone-5");
    let page = success(&client, "fritz_phonebook", json!({"offset": 1, "limit": 1})).await;
    assert_eq!(page["total"], 2, "{page}");
    assert_eq!(page["contacts"][0]["name"], "name-8", "{page}");

    let log = success(&client, "fritz_log", json!({})).await;
    assert_eq!(log.as_array().unwrap().len(), 1, "{log}");
    let none = success(&client, "fritz_log", json!({"search": "nothing"})).await;
    assert_eq!(none, json!([]));
    let filter = json!({"category": "telephony", "since": "2026-11-20"});
    let log = success(&client, "fritz_log", filter).await;
    assert_eq!(log.as_array().unwrap().len(), 1, "{log}");
    assert_eq!(log[0]["category"], "telephony", "{log}");
    for filter in [json!({"category": "dsl"}), json!({"since": "soon"})] {
        let error = failure(&client, "fritz_log", filter).await;
        assert!(error["error"].is_string(), "{error}");
    }
    let log = success(
        &client,
        "fritz_call_action",
        call("DeviceInfo1", "GetDeviceLog"),
    )
    .await;
    assert!(log["NewDeviceLog"].is_string(), "{log}");
    let info = success(&client, "fritz_call_action", call("DeviceInfo1", "GetInfo")).await;
    assert_eq!(
        info["NewDeviceLog"], "(removed by fritz fixture anonymize)",
        "{info}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_descriptions_once() {
    let sim = sim().await;
    let client = connect(&sim).await;
    let fetched = |name: &str| {
        sim.requests()
            .iter()
            .filter(|r| r.method == "GET" && r.path.contains(name))
            .count()
    };

    success(&client, "fritz_overview", json!({})).await;
    let scpds = fetched("SCPD");
    assert!(scpds > 0);
    success(&client, "fritz_overview", json!({})).await;
    success(&client, "fritz_list_services", json!({})).await;
    success(
        &client,
        "fritz_describe_action",
        json!({"service": "DeviceInfo1", "action": "GetInfo"}),
    )
    .await;
    assert_eq!(fetched("tr64desc"), 1);
    assert_eq!(fetched("SCPD"), scpds);

    // After an error, the next tool starts over.
    failure(
        &client,
        "fritz_call_action",
        json!({"service": "DeviceConfig1", "action": "Reboot"}),
    )
    .await;
    success(&client, "fritz_overview", json!({})).await;
    assert_eq!(fetched("tr64desc"), 2);
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_faults_with_a_status() {
    let sim = sim().await;
    let client = connect(&sim).await;

    sim.inject(Injection::fault("DeviceInfo1", "GetInfo", 867));
    let error = failure(&client, "fritz_overview", json!({})).await;
    assert_eq!(error["status"], "blocked", "{error}");
    assert_eq!(error["retry_after"], 3600, "{error}");

    sim.clear_injections();
    sim.inject(Injection::fault("DeviceInfo1", "GetInfo", 866));
    let error = failure(
        &client,
        "fritz_call_action",
        json!({"service": "DeviceInfo1", "action": "GetInfo"}),
    )
    .await;
    assert_eq!(error["status"], "confirmation_required", "{error}");
    assert!(error.get("retry_after").is_none(), "{error}");

    sim.clear_injections();
    sim.inject(Injection::fault("Hosts1", "GetSpecificHostEntry", 867));
    let error = failure(&client, "fritz_hosts", json!({"mac": "AA:BB:CC:00:00:03"})).await;
    assert_eq!(error["status"], "blocked", "{error}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn logs_to_a_file_without_secrets() {
    let sim = sim().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("fritz.log");
    let stderr = dir.path().join("stderr.log");
    let vars = [
        ("FRITZ_LOG", "trace"),
        ("FRITZ_LOG_FILE", file.to_str().unwrap()),
    ];
    let output = std::fs::File::create(&stderr).unwrap();
    let client = connect_stderr(&sim, &[], &vars, output.into()).await;

    // stdout still carries only the protocol.
    let hosts = success(&client, "fritz_hosts", json!({})).await;
    assert_eq!(hosts["total"], 50, "{hosts}");
    let settings = success(&client, "fritz_settings", json!({"modules": ["wlan"]})).await;
    assert!(settings.is_object(), "{settings}");
    client.cancel().await.unwrap();

    let log = std::fs::read_to_string(&file).unwrap();
    // The same lines on stderr, apart from the time.
    let events = |log: &str| -> Vec<String> {
        log.lines()
            .map(|line| line.split_once(' ').unwrap().1.to_owned())
            .collect()
    };
    let stderr = std::fs::read_to_string(&stderr).unwrap();
    assert_eq!(events(&log), events(&stderr));
    assert!(
        log.contains("X_AVM-DE_GetHostListPath\" status=200"),
        "{log}"
    );
    assert!(
        log.contains("/devicehostlist.lua?sid=*** status=200"),
        "{log}"
    );
    for secret in [
        fritz_sim::PASSWORD,
        "5e55104d0c0ffee5",
        "F1A2B3C4D5E6F708",
        "fixture-wlan-key",
        "fixture-guest-key",
        "Authorization",
        "cnonce",
        "response=",
    ] {
        assert!(!log.contains(secret), "{secret} in {log}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_the_mesh_without_the_host_list() {
    let sim = sim().await;
    let client = connect(&sim).await;
    sim.inject(Injection::fault("Hosts1", "X_AVM-DE_GetHostListPath", 606));
    sim.inject(Injection::fault("Hosts1", "GetHostNumberOfEntries", 606));
    let params = CallToolRequestParams::new("fritz_mesh")
        .with_arguments(json!({"tree": true}).as_object().unwrap().clone());
    let result = client.call_tool(params).await.unwrap();
    assert_ne!(result.is_error, Some(true));
    let tree: Value = serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
    assert_eq!(tree[0]["ip"], "192.0.2.34", "{tree}");
    assert_eq!(tree[0]["children"][1]["ip"], Value::Null, "{tree}");
    let note = &result.content[1].as_text().unwrap().text;
    assert!(note.starts_with("the device has no host list"), "{note}");
    // Without a mesh list, there is nothing to add the addresses to.
    sim.inject(Injection::fault("Hosts1", "X_AVM-DE_GetMeshListPath", 606));
    let mesh = success(&client, "fritz_mesh", json!({})).await;
    assert_eq!(mesh, Value::Null);
    client.cancel().await.unwrap();
}

/// The tools that change the device.
mod change {
    use std::collections::BTreeMap;

    use fritz_core::identity::Identity;

    use super::*;

    /// The identity of the device of the fixture.
    fn identity() -> String {
        Identity::of("uuid:00000000-0000-4000-8000-000000000001", "AABBCC000001").to_string()
    }

    struct Setup {
        sim: Sim,
        dir: tempfile::TempDir,
    }

    impl Setup {
        /// A simulator, and a configuration with the section `[write]`.
        async fn new(write: &str) -> Self {
            let setup = Self {
                sim: sim().await,
                dir: tempfile::tempdir().unwrap(),
            };
            let config = format!("[write]\n{write} = [\"{}\"]\n", identity());
            std::fs::write(setup.dir.path().join("config.toml"), config).unwrap();
            setup
        }

        /// Starts `fritz mcp` with the configuration, a state directory and
        /// the variables.
        async fn connect(&self, vars: &[(&str, &str)]) -> Client {
            self.connect_with(&[], vars).await
        }

        /// Like [`Self::connect`], with more arguments for `fritz mcp`.
        async fn connect_with(&self, extra: &[&str], vars: &[(&str, &str)]) -> Client {
            let config = self.dir.path().join("config.toml");
            let state = self.dir.path().join("state");
            let mut all = vec![
                ("FRITZ_CONFIG", config.to_str().unwrap()),
                ("FRITZ_STATE_DIR", state.to_str().unwrap()),
            ];
            all.extend_from_slice(vars);
            connect_env(&self.sim, extra, &all).await
        }

        fn enabled(&self) -> Option<String> {
            self.sim.state("WLANConfiguration1", "Enable")
        }

        fn audit(&self) -> String {
            std::fs::read_to_string(self.dir.path().join("state/audit.jsonl")).unwrap_or_default()
        }
    }

    fn enable(value: &str) -> Value {
        json!({
            "service": "WLANConfiguration1",
            "action": "SetEnable",
            "arguments": {"NewEnable": value},
        })
    }

    fn with_token(mut change: Value, token: &Value) -> Value {
        change["token"] = token.clone();
        change
    }

    const WRITE: (&str, &str) = ("FRITZ_ALLOW_WRITE", "1");

    #[tokio::test(flavor = "multi_thread")]
    async fn offers_the_tools_only_with_the_permit() {
        let setup = Setup::new("allow").await;
        let client = setup.connect(&[]).await;
        let names: Vec<_> = client
            .list_all_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert!(!names.iter().any(|n| n.contains("change")), "{names:?}");
        client.cancel().await.unwrap();

        let client = setup.connect(&[WRITE]).await;
        let info = client.peer_info().unwrap();
        let instructions = info.instructions.as_deref().unwrap();
        assert!(instructions.contains("fritz_plan_change"), "{instructions}");
        let tools = client.list_all_tools().await.unwrap();
        let plan = tools
            .iter()
            .find(|t| t.name == "fritz_plan_change")
            .unwrap();
        let annotations = plan.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(true));
        let apply = tools
            .iter()
            .find(|t| t.name == "fritz_apply_change")
            .unwrap();
        let annotations = apply.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(false));
        assert_eq!(annotations.destructive_hint, Some(true));
        client.cancel().await.unwrap();
    }

    /// `--write` allows changes like `FRITZ_ALLOW_WRITE=1`, and critical
    /// changes still need `FRITZ_ALLOW_CRITICAL=1`.
    #[tokio::test(flavor = "multi_thread")]
    async fn allows_changes_with_the_flag_write() {
        let setup = Setup::new("allow").await;
        let client = setup.connect_with(&["--write"], &[]).await;
        let plan = success(&client, "fritz_plan_change", enable("0")).await;
        let change = with_token(enable("0"), &plan["token"]);
        let outcome = success(&client, "fritz_apply_change", change).await;
        assert_eq!(outcome["verified"], true, "{outcome}");
        assert_eq!(setup.enabled().as_deref(), Some("0"));
        let reboot = json!({"service": "DeviceConfig1", "action": "Reboot"});
        let error = failure(&client, "fritz_plan_change", reboot).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains("FRITZ_ALLOW_CRITICAL=1"), "{message}");
        client.cancel().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plans_and_applies_changes() {
        let setup = Setup::new("allow").await;
        let client = setup.connect(&[WRITE]).await;
        let plan = success(&client, "fritz_plan_change", enable("0")).await;
        assert_eq!(plan["device"], identity());
        assert_eq!(plan["class"], "write");
        assert_eq!(
            plan["changes"],
            json!([{"argument": "NewEnable", "before": "1", "after": "0"}])
        );
        assert_eq!(setup.enabled().as_deref(), Some("1"));

        let change = with_token(enable("0"), &plan["token"]);
        let outcome = success(&client, "fritz_apply_change", change.clone()).await;
        assert_eq!(outcome["verified"], true, "{outcome}");
        assert_eq!(setup.enabled().as_deref(), Some("0"));

        let error = failure(&client, "fritz_apply_change", change).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains("the token is unknown, used"), "{message}");
        let audit = setup.audit();
        assert_eq!(audit.lines().count(), 4, "{audit}");
        assert!(
            audit.lines().all(|l| l.contains("\"source\":\"mcp\"")),
            "{audit}"
        );
        client.cancel().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refuses_changes_to_denied_devices() {
        let setup = Setup::new("deny").await;
        let client = setup.connect(&[WRITE]).await;
        let error = failure(&client, "fritz_plan_change", enable("0")).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains(&identity()), "{message}");
        let change = with_token(enable("0"), &json!("0123"));
        failure(&client, "fritz_apply_change", change).await;
        assert_eq!(setup.enabled().as_deref(), Some("1"));
        assert!(
            !setup
                .sim
                .requests()
                .iter()
                .any(|r| r.action.as_deref() == Some("SetEnable"))
        );
        client.cancel().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn needs_the_critical_permit_for_critical_changes() {
        let setup = Setup::new("allow").await;
        let client = setup.connect(&[WRITE]).await;
        let reboot = json!({"service": "DeviceConfig1", "action": "Reboot"});
        let error = failure(&client, "fritz_plan_change", reboot).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains("FRITZ_ALLOW_CRITICAL=1"), "{message}");
        client.cancel().await.unwrap();
    }

    const CRITICAL: (&str, &str) = ("FRITZ_ALLOW_CRITICAL", "1");
    const UPDATE: &str = "X_AVM-DE_DoUpdate";

    /// A simulator of a device that offers 8.51.
    async fn offering() -> Sim {
        let out: BTreeMap<String, String> = [
            ("NewUpgradeAvailable", "1"),
            ("NewX_AVM-DE_BuildType", "Release"),
            ("NewX_AVM-DE_UpdateState", "Stopped"),
            ("NewX_AVM-DE_Version", "8.51"),
        ]
        .into_iter()
        .map(|(n, v)| (n.to_owned(), v.to_owned()))
        .collect();
        let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap().with_answer(
            "UserInterface1",
            "GetInfo",
            None,
            fritz_sim::Answer::Ok(out),
        );
        Sim::start(fixture).await.unwrap()
    }

    fn updates(sim: &Sim) -> usize {
        let requests = sim.requests();
        let sent = requests
            .iter()
            .filter(|r| r.action.as_deref() == Some(UPDATE));
        sent.count()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plans_and_starts_a_firmware_update_once() {
        let setup = Setup {
            sim: offering().await,
            ..Setup::new("allow").await
        };
        setup
            .sim
            .inject(Injection::update("285.08.51", u32::MAX, 0));
        let client = setup.connect(&[WRITE, CRITICAL]).await;
        let info = client.peer_info().unwrap();
        let instructions = info.instructions.as_deref().unwrap();
        assert!(
            instructions.contains("fritz_apply_firmware_update"),
            "{instructions}"
        );
        let plan = success(&client, "fritz_plan_firmware_update", json!({})).await;
        assert_eq!(plan["device"], identity());
        assert_eq!(plan["installed"], "285.08.25", "{plan}");
        assert_eq!(plan["offered"], "8.51", "{plan}");
        assert_eq!(plan["preconditions"].as_array().unwrap().len(), 4, "{plan}");
        assert_eq!(updates(&setup.sim), 0);

        let wrong = json!({"token": plan["token"], "expect": "8.50"});
        let error = failure(&client, "fritz_apply_firmware_update", wrong).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains("8.50"), "{message}");
        assert_eq!(updates(&setup.sim), 0);

        let apply = json!({"token": plan["token"], "expect": "8.51"});
        let report = success(&client, "fritz_apply_firmware_update", apply.clone()).await;
        assert_eq!(report["outcome"], "accepted", "{report}");
        assert_eq!(report["update_state"], "Started", "{report}");
        // The device installs it now; the core tests show that the token
        // is spent too.
        let again = failure(&client, "fritz_apply_firmware_update", apply).await;
        let message = again["error"].as_str().unwrap();
        assert!(
            message.contains("installs an update or looks for one already"),
            "{message}"
        );
        assert_eq!(updates(&setup.sim), 1);
        let audit = setup.audit();
        assert!(audit.contains("\"update_progress\""), "{audit}");
        client.cancel().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn needs_the_critical_permit_and_an_offered_update() {
        let setup = Setup {
            sim: offering().await,
            ..Setup::new("allow").await
        };
        let client = setup.connect(&[WRITE]).await;
        let error = failure(&client, "fritz_plan_firmware_update", json!({})).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains("FRITZ_ALLOW_CRITICAL=1"), "{message}");
        // The permit is checked before the token.
        let apply = json!({"token": "0123", "expect": "8.51"});
        let error = failure(&client, "fritz_apply_firmware_update", apply).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains("FRITZ_ALLOW_CRITICAL=1"), "{message}");
        client.cancel().await.unwrap();
        assert_eq!(updates(&setup.sim), 0);

        let setup = Setup::new("allow").await;
        let client = setup.connect(&[WRITE, CRITICAL]).await;
        let error = failure(&client, "fritz_plan_firmware_update", json!({})).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains("no update"), "{message}");
        client.cancel().await.unwrap();
    }

    /// A simulator of a device with 8.55 that offers 5.39 for the handset 1.
    async fn handset_offered() -> Sim {
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../fritz-sim/fixtures/fritzbox-7690/8.55"
        );
        let sim = Sim::start(fritz_sim::Fixture::load(fixture).unwrap())
            .await
            .unwrap();
        sim.inject(Injection::HandsetUpdate {
            id: "1".to_owned(),
            version: "5.39".to_owned(),
            installing: u32::MAX,
            fail: false,
        });
        sim
    }

    fn handset_updates(sim: &Sim) -> usize {
        let requests = sim.requests();
        let sent = requests
            .iter()
            .filter(|r| r.action.as_deref() == Some("DectDoUpdate"));
        sent.count()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plans_and_starts_a_handset_update_once() {
        let setup = Setup {
            sim: handset_offered().await,
            ..Setup::new("allow").await
        };
        let client = setup.connect(&[WRITE, CRITICAL]).await;
        let info = client.peer_info().unwrap();
        let instructions = info.instructions.as_deref().unwrap();
        assert!(
            instructions.contains("fritz_apply_handset_update"),
            "{instructions}"
        );
        let plan = success(&client, "fritz_plan_handset_update", json!({"id": "1"})).await;
        assert_eq!(plan["device"], identity());
        assert_eq!(plan["offered"], "5.39", "{plan}");
        assert_eq!(plan["handset"]["model"], "FRITZ!Fon C5", "{plan}");
        assert_eq!(handset_updates(&setup.sim), 0);

        let apply = json!({"id": "1", "token": plan["token"]});
        let report = success(&client, "fritz_apply_handset_update", apply.clone()).await;
        assert_eq!(report["outcome"], "accepted", "{report}");
        // The token is spent.
        let again = failure(&client, "fritz_apply_handset_update", apply).await;
        let message = again["error"].as_str().unwrap();
        assert!(message.contains("token"), "{message}");
        assert_eq!(handset_updates(&setup.sim), 1);
        client.cancel().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn needs_the_critical_permit_and_a_known_handset() {
        let setup = Setup {
            sim: handset_offered().await,
            ..Setup::new("allow").await
        };
        let client = setup.connect(&[WRITE]).await;
        let error = failure(&client, "fritz_plan_handset_update", json!({"id": "1"})).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains("FRITZ_ALLOW_CRITICAL=1"), "{message}");
        let apply = json!({"id": "1", "token": "0123"});
        let error = failure(&client, "fritz_apply_handset_update", apply).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains("FRITZ_ALLOW_CRITICAL=1"), "{message}");
        client.cancel().await.unwrap();

        let client = setup.connect(&[WRITE, CRITICAL]).await;
        let error = failure(&client, "fritz_plan_handset_update", json!({"id": "7"})).await;
        let message = error["error"].as_str().unwrap();
        assert!(message.contains("no handset with the ID 7"), "{message}");
        client.cancel().await.unwrap();
        assert_eq!(handset_updates(&setup.sim), 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn keeps_the_descriptions_in_the_cache() {
    let sim = sim().await;
    let dir = tempfile::tempdir().unwrap();
    let vars = [
        ("FRITZ_NO_CACHE", "0"),
        ("FRITZ_CACHE_DIR", dir.path().to_str().unwrap()),
    ];
    let scpds = || {
        sim.requests()
            .iter()
            .filter(|r| r.method == "GET" && r.path != "/tr64desc.xml")
            .count()
    };

    let client = connect_env(&sim, &[], &vars).await;
    let first = success(&client, "fritz_overview", json!({})).await;
    let fetched = scpds();
    assert!(fetched > 0);
    // After an error, the descriptions come from memory.
    failure(
        &client,
        "fritz_call_action",
        json!({"service": "DeviceInfo1", "action": "SetProvisioningCode"}),
    )
    .await;
    success(&client, "fritz_overview", json!({})).await;
    assert_eq!(scpds(), fetched);
    client.cancel().await.unwrap();

    // The next server reads them from the cache directory.
    let client = connect_env(&sim, &[], &vars).await;
    assert_eq!(success(&client, "fritz_overview", json!({})).await, first);
    assert_eq!(scpds(), fetched);
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn diagnoses_hosts_and_the_device() {
    let sim = sim().await;
    let client = connect(&sim).await;
    let router = success(&client, "fritz_diagnose", json!({"host": "router"})).await;
    let checks = router["checks"].as_array().unwrap();
    assert_eq!(checks[0]["name"], "private address", "{router}");
    assert_eq!(checks[0]["status"], "pass", "{router}");
    assert_eq!(checks[2]["status"], "pass", "{router}");

    let unknown = json!({"host": "nobody", "ports": [22]});
    let unknown = success(&client, "fritz_diagnose", unknown).await;
    assert_eq!(unknown["checks"][0]["status"], "fail", "{unknown}");
    assert!(unknown.get("host").is_none(), "{unknown}");
    let ambiguous = success(&client, "fritz_diagnose", json!({"host": "device-14"})).await;
    assert_eq!(
        ambiguous["checks"][0]["detail"], "2 hosts match",
        "{ambiguous}"
    );

    for (arguments, message) in [
        (
            json!({"host": "nobody", "ports": [1, 2, 3, 4, 5, 6, 7, 8, 9]}),
            "at most 8",
        ),
        (
            json!({"host": "router", "ports": [80]}),
            "not for the device",
        ),
    ] {
        let error = failure(&client, "fritz_diagnose", arguments).await;
        let error = error["error"].as_str().unwrap();
        assert!(error.contains(message), "{error}");
    }
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_internet_access_and_the_access_profiles() {
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../fritz-sim/fixtures/fritzbox-7690/8.51"
    );
    let sim = Sim::start(fritz_sim::Fixture::load(fixture).unwrap())
        .await
        .unwrap();
    let client = connect(&sim).await;

    let host = success(
        &client,
        "fritz_hosts",
        json!({"mac": "AA:BB:CC:00:00:15", "access": true}),
    )
    .await;
    assert_eq!(host["name"], "device-16", "{host}");
    assert_eq!(host["access"]["internet"], "denied", "{host}");
    assert_eq!(host["access"]["blocked"], true, "{host}");
    assert_eq!(host["access"]["profile"]["id"], "filtprof7361", "{host}");
    assert_eq!(host["access"]["profile"]["name"], "name-2", "{host}");
    let host = success(&client, "fritz_hosts", json!({"mac": "AA:BB:CC:00:00:15"})).await;
    assert!(host.get("access").is_none(), "{host}");
    let error = failure(&client, "fritz_hosts", json!({"access": true})).await;
    assert_eq!(error["error"], "access needs mac or ip", "{error}");

    let profiles = success(&client, "fritz_profiles", json!({})).await;
    assert_eq!(profiles.as_array().unwrap().len(), 5, "{profiles}");
    assert_eq!(profiles[1]["id"], "filtprof1", "{profiles}");
    assert_eq!(profiles[1]["name"], "Standard", "{profiles}");
    assert_eq!(profiles[3]["kind"], "Personal", "{profiles}");

    sim.inject(Injection::fault(
        "X_AVM-DE_HostFilter1",
        "GetFilterProfiles",
        606,
    ));
    let error = failure(&client, "fritz_profiles", json!({})).await;
    let error = error["error"].as_str().unwrap();
    assert!(error.contains("no access profiles"), "{error}");
    client.cancel().await.unwrap();
}
