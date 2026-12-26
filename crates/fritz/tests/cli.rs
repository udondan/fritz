//! End-to-end tests of the `fritz` binary.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use fritz_sim::Injection;

const DESCRIPTION: &str = include_str!("../../fritz-core/tests/data/tr64desc.xml");
const DEVICE_INFO: &str = include_str!("../../fritz-core/tests/data/deviceinfoSCPD.xml");
const HOSTS: &str = include_str!("../../fritz-core/tests/data/hostsSCPD.xml");
const ONTEL: &str = include_str!("../../fritz-core/tests/data/ontelSCPD.xml");

const FINGERPRINT: &str = "00112233445566778899AABBCCDDEEFF00112233445566778899AABBCCDDEEFF";

/// `fritz` without the `FRITZ_*` variables of the caller. The keychain is
/// off, the configuration file does not exist, and the cache is `cache`.
fn fritz_command(cache: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fritz"));
    for (name, _) in std::env::vars().filter(|(n, _)| n.starts_with("FRITZ_")) {
        command.env_remove(name);
    }
    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("missing/config.toml");
    command
        .env("FRITZ_NO_KEYCHAIN", "1")
        .env("FRITZ_CONFIG", missing)
        .env("FRITZ_CACHE_DIR", cache);
    command
}

/// Runs `fritz` with the given arguments, environment and input, see
/// [`fritz_command`]. `env` can set `FRITZ_CONFIG` and `FRITZ_CACHE_DIR`.
fn fritz_input(args: &[&str], env: &[(&str, &str)], input: &str) -> Output {
    let cache = tempfile::tempdir().unwrap();
    let mut child = fritz_command(cache.path())
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run fritz");
    // fritz may exit without reading the input.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().expect("run fritz")
}

fn fritz_with(args: &[&str], env: &[(&str, &str)]) -> Output {
    fritz_input(args, env, "")
}

fn fritz(args: &[&str]) -> Output {
    fritz_with(args, &[])
}

async fn fritz_async(args: Vec<String>, env: Vec<(&'static str, &'static str)>) -> Output {
    let env = env.into_iter().map(|(n, v)| (n.to_owned(), v.to_owned()));
    fritz_blocking(args, env.collect(), "").await
}

/// Runs `fritz` off the runtime, so a device on the runtime can answer.
async fn fritz_blocking(args: Vec<String>, env: Vec<(String, String)>, input: &str) -> Output {
    let input = input.to_owned();
    tokio::task::spawn_blocking(move || {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let env: Vec<(&str, &str)> = env.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        fritz_input(&args, &env, &input)
    })
    .await
    .unwrap()
}

/// How the fake device answers action calls.
#[derive(Clone)]
enum Control {
    /// It has no control endpoints, so every call fails with 404.
    Missing,
    /// It asks for an authentication scheme the client does not support.
    Unauthorized,
    /// It deletes the given directory and fails the call.
    Remove(PathBuf),
}

/// A device that serves its descriptions and answers calls as given.
async fn device(control: Control) -> String {
    let mut app = Router::new()
        .route("/tr64desc.xml", get(|| async { DESCRIPTION }))
        .route("/deviceinfoSCPD.xml", get(|| async { DEVICE_INFO }))
        .route("/hostsSCPD.xml", get(|| async { HOSTS }))
        .route("/x_contactSCPD.xml", get(|| async { ONTEL }));
    match control {
        Control::Missing => {}
        Control::Unauthorized => {
            app = app.route(
                "/upnp/control/{service}",
                post(|| async { StatusCode::UNAUTHORIZED }),
            );
        }
        Control::Remove(dir) => {
            app = app.route(
                "/upnp/control/{service}",
                post(move || async move {
                    let _ = std::fs::remove_dir_all(&dir);
                    StatusCode::NOT_FOUND
                }),
            );
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// A URL where nothing listens.
fn unreachable_url(scheme: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("{scheme}://{}", listener.local_addr().unwrap());
    drop(listener);
    url
}

fn capture_args(url: &str, out: &Path) -> Vec<String> {
    ["capture", "--host", url, "--user", "agent", "--out"]
        .into_iter()
        .map(str::to_owned)
        .chain([out.display().to_string()])
        .collect()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf-8 output")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf-8 output")
}

#[test]
fn prints_version() {
    let output = fritz(&["--version"]);
    assert!(output.status.success());
    assert_eq!(
        stdout(&output).trim(),
        format!("fritz {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn prints_the_build() {
    let output = fritz(&["version", "--output", "json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let build: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(build["version"], env!("CARGO_PKG_VERSION"));
    assert!(build.get("features").is_none());
    assert!(build["target"].as_str().is_some_and(|t| !t.is_empty()));
    assert!(build.get("latest").is_none());
    let text = stdout(&fritz(&["version", "--output", "text"]));
    assert!(
        text.starts_with(&format!("Version  {}\n", env!("CARGO_PKG_VERSION"))),
        "{text}"
    );
    let yaml = stdout(&fritz(&["version", "--output", "yaml"]));
    assert!(
        yaml.starts_with(&format!("version: \"{}\"\n", env!("CARGO_PKG_VERSION"))),
        "{yaml}"
    );
}

/// Runs `fritz version --check` against a fake GitHub API that lists a
/// release with the given tag.
async fn check_version(tag: &str) -> Output {
    let releases = serde_json::json!([{
        "tag_name": tag,
        "html_url": format!("https://github.com/udondan/fritz/releases/tag/{tag}"),
        "body": "## Notes\n\n* a fix",
        "prerelease": false,
        "draft": false,
    }])
    .to_string();
    let app = Router::new().route("/releases", get(move || async move { releases }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/releases", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let args = strings(&["version", "--check", "--output", "json"]);
    fritz_blocking(args, vec![("FRITZ_RELEASES_URL".into(), url)], "").await
}

#[tokio::test(flavor = "multi_thread")]
async fn checks_for_a_newer_version() {
    let output = check_version("fritz-v999.0.0").await;
    assert_eq!(output.status.code(), Some(10), "{}", stderr(&output));
    let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(report["latest"]["version"], "999.0.0");
    assert_eq!(report["latest"]["newer"], true);
    assert_eq!(
        report["latest"]["notes"],
        serde_json::json!(["## Notes", "* a fix"])
    );

    let current = format!("fritz-v{}", env!("CARGO_PKG_VERSION"));
    let output = check_version(&current).await;
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(report["latest"]["newer"], false);

    let output = check_version("tr064-v999.0.0").await;
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("no release of fritz"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn checks_only_over_https() {
    let output = fritz_with(
        &["version", "--check"],
        &[("FRITZ_RELEASES_URL", "http://example.com/releases")],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("must be an https URL"),
        "{}",
        stderr(&output)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn plans_a_capture() {
    let url = device(Control::Missing).await;
    let output = fritz_async(
        vec!["capture".into(), "--plan".into(), "--host".into(), url],
        vec![],
    )
    .await;
    assert!(output.status.success(), "{}", stderr(&output));
    let stdout = stdout(&output);
    assert!(
        stdout.contains("iterate      GetGenericHostEntry (NewIndex)"),
        "{stdout}"
    );
    assert!(stdout.contains("4 services: 5 to call"), "{stdout}");
}

#[test]
fn reports_an_unreachable_device() {
    let url = unreachable_url("http");
    let output = fritz(&["capture", "--plan", "--host", &url]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains(&format!("cannot read the descriptions of {url}")),
        "{}",
        stderr(&output)
    );
    assert!(
        stderr(&output)
            .ends_with("hint: run `fritz discover` to find the device on the local network\n"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn discovers_nothing_with_an_invalid_host() {
    // Fails before anything is sent.
    let output = fritz(&["discover", "--host", "http://192.168.178.1/path"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("is not a valid host: the address has a path"),
        "{}",
        stderr(&output)
    );
    assert!(!stderr(&output).contains("hint:"), "{}", stderr(&output));
}

#[test]
fn pins_the_certificate_for_https() {
    let url = unreachable_url("https");
    let output = fritz(&[
        "capture",
        "--plan",
        "--host",
        &url,
        "--fingerprint",
        FINGERPRINT,
    ]);
    assert!(
        stderr(&output).contains("cannot read the descriptions"),
        "{}",
        stderr(&output)
    );
    let output = fritz(&["capture", "--plan", "--host", &url]);
    assert!(
        stderr(&output).contains("run `fritz tls trust`"),
        "{}",
        stderr(&output)
    );

    // A capture over https needs no warning.
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("raw");
    let mut args = capture_args(&url, &out);
    args.extend(["--fingerprint".to_owned(), FINGERPRINT.to_owned()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = fritz_with(&args, &[("FRITZ_PASSWORD", "secret")]);
    let stderr = stderr(&output);
    assert!(stderr.contains("cannot read the descriptions"), "{stderr}");
    assert!(!stderr.contains("warning"), "{stderr}");
    assert!(!out.exists());
}

#[test]
fn needs_a_directory_and_a_password_to_capture() {
    let output = fritz(&["capture"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("--out"), "{}", stderr(&output));

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("raw");
    let args = ["capture", "--host", "http://127.0.0.1:9", "--out"];
    let output = fritz(&[&args[..], &[out.to_str().unwrap()]].concat());
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("no password for 127.0.0.1"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn needs_the_password_in_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("raw");
    let args = capture_args("http://127.0.0.1:9", &out);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = fritz(&args);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains(
            "no password for agent@127.0.0.1, run `fritz auth login` or set FRITZ_PASSWORD"
        ),
        "{}",
        stderr(&output)
    );
    assert!(!out.exists());
}

#[test]
fn refuses_to_write_into_a_git_repository() {
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("raw-capture");
    let args = capture_args("http://127.0.0.1:9", &out);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = fritz_with(&args, &[("FRITZ_PASSWORD", "secret")]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("inside the git repository"),
        "{}",
        stderr(&output)
    );
    assert!(!out.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn captures_into_a_new_directory() {
    let url = device(Control::Missing).await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("raw");
    let output = fritz_async(capture_args(&url, &out), vec![("FRITZ_PASSWORD", "secret")]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!(
            "6 calls: 0 ok, 0 faults, 6 failed, saved to {}\n",
            out.display()
        )
    );
    let stderr = stderr(&output);
    assert!(
        stderr.contains("warning: the answers travel unencrypted"),
        "{stderr}"
    );
    assert!(stderr.contains("DeviceInfo1 GetInfo: failed"), "{stderr}");
    assert!(
        out.join("responses/Hosts1/GetGenericHostEntry@0.json")
            .exists()
    );

    // The directory exists now.
    let output = fritz_async(capture_args(&url, &out), vec![("FRITZ_PASSWORD", "secret")]).await;
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cannot create"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn saves_what_it_has_when_it_stops() {
    let url = device(Control::Unauthorized).await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("raw");
    let output = fritz_async(capture_args(&url, &out), vec![("FRITZ_PASSWORD", "secret")]).await;
    assert!(!output.status.success());
    assert!(
        stdout(&output).starts_with("0 calls"),
        "{}",
        stdout(&output)
    );
    assert!(
        stderr(&output).contains("the capture stopped early"),
        "{}",
        stderr(&output)
    );
    assert!(out.join("tr64desc.xml").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_when_it_cannot_write() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("raw");
    let url = device(Control::Remove(out.clone())).await;
    let output = fritz_async(capture_args(&url, &out), vec![("FRITZ_PASSWORD", "secret")]).await;
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("cannot write the capture to"),
        "{}",
        stderr(&output)
    );
}

/// A configuration file in a temporary directory.
struct Config {
    _dir: tempfile::TempDir,
    path: String,
}

impl Config {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fritz/config.toml").display().to_string();
        Self { _dir: dir, path }
    }

    fn env(&self) -> Vec<(String, String)> {
        vec![("FRITZ_CONFIG".to_owned(), self.path.clone())]
    }

    fn run(&self, args: &[&str]) -> Output {
        fritz_with(args, &[("FRITZ_CONFIG", &self.path)])
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap()
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().copied().map(str::to_owned).collect()
}

#[test]
fn creates_and_shows_profiles() {
    let config = Config::new();
    let output = config.run(&[
        "config",
        "init",
        "--host",
        "http://127.0.0.1:49000",
        "--user",
        "agent",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!("saved the profile default to {}\n", config.path)
    );
    let output = config.run(&[
        "--profile",
        "lab",
        "config",
        "init",
        "--host",
        "lab.example",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        config.text(),
        "default_profile = \"default\"\n\n\
         [profile.default]\nhost = \"http://127.0.0.1:49000\"\nusername = \"agent\"\n\n\
         [profile.lab]\nhost = \"lab.example\"\n"
    );

    let output = fritz_with(
        &["config", "show"],
        &[("FRITZ_CONFIG", &config.path), ("FRITZ_PASSWORD", "secret")],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!(
            "config       {}\n\
             profile      default\n\
             address      http://127.0.0.1:49000/\n\
             user         agent\n\
             certificate  none, the connection is not encrypted\n\
             password     from the environment variable FRITZ_PASSWORD\n",
            config.path
        )
    );

    let output = config.run(&["--profile", "lab", "config", "show"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let stdout = stdout(&output);
    assert!(
        stdout.contains("address      https://lab.example:49443/\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("user         none, for devices with only a password\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("password     no password for lab.example,"),
        "{stdout}"
    );

    let output = config.run(&["config", "list", "--output", "text"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "DEFAULT  PROFILE  HOST                    USER   TRUSTED\n\
         *        default  http://127.0.0.1:49000  agent  no\n\
         \x20        lab      lab.example             -      no\n"
    );

    // Without a host, the profile names the default one.
    let output = config.run(&["--profile", "bare", "config", "init"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        config
            .text()
            .contains("[profile.bare]\nhost = \"fritz.box\"\n"),
        "{}",
        config.text()
    );

    for command in [
        &["config", "show"][..],
        &["hosts", "--mac", "AA:BB:CC:00:00:03"],
    ] {
        let args = [&["--profile", "missing"][..], command].concat();
        let output = config.run(&args);
        assert!(!output.status.success());
        assert!(
            stderr(&output).contains("there is no profile named missing"),
            "{}",
            stderr(&output)
        );
    }
}

#[test]
fn lists_the_profiles() {
    let output = fritz(&["config", "list", "--output", "text"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let stdout = stdout(&output);
    assert!(stdout.starts_with("no profiles in "), "{stdout}");
    assert!(stdout.ends_with(", run `fritz config init`\n"), "{stdout}");
    let output = fritz(&["config", "list", "--output", "json"]);
    assert_eq!(success(&output), "[]\n");
    // Text in a pipe, set once in the environment.
    let output = fritz_with(&["config", "list"], &[("FRITZ_OUTPUT", "text")]);
    assert!(success(&output).starts_with("no profiles in "));
    // The flag wins over the environment.
    let output = fritz_with(
        &["config", "list", "-o", "json"],
        &[("FRITZ_OUTPUT", "text")],
    );
    assert_eq!(success(&output), "[]\n");

    let config = Config::new();
    let output = config.run(&["config", "init", "--host", "192.168.178.1"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let output = config.run(&["config", "list", "--output", "json"]);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value,
        serde_json::json!([{"name": "default", "default": true, "host": "192.168.178.1",
                            "username": null, "fingerprint": null}])
    );
}

#[test]
fn shows_the_defaults_without_a_file() {
    let output = fritz(&["config", "show"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let stdout = stdout(&output);
    assert!(stdout.contains("profile      none\n"), "{stdout}");
    assert!(
        stdout.contains("address      https://fritz.box:49443/\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("certificate  not trusted, run `fritz tls trust`\n"),
        "{stdout}"
    );
}

#[test]
fn reports_an_invalid_configuration() {
    let config = Config::new();
    std::fs::create_dir_all(Path::new(&config.path).parent().unwrap()).unwrap();
    std::fs::write(&config.path, "unknown = 1\n").unwrap();
    let output = config.run(&["config", "show"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("is not a valid configuration"),
        "{}",
        stderr(&output)
    );
    // With YAML, as YAML.
    let output = config.run(&["--output", "yaml", "overview"]);
    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_saphyr::from_str(&stderr(&output)).unwrap();
    let message = error["error"].as_str().unwrap();
    assert!(
        message.contains("is not a valid configuration"),
        "{message}"
    );
}

const SHELLS: [&str; 5] = ["bash", "elvish", "fish", "powershell", "zsh"];

/// The completions of the words for the shell, as the shell gets them.
fn complete(shell: &str, words: &[&str], env: &[(&str, &str)]) -> String {
    let index = words.len().to_string();
    let mut args = vec!["--", "fritz"];
    args.extend(words);
    let mut env = env.to_vec();
    env.extend([
        ("COMPLETE", shell),
        ("_CLAP_IFS", "\n"),
        ("_CLAP_COMPLETE_INDEX", &index),
    ]);
    success(&fritz_with(&args, &env))
}

#[test]
fn prints_completion_scripts() {
    for shell in SHELLS {
        let script = success(&fritz(&["completion", shell]));
        assert!(script.contains("COMPLETE"), "{shell}: {script}");
        assert!(script.contains("fritz"), "{shell}: {script}");
        // The script asks `fritz` for the commands.
        let commands = complete(shell, &[""], &[]);
        for command in ["overview", "hosts", "tr064", "completion"] {
            assert!(commands.contains(command), "{shell}: {commands}");
        }
    }
    let zsh = success(&fritz(&["completion", "zsh"]));
    assert!(zsh.starts_with("#compdef fritz\n"), "{zsh}");
    // The shell by its path, and from `$SHELL`.
    assert_eq!(success(&fritz(&["completion", "/bin/zsh"])), zsh);
    // The name of a login shell, with a dash.
    assert_eq!(success(&fritz(&["completion", "-zsh"])), zsh);
    let fish = success(&fritz_with(&["completion"], &[("SHELL", "/usr/bin/fish")]));
    assert!(fish.starts_with("complete "), "{fish}");
    let output = fritz(&["completion", "/bin/sh"]);
    assert!(!output.status.success());
    let output = fritz(&["completion", "--help"]);
    assert!(success(&output).contains(r#"'eval "$(fritz completion zsh)"'"#));
}

#[test]
fn completes_the_profiles() {
    let config = Config::new();
    let output = config.run(&["config", "init", "--host", "192.0.2.1"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let env = [("FRITZ_CONFIG", config.path.as_str())];
    let output = config.run(&["--profile", "office", "config", "init", "--host", "office"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let profiles = complete("fish", &["--profile", ""], &env);
    assert_eq!(profiles, "default\t192.0.2.1\noffice\toffice\n");
    let profiles = complete("bash", &["hosts", "--profile", "of"], &env);
    assert_eq!(profiles, "office");
    let zsh = complete("zsh", &["--profile", ""], &env);
    assert!(zsh.contains("default:192.0.2.1"), "{zsh}");

    // `--config` wins over the environment.
    let other = Config::new();
    let output = other.run(&["--profile", "lab", "config", "init"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let words = ["--config", other.path.as_str(), "--profile", ""];
    assert_eq!(complete("bash", &words, &env), "lab");
    let words = [format!("--config={}", other.path)];
    let words = [words[0].as_str(), "--profile", ""];
    assert_eq!(complete("bash", &words, &env), "lab");

    // Nothing for a missing or invalid file, and no error.
    assert_eq!(complete("bash", &["--profile", ""], &[]), "");
    std::fs::write(&config.path, "unknown = 1\n").unwrap();
    assert_eq!(complete("bash", &["--profile", ""], &env), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn trusts_the_certificate_on_first_use() {
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../fritz-sim/fixtures/fritzbox-7690/8.25"
    );
    let options = fritz_sim::Options {
        https: true,
        ..fritz_sim::Options::default()
    };
    let sim = fritz_sim::Sim::start_with(fritz_sim::Fixture::load(fixture).unwrap(), options)
        .await
        .unwrap();
    let host = sim.url().as_str().to_owned();
    let found = sim.fingerprint().unwrap().to_string();
    let config = Config::new();
    let run = |args: &[&str], input: &'static str| {
        let mut all = strings(&["--host", &host]);
        all.extend(strings(args));
        fritz_blocking(all, config.env(), input)
    };

    let output = run(&["tls", "fingerprint"], "").await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), format!("{found}\n"));

    let output = run(&["tls", "trust"], "n\n").await;
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(
        error.contains(&format!("presents the certificate\n  {found}\n")),
        "{error}"
    );
    assert!(error.contains("the certificate was not trusted"), "{error}");
    assert!(!Path::new(&config.path).exists());

    let output = run(&["tls", "trust"], "y\n").await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!("the profile default trusts the certificate {found} of {host}\n")
    );
    assert!(config.text().contains(&found), "{}", config.text());

    let output = run(&["tls", "trust"], "").await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!("the certificate of {host} is already trusted\n")
    );

    // The profile pins the certificate for later commands.
    let output = fritz_blocking(strings(&["capture", "--plan"]), config.env(), "").await;
    assert!(output.status.success(), "{}", stderr(&output));
    let output = fritz_blocking(strings(&["config", "show"]), config.env(), "").await;
    assert!(
        stdout(&output).contains(&format!("certificate  {found}\n")),
        "{}",
        stdout(&output)
    );

    let output = run(&["tls", "trust", "--fingerprint", FINGERPRINT], "").await;
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains(&format!("{host} presents the certificate {found}, not ")),
        "{}",
        stderr(&output)
    );
    let output = run(&["tls", "trust", "--fingerprint", &found], "").await;
    assert!(output.status.success(), "{}", stderr(&output));

    // Another certificate was trusted before.
    let other = format!("{}00", "00:".repeat(31));
    let text = config.text().replace(&found, &other);
    std::fs::write(&config.path, text).unwrap();
    let output = fritz_blocking(strings(&["tls", "trust"]), config.env(), "yes\n").await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stderr(&output).contains(&format!("warning: the certificate of {host} changed")),
        "{}",
        stderr(&output)
    );
    assert!(config.text().contains(&found), "{}", config.text());

    let output = fritz_blocking(strings(&["tls", "forget"]), config.env(), "").await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "the profile default no longer trusts a certificate\n"
    );
    let output = fritz_blocking(strings(&["tls", "forget"]), config.env(), "").await;
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("the profile default trusts no certificate"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn has_no_certificate_without_https() {
    let output = fritz(&["--host", "http://127.0.0.1:9", "tls", "fingerprint"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("http://127.0.0.1:9/ is not https, so it has no certificate"),
        "{}",
        stderr(&output)
    );
    let url = unreachable_url("https");
    let output = fritz(&["--host", &url, "tls", "trust"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("cannot get the certificate of"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn reports_where_the_password_comes_from() {
    let args = ["--host", "192.168.178.1", "--user", "agent", "auth"];
    let output = fritz_with(
        &[&args[..], &["status"]].concat(),
        &[("FRITZ_PASSWORD", "secret")],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "the password of agent@192.168.178.1 comes from the environment variable FRITZ_PASSWORD\n"
    );

    let output = fritz(&[&args[..], &["status"]].concat());
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("no password for agent@192.168.178.1"),
        "{}",
        stderr(&output)
    );

    for command in ["login", "logout"] {
        let output = fritz_input(&[&args[..], &[command]].concat(), &[], "secret\n");
        assert!(!output.status.success());
        assert!(
            stderr(&output).contains("the keychain is disabled by FRITZ_NO_KEYCHAIN"),
            "{}",
            stderr(&output)
        );
    }
}

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fritz-sim/fixtures/fritzbox-7690/8.25"
);

/// The session ID of the simulator.
const SESSION: &str = "5e55104d0c0ffee5";

/// Runs `fritz tr064` against `sim` as its user, with the given password,
/// and prints text.
async fn tr64(sim: &fritz_sim::Sim, args: &[&str], password: Option<&str>) -> Output {
    let mut all = vec!["-o", "text", "tr064"];
    all.extend(args);
    run(sim, &all, password).await
}

/// Runs `fritz` against `sim` as its user, with the given password.
async fn run(sim: &fritz_sim::Sim, args: &[&str], password: Option<&str>) -> Output {
    let mut all = strings(&["--host", sim.url().as_str(), "--user", fritz_sim::USERNAME]);
    all.extend(strings(args));
    let env = password
        .map(|p| ("FRITZ_PASSWORD".to_owned(), p.to_owned()))
        .into_iter()
        .collect();
    fritz_blocking(all, env, "").await
}

/// The output of a successful run.
fn success(output: &Output) -> String {
    assert!(output.status.success(), "{}", stderr(output));
    stdout(output)
}

/// The error of a failed run.
fn failure(output: &Output) -> String {
    assert!(!output.status.success(), "{}", stdout(output));
    stderr(output)
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_and_describes_actions_without_login() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();

    let services = success(&tr64(&sim, &["services"], None).await);
    assert!(services.starts_with("DeviceInfo:1"), "{services}");
    assert!(
        services.contains("\nWLANConfiguration:3   ")
            && services.contains("  WLANConfiguration3\n"),
        "{services}"
    );

    let actions = success(&tr64(&sim, &["actions", "DeviceConfig:1"], None).await);
    for line in [
        "critical  Reboot\n",
        "secret    X_AVM-DE_GetConfigFile\n",
        "read      X_AVM-DE_GetUserAgreement\n",
    ] {
        assert!(actions.contains(line), "{line} in {actions}");
    }

    let describe = success(&tr64(&sim, &["describe", "WANIPConnection1", "GetInfo"], None).await);
    assert!(describe.starts_with("GetInfo (read)\n"), "{describe}");
    assert!(describe.contains("  out  NewUptime "), "{describe}");
    assert!(describe.contains("ui4 (0..4294967295)\n"), "{describe}");
    let describe =
        success(&tr64(&sim, &["describe", "Hosts1", "X_AVM-DE_HostDoUpdate"], None).await);
    assert!(
        describe.starts_with("X_AVM-DE_HostDoUpdate (critical: the name says update)\n"),
        "{describe}"
    );
    assert!(describe.contains("  in   NewMACAddress"), "{describe}");
    let describe = success(
        &tr64(
            &sim,
            &["describe", "Hosts1", "X_AVM-DE_GetHostListPath"],
            None,
        )
        .await,
    );
    assert!(describe.contains("string\n"), "{describe}");

    let error = failure(&tr64(&sim, &["describe", "Hosts1", "Nothing"], None).await);
    assert!(error.contains("has no action Nothing"), "{error}");
    let error = failure(&tr64(&sim, &["actions", "Nothing1"], None).await);
    assert!(
        error.contains("cannot read the service Nothing1"),
        "{error}"
    );
    assert!(sim.requests().iter().all(|r| r.action.is_none()));
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_only_actions_that_read() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let info = success(&tr64(&sim, &["call", "DeviceInfo1", "GetInfo"], password).await);
    assert!(
        info.contains("NewModelName         FRITZ!Box 7690\n"),
        "{info}"
    );
    let path = success(
        &tr64(
            &sim,
            &["call", "Hosts1", "X_AVM-DE_GetHostListPath"],
            password,
        )
        .await,
    );
    assert_eq!(
        path,
        "NewX_AVM-DE_HostListPath  /devicehostlist.lua?sid=***\n"
    );
    let entry = tr64(
        &sim,
        &["call", "Hosts1", "GetGenericHostEntry", "NewIndex=0"],
        password,
    );
    assert!(success(&entry.await).contains("NewActive"));

    // Refused before the password is needed and before anything is sent.
    for (args, message) in [
        (
            &["call", "DeviceConfig1", "Reboot"][..],
            "Reboot is critical: changes DeviceConfig; only actions that read are called",
        ),
        (
            &["call", "WLANConfiguration1", "GetSecurityKeys"],
            "GetSecurityKeys is secret: the name points to a secret",
        ),
        (
            &[
                "call",
                "Hosts1",
                "X_AVM-DE_SetFriendlyName",
                "NewX_AVM-DE_FriendlyName=x",
            ],
            "X_AVM-DE_SetFriendlyName is write; only actions that read are called",
        ),
        (
            &["call", "Hosts1", "GetGenericHostEntry"],
            "GetGenericHostEntry needs the input NewIndex",
        ),
        (
            &[
                "call",
                "Hosts1",
                "GetGenericHostEntry",
                "NewIndex=0",
                "Other=1",
            ],
            "GetGenericHostEntry has no input Other",
        ),
        (
            &["call", "Hosts1", "GetGenericHostEntry", "NewIndex"],
            "NewIndex is not NAME=VALUE",
        ),
    ] {
        let error = failure(&tr64(&sim, args, None).await);
        assert!(error.contains(message), "{message} in {error}");
    }
    let called: Vec<String> = sim
        .requests()
        .into_iter()
        .filter(|r| r.authorized)
        .filter_map(|r| r.action)
        .collect();
    assert_eq!(
        called,
        ["GetInfo", "X_AVM-DE_GetHostListPath", "GetGenericHostEntry"]
    );

    let error = failure(&tr64(&sim, &["call", "DeviceInfo1", "GetInfo"], Some("wrong")).await);
    assert!(error.contains("GetInfo failed"), "{error}");
    let error = failure(&tr64(&sim, &["call", "DeviceInfo1", "GetInfo"], None).await);
    assert!(error.contains("no password for"), "{error}");
}

/// Runs `fritz tr064` against `sim` and parses its output as JSON.
async fn tr64_json(sim: &fritz_sim::Sim, args: &[&str]) -> serde_json::Value {
    let mut all = vec!["tr064"];
    all.extend(args);
    let output = run(sim, &all, Some(fritz_sim::PASSWORD)).await;
    serde_json::from_str(&success(&output)).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_tr064_as_json_or_yaml() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();

    // Without a terminal, the output is JSON.
    let services = tr64_json(&sim, &["services"]).await;
    assert_eq!(services["DeviceInfo1"], "DeviceInfo:1");
    assert_eq!(services["WLANConfiguration3"], "WLANConfiguration:3");

    let actions = tr64_json(&sim, &["actions", "DeviceConfig:1"]).await;
    assert_eq!(actions["Reboot"], "critical");
    assert_eq!(actions["X_AVM-DE_GetUserAgreement"], "read");

    let describe = tr64_json(&sim, &["describe", "Hosts1", "GetGenericHostEntry"]).await;
    assert_eq!(describe["action"], "GetGenericHostEntry");
    assert_eq!(describe["class"], "read");
    assert_eq!(describe["in"]["NewIndex"], "ui2");
    assert!(describe["out"]["NewActive"].is_string(), "{describe}");

    let info = tr64_json(&sim, &["call", "DeviceInfo1", "GetInfo"]).await;
    assert_eq!(info["NewModelName"], "FRITZ!Box 7690");
    let path = tr64_json(&sim, &["call", "Hosts1", "X_AVM-DE_GetHostListPath"]).await;
    assert_eq!(
        path,
        serde_json::json!({"NewX_AVM-DE_HostListPath": "/devicehostlist.lua?sid=***"})
    );

    let yaml = success(
        &run(
            &sim,
            &["-o", "yaml", "tr064", "call", "DeviceInfo1", "GetInfo"],
            Some(fritz_sim::PASSWORD),
        )
        .await,
    );
    assert!(yaml.contains("NewModelName: FRITZ!Box 7690\n"), "{yaml}");
}

#[test]
fn reports_an_unreachable_device_for_tr64() {
    let url = unreachable_url("http");
    // `tr64` is the old name of `tr064`.
    let output = fritz(&["--host", &url, "tr64", "services"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("cannot read the device description"),
        "{}",
        stderr(&output)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_the_state_as_json() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let json =
        |output: &Output| -> serde_json::Value { serde_json::from_str(&success(output)).unwrap() };

    // JSON is the default when the output is not a terminal.
    let overview = json(&run(&sim, &["overview"], password).await);
    assert_eq!(overview["model"], "FRITZ!Box 7690");
    assert_eq!(overview["internet"]["status"], "Connected");
    let internet = json(&run(&sim, &["--output", "json", "internet"], password).await);
    assert_eq!(internet["provider"], "provider-1");
    assert_eq!(internet["dsl"]["downstream_noise_margin"], 7.0);
    let wlan = json(&run(&sim, &["wlan"], password).await);
    assert_eq!(wlan.as_array().unwrap().len(), 3);
    let ports = json(&run(&sim, &["ports"], password).await);
    assert_eq!(ports["upnp"], true);
    let telephony = json(&run(&sim, &["telephony"], password).await);
    assert_eq!(telephony["handsets"][0]["model"], "FRITZ!Fon C5");
    let capabilities = json(&run(&sim, &["capabilities"], password).await);
    assert_eq!(capabilities["services"], 37);

    let output = run(&sim, &["hosts"], password).await;
    let hosts = json(&output);
    assert_eq!(hosts["hosts"].as_array().unwrap().len(), 50);
    assert_eq!(hosts["hosts"][1]["speed"], 866);
    assert_eq!(stderr(&output), "");
    let active = json(&run(&sim, &["hosts", "--active"], password).await);
    let active = active["hosts"].as_array().unwrap();
    assert!(!active.is_empty() && active.len() < 50, "{active:?}");
    assert!(active.iter().all(|h| h["active"] == true));
    let output = run(&sim, &["mesh"], password).await;
    assert_eq!(stderr(&output), "");
    let mesh = json(&output);
    assert_eq!(mesh["nodes"][0]["name"], "device-50");
    assert_eq!(mesh["links"].as_array().unwrap().len(), 3);
    // The device itself has its address from the LAN settings, the
    // repeater has no host entry.
    assert_eq!(mesh["nodes"][0]["ip"], "192.0.2.34");
    assert!(mesh["nodes"][0].get("active").is_none());
    assert_eq!(mesh["nodes"][1]["ip"], serde_json::Value::Null);
    assert_eq!(mesh["nodes"][2]["ip"], "192.0.2.2");
    assert_eq!(mesh["nodes"][2]["active"], true);
    let tree = json(&run(&sim, &["mesh", "--tree"], password).await);
    assert_eq!(tree[0]["name"], "device-50");
    assert_eq!(tree[0]["ip"], "192.0.2.34");
    assert_eq!(tree[0]["children"][0]["children"][0]["ip"], "192.0.2.30");
    assert_eq!(tree[0]["children"][0]["name"], "device-51");
    assert_eq!(tree[0]["children"][0]["children"][0]["name"], "device-47");
    assert_eq!(tree[0]["children"][1]["uplinks"][0]["kind"], "WLAN");
    let output = run(&sim, &["smarthome"], password).await;
    let devices = json(&output);
    assert_eq!(devices.as_array().unwrap().len(), 4);
    assert_eq!(devices[0]["units"][0]["power"], 23.45);
    assert_eq!(devices[1]["units"][0]["target"], 21.0);
    let history = json(&run(&sim, &["smarthome", "device-1", "--history"], password).await);
    assert_eq!(history["name"], "device-1");
    assert_eq!(history["series"].as_array().unwrap().len(), 5);
    assert_eq!(history["series"][0]["newest"], 1_767_225_600);
    assert_eq!(
        history["series"][0]["values"],
        serde_json::json!([23.45, 23.0, null, 0.0])
    );
    let args = ["smarthome", "device-4", "--history", "--range", "hours"];
    let history = json(&run(&sim, &args, password).await);
    assert_eq!(history["series"][1]["kind"], "humidity");
    let args = ["--output", "text", "smarthome", "device-2", "--history"];
    let output = success(&run(&sim, &args, password).await);
    assert!(
        output.starts_with("device-2 (09995 0000002)\nSERIES "),
        "{output}"
    );
    assert!(output.contains("20.5 °C"), "{output}");
    let output = run(&sim, &["smarthome", "nothing", "--history"], password).await;
    assert!(
        failure(&output).contains("no Smart Home device has the name or AIN \"nothing\""),
        "{}",
        failure(&output)
    );
    // The history needs a device, and a device the history.
    for args in [&["smarthome", "device-1"][..], &["smarthome", "--history"]] {
        assert!(!run(&sim, args, password).await.status.success());
    }
    // The session ID stays in memory, and the session is closed again.
    assert!(!stdout(&output).contains(SESSION) && !stderr(&output).contains(SESSION));
    let logouts = sim
        .requests()
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/login_sid.lua")
        .count();
    assert_eq!(logouts, 14, "a login and a logout per command");

    // Without the host list, the hosts are read one by one.
    sim.inject(Injection::fault("Hosts1", "X_AVM-DE_GetHostListPath", 606));
    let output = run(&sim, &["hosts"], password).await;
    assert_eq!(json(&output)["hosts"].as_array().unwrap().len(), 50);
    assert!(stderr(&output).contains("the device reported 161 hosts, read 50"));
}

#[tokio::test(flavor = "multi_thread")]
async fn adds_the_addressing_to_the_hosts() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let output = run(
        &sim,
        &["--output", "json", "hosts"],
        Some(fritz_sim::PASSWORD),
    )
    .await;
    let json: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
    let hosts = &json["hosts"];
    // The addressing comes from the LAN devices of the web interface.
    let host = |mac: &str| {
        hosts
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["mac"] == mac)
            .unwrap()
            .clone()
    };
    for (mac, source, permanent) in [
        (
            "AA:BB:CC:00:00:02",
            serde_json::json!("DHCP"),
            serde_json::json!(true),
        ),
        (
            "AA:BB:CC:00:00:03",
            serde_json::json!("DHCP"),
            serde_json::json!(false),
        ),
        (
            "AA:BB:CC:00:00:0E",
            serde_json::json!("Static"),
            serde_json::json!(false),
        ),
        // Not among the LAN devices.
        (
            "AA:BB:CC:00:00:2E",
            serde_json::json!(null),
            serde_json::json!(null),
        ),
    ] {
        let host = host(mac);
        assert_eq!(host["address_source"], source, "{host}");
        assert_eq!(host["permanent_address"], permanent, "{host}");
    }
    // The device forgets when hosts were connected after a while.
    for (mac, last_seen) in [
        (
            "AA:BB:CC:00:00:03",
            serde_json::json!("2026-11-26T18:05:42Z"),
        ),
        (
            "AA:BB:CC:00:00:0E",
            serde_json::json!("2026-11-23T18:05:42Z"),
        ),
        ("AA:BB:CC:00:00:19", serde_json::json!(null)),
        ("AA:BB:CC:00:00:2E", serde_json::json!(null)),
    ] {
        let host = host(mac);
        assert_eq!(host["last_seen"], last_seen, "{host}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn looks_up_one_host() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let json =
        |output: &Output| -> serde_json::Value { serde_json::from_str(&success(output)).unwrap() };

    // An exact name is found, not the names that contain it.
    let host = json(&run(&sim, &["hosts", "DEVICE-1"], password).await);
    assert_eq!(host["mac"], "AA:BB:CC:00:00:02", "{host}");
    assert_eq!(host["address_source"], "DHCP", "{host}");
    assert_eq!(host["permanent_address"], true, "{host}");
    assert_eq!(host["last_seen"], "2026-11-25T18:05:42Z", "{host}");
    // Without an exact name, the names that contain it.
    let host = json(&run(&sim, &["hosts", "ice-47"], password).await);
    assert_eq!(host["name"], "device-47", "{host}");
    assert_eq!(host["attached_to"]["node"], "device-51", "{host}");
    let hosts = json(&run(&sim, &["hosts", "device-11"], password).await);
    assert_eq!(hosts["hosts"].as_array().unwrap().len(), 2, "{hosts}");
    let hosts = json(&run(&sim, &["hosts", "--active", "device-1"], password).await);
    assert!(hosts["hosts"].as_array().unwrap().len() > 1, "{hosts}");

    let output = run(
        &sim,
        &["--output", "text", "hosts", "--mac", "aa-bb-cc-00-00-03"],
        password,
    )
    .await;
    let text = success(&output);
    assert!(text.starts_with("Name               device-2\n"), "{text}");
    assert!(text.contains("Permanent address  no\n"), "{text}");
    assert!(
        text.contains("Attached to        device-50, WLAN 5 GHz ↓ 866.7 Mbit/s"),
        "{text}"
    );
    let host = json(&run(&sim, &["hosts", "--ip", "192.0.2.30"], password).await);
    assert_eq!(host["name"], "device-47", "{host}");

    let hosts = json(&run(&sim, &["hosts", "--search", "aa:bb:cc:00:00:3"], password).await);
    assert_eq!(hosts["hosts"].as_array().unwrap().len(), 4, "{hosts}");

    for (args, message) in [
        (
            &["hosts", "--mac", "AA:BB:CC:00:00:FF"][..],
            "no host has the MAC address AA:BB:CC:00:00:FF",
        ),
        (
            &["hosts", "--active", "--ip", "192.0.2.1"],
            "no active host has the IP address 192.0.2.1",
        ),
        (&["hosts", "printer"], "no host is named \"printer\""),
    ] {
        let output = run(&sim, args, password).await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(stderr(&output).contains(message), "{}", stderr(&output));
    }

    // Invalid addresses are refused before anything is sent.
    let before = sim.requests().len();
    for args in [
        &["hosts", "--mac", "phone"][..],
        &["hosts", "--ip", "2001:db8::1"],
        &["hosts", "--ip", "192.0.2.1", "--mac", "AA:BB:CC:00:00:03"],
    ] {
        let error = failure(&run(&sim, args, password).await);
        assert!(error.contains("error:"), "{error}");
    }
    assert_eq!(sim.requests().len(), before);

    sim.inject(Injection::fault("Hosts1", "X_AVM-DE_GetMeshListPath", 868));
    for args in [
        &["hosts", "--mac", "AA:BB:CC:00:00:03"][..],
        &["hosts", "device-2"],
    ] {
        let error = failure(&run(&sim, args, password).await);
        assert!(error.contains("cannot read the host"), "{error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_the_settings() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let output = run(&sim, &["settings"], password).await;
    let settings: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
    assert_eq!(settings["modules"]["ipv6"]["mtu_override"], "1492");
    assert_eq!(stderr(&output), "");
    let output = run(
        &sim,
        &["--output", "text", "settings", "wlan", "none"],
        password,
    )
    .await;
    let text = stdout(&output);
    assert!(text.contains("wlan.pskvalue        ***\n"), "{text}");
    assert!(
        text.contains("none                 unavailable: "),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_the_personal_lists() {
    let log = fritz_sim::Answer::Ok(
        [(
            "NewDeviceLog".to_owned(),
            "20.11.26 18:05:42 DSL is ready.".to_owned(),
        )]
        .into(),
    );
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap().with_answer(
        "DeviceInfo1",
        "GetDeviceLog",
        None,
        log,
    );
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let output = run(&sim, &["calls", "--limit", "2"], password).await;
    let calls: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
    assert_eq!(calls[0]["kind"], "missed", "{calls}");
    assert_eq!(calls.as_array().unwrap().len(), 2);
    let output = run(&sim, &["--output", "text", "calls"], password).await;
    assert!(stdout(&output).contains("2026-11-19 20:01  incoming"));

    let output = run(&sim, &["phonebook", "phone-4"], password).await;
    let books: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
    assert_eq!(books[0]["contacts"][0]["name"], "name-6", "{books}");
    assert_eq!(books[0]["contacts"].as_array().unwrap().len(), 1);
    let output = run(&sim, &["--output", "text", "phonebook"], password).await;
    assert!(stdout(&output).contains("name-5     name-8  phone-5  intern"));

    let output = run(&sim, &["--output", "text", "log"], password).await;
    assert_eq!(
        success(&output),
        "TIME                 MESSAGE\n2026-11-20 18:05:42  DSL is ready.\n"
    );
    let output = run(&sim, &["log", "--limit", "1"], password).await;
    let log: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
    assert_eq!(log[0]["message"], "DSL is ready.", "{log}");
}

/// The messages or kinds in the JSON output of `args`.
async fn listed(sim: &fritz_sim::Sim, args: &[&str], field: &str) -> Vec<String> {
    let output = run(sim, args, Some(fritz_sim::PASSWORD)).await;
    let list: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
    list.as_array()
        .unwrap()
        .iter()
        .map(|item| item[field].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn filters_the_calls_and_the_log() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let kinds = |args: &'static [&'static str]| listed(&sim, args, "kind");
    assert_eq!(
        kinds(&["calls", "--kind", "active,rejected"]).await,
        ["rejected", "active incoming", "active outgoing"]
    );
    assert_eq!(
        kinds(&["calls", "--kind", "missed", "--kind", "incoming"]).await,
        ["missed", "incoming"]
    );
    // The device says it is 2026-11-20 12:25.
    assert_eq!(
        kinds(&["calls", "--days", "7"]).await,
        ["missed", "outgoing", "incoming", "rejected"]
    );
    assert_eq!(
        kinds(&["calls", "--search", "NAME-6", "--limit", "1"]).await,
        ["outgoing"]
    );
    assert_eq!(
        kinds(&["calls", "--kind", "all", "--days", "100"])
            .await
            .len(),
        6
    );
    let error = failure(&run(&sim, &["calls", "--kind", "lost"], None).await);
    assert!(error.contains("unknown kind of call"), "{error}");

    let messages = |args: &'static [&'static str]| listed(&sim, args, "message");
    assert_eq!(
        messages(&["log", "--category", "internet", "--search", "interrupted"]).await,
        ["Internet connection was interrupted."]
    );
    assert_eq!(
        messages(&["log", "--category", "wlan", "--since", "24h"]).await,
        ["WLAN device name-9 has logged on (5 GHz)."]
    );
    assert_eq!(
        messages(&["log", "--category", "system", "--since", "2026-11-13"]).await,
        Vec::<String>::new()
    );
    let output = run(
        &sim,
        &["-o", "text", "log", "--category", "usb"],
        Some(fritz_sim::PASSWORD),
    )
    .await;
    assert_eq!(
        success(&output),
        "TIME                 CATEGORY  MESSAGE\n\
         2026-11-01 18:30:00  usb       USB storage device name-10 connected.\n"
    );
    // The plain log of the fixture has no time.
    assert_eq!(
        messages(&["log", "--since", "1w"]).await,
        Vec::<String>::new()
    );
    let error = failure(&run(&sim, &["log", "--since", "soon"], None).await);
    assert!(error.contains("is neither a duration"), "{error}");

    // The repeater has no event log in its web interface.
    let fixture = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let args = ["log", "--category", "wlan"];
    let error = failure(&run(&sim, &args, Some(fritz_sim::PASSWORD)).await);
    assert!(
        error.contains("cannot filter by category: the device shows no event log with categories"),
        "{error}"
    );
}

/// Watches the call monitor of the simulator: with the names of the
/// phonebooks, without repeated events after connecting again, as text and
/// JSON lines.
#[tokio::test(flavor = "multi_thread")]
async fn watches_calls() {
    let sim = fritz_sim::Sim::start(fritz_sim::Fixture::load(FIXTURE).unwrap())
        .await
        .unwrap();
    let ring = "23.11.26 18:02:11;RING;0;030987;030123;SIP0;".to_owned();
    let disconnect = "23.11.26 18:04:40;DISCONNECT;0;145;".to_owned();
    let sessions = vec![
        vec![ring.clone(), "odd".to_owned()],
        vec![ring, disconnect.clone()],
        vec![disconnect.clone()],
        vec![disconnect],
    ];
    let monitor = fritz_sim::CallMonitor::start(sessions).await.unwrap();
    let port = monitor.port().to_string();
    let watch = ["calls", "--watch", "--monitor-port", &port, "--count"];
    let mut args = vec!["--output", "text"];
    args.extend(watch);
    args.push("2");
    let output = run(&sim, &args, Some(fritz_sim::PASSWORD)).await;
    assert_eq!(
        success(&output),
        "2026-11-23 18:02:11  ring        line 0  from 030987  to 030123  SIP0\n\
         2026-11-23 18:04:40  disconnect  line 0  2m 25s\n"
    );
    assert_eq!(
        stderr(&output),
        "note: the call monitor closed the connection\nnote: connecting again in 1s\n"
    );

    let mut args = watch.to_vec();
    args.push("1");
    let output = run(&sim, &[args.as_slice(), &["--no-lookup"]].concat(), None).await;
    let event: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
    assert_eq!(event["kind"], "disconnect", "{event}");
    assert_eq!(event["seconds"], 145, "{event}");
    assert_eq!(stderr(&output), "");

    let output = run(&sim, &args, None).await;
    assert!(stdout(&output).ends_with("}\n"));
    assert!(
        stderr(&output).starts_with("warning: names are not shown: "),
        "{}",
        stderr(&output)
    );
    drop(monitor);
    let output = run(&sim, &args, None).await;
    assert!(failure(&output).contains("dial #96*5*"));
    let output = run(&sim, &["calls", "--count", "1"], None).await;
    assert!(failure(&output).contains("--watch"));
    let output = run(&sim, &["calls", "--watch", "--kind", "missed"], None).await;
    assert!(failure(&output).contains("cannot be used with"));
}

/// Every command with JSON output prints the same value as YAML.
#[tokio::test(flavor = "multi_thread")]
async fn prints_the_same_values_as_yaml() {
    let log = fritz_sim::Answer::Ok(
        [(
            "NewDeviceLog".to_owned(),
            "20.11.26 18:05:42 DSL is ready.".to_owned(),
        )]
        .into(),
    );
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap().with_answer(
        "DeviceInfo1",
        "GetDeviceLog",
        None,
        log,
    );
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let commands: [&[&str]; 17] = [
        &["overview"],
        &["internet"],
        &["internet", "--dsl"],
        &["wlan"],
        &["ports"],
        &["telephony"],
        &["capabilities"],
        &["hosts"],
        &["hosts", "--active"],
        &["mesh"],
        &["mesh", "--tree"],
        &["smarthome"],
        &["settings"],
        &["calls"],
        &["phonebook"],
        &["log"],
        &["config", "list"],
    ];
    for command in commands {
        let mut args = vec!["--output", "json"];
        args.extend(command);
        let json: serde_json::Value =
            serde_json::from_str(&success(&run(&sim, &args, password).await)).unwrap();
        args[1] = "yaml";
        let yaml = success(&run(&sim, &args, password).await);
        let value: serde_json::Value =
            serde_saphyr::from_str(&yaml).unwrap_or_else(|e| panic!("{command:?}: {e}"));
        assert_eq!(value, json, "{command:?}");
    }
    // Set in the environment.
    let output = fritz_with(&["config", "list"], &[("FRITZ_OUTPUT", "yaml")]);
    assert_eq!(success(&output), "[]\n");
}

/// Errors in YAML are YAML on stderr, with the fields of errors in JSON.
#[tokio::test(flavor = "multi_thread")]
async fn reports_errors_as_yaml() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    sim.inject(Injection::fault("UserInterface1", "GetInfo", 867));
    let output = run(&sim, &["-o", "yaml", "overview"], Some(fritz_sim::PASSWORD)).await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    let error: serde_json::Value = serde_saphyr::from_str(&stderr(&output)).unwrap();
    assert_eq!(error["status"], "blocked", "{error}");
    assert_eq!(error["retry_after"], 3600);
    let message = error["error"].as_str().unwrap();
    assert!(message.contains("(UPnP error 867)"), "{message}");

    let url = unreachable_url("http");
    let args = ["-o", "yaml", "overview", "--host", &url];
    let output = fritz_with(&args, &[("FRITZ_PASSWORD", "secret")]);
    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_saphyr::from_str(&stderr(&output)).unwrap();
    let message = error["error"].as_str().unwrap();
    assert!(
        message.contains("cannot read the device description"),
        "{message}"
    );
    assert!(error.get("status").is_none(), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_the_clients_of_each_wireless_network() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let json: serde_json::Value =
        serde_json::from_str(&success(&run(&sim, &["wlan", "--clients"], password).await)).unwrap();
    assert_eq!(json[1]["client_count"], 11, "{json}");
    assert_eq!(json[1]["guest"], false, "{json}");
    assert_eq!(json[1]["clients"][0]["name"], "device-14", "{json}");
    assert_eq!(json[1]["clients"][0]["signal"], 91, "{json}");
    assert_eq!(json[1]["clients"][0]["rate"], 2401, "{json}");
    assert_eq!(json[2]["guest"], true, "{json}");
    assert_eq!(json[2]["clients"], serde_json::json!([]), "{json}");

    let text = success(&run(&sim, &["--output", "text", "wlan", "--clients"], password).await);
    assert!(
        text.starts_with("WLANConfiguration1  wlan-1  2.4 GHz  ch 6  be  Up  4 clients\n"),
        "{text}"
    );
    assert!(text.contains("\n  NAME "), "{text}");
    assert!(
        text.contains("  device-14  192.0.2.15  AA:BB:CC:00:00:10  91 %"),
        "{text}"
    );
    assert!(
        text.ends_with("\nWLANConfiguration3  wlan-2  guest  ch 6  Disabled  0 clients\n"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_the_details_of_each_wireless_network() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let json: serde_json::Value =
        serde_json::from_str(&success(&run(&sim, &["wlan", "--details"], password).await)).unwrap();
    let details = &json[0]["details"];
    assert_eq!(details["security"]["encryption"], "WPA2, AES", "{json}");
    assert_eq!(details["security"]["hidden"], false, "{json}");
    assert_eq!(details["radio"]["auto_channel"], false, "{json}");
    assert_eq!(details["wps"]["status"], "err_common", "{json}");
    assert_eq!(details["statistics"]["packets_sent"], 0, "{json}");
    assert_eq!(details["hints"], serde_json::json!([]), "{json}");
    assert!(json[0].get("clients").is_none(), "{json}");

    let text = success(&run(&sim, &["--output", "text", "wlan", "2"], password).await);
    assert_eq!(
        text,
        "WLANConfiguration2  wlan-1  5 GHz  ch 48  be  Up  11 clients\n\
         \x20 Security  WPA2, AES\n\
         \x20 Channel   48, fixed\n\
         \x20 BSSID     AA:BB:CC:00:00:3A\n\
         \x20 Packets   0 sent, 0 received\n"
    );

    let output = run(&sim, &["wlan", "nothing"], password).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("no wireless network is named \"nothing\""),
        "{}",
        stderr(&output)
    );
}

/// The simulator with fake passphrases for the first and the guest network.
async fn passphrase_sim() -> fritz_sim::Sim {
    let keys = |passphrase: &str| {
        fritz_sim::Answer::Ok(
            [
                ("NewKeyPassphrase", passphrase),
                ("NewPreSharedKey", "fake-qr-pre-shared-key"),
            ]
            .into_iter()
            .map(|(n, v)| (n.to_owned(), v.to_owned()))
            .collect(),
        )
    };
    let fixture = fritz_sim::Fixture::load(FIXTURE)
        .unwrap()
        .with_answer(
            "WLANConfiguration1",
            "GetSecurityKeys",
            None,
            keys("fake-qr-passphrase"),
        )
        .with_answer(
            "WLANConfiguration3",
            "GetSecurityKeys",
            None,
            keys("fake-qr-guest-passphrase"),
        );
    fritz_sim::Sim::start(fixture).await.unwrap()
}

/// How often the simulator was asked for the passphrase.
fn passphrase_calls(sim: &fritz_sim::Sim) -> usize {
    sim.requests()
        .into_iter()
        .filter(|r| r.action.as_deref() == Some("GetSecurityKeys"))
        .count()
}

/// Decodes the QR code of a PNG file.
fn decode_png(path: &Path) -> String {
    let file = std::io::Cursor::new(std::fs::read(path).unwrap());
    let mut decoder = png::Decoder::new(file).read_info().unwrap();
    let mut pixels = vec![0; decoder.output_buffer_size().unwrap()];
    let info = decoder.next_frame(&mut pixels).unwrap();
    let (width, height) = (info.width as usize, info.height as usize);
    let mut image =
        rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| pixels[y * width + x]);
    let grids = image.detect_grids();
    assert_eq!(grids.len(), 1);
    grids[0].decode().unwrap().1
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_a_qr_code_to_join_a_wireless_network() {
    let sim = passphrase_sim().await;
    let password = Some(fritz_sim::PASSWORD);
    let dir = tempfile::tempdir().unwrap();

    // Without a terminal and a file, nothing is asked.
    for args in [
        &["wlan", "qr", "1"][..],
        &["wlan", "qr", "guest", "--format", "png"][..],
    ] {
        let error = failure(&run(&sim, args, password).await);
        assert!(error.contains("--out <file>"), "{error}");
    }
    let png = dir.path().join("code.png");
    let png = png.to_str().unwrap();
    let args = ["wlan", "qr", "1", "--out", png, "--show-password"];
    let error = failure(&run(&sim, &args, password).await);
    assert!(
        error.contains("--show-password needs a terminal"),
        "{error}"
    );
    assert_eq!(sim.requests().len(), 0);

    // No default: without a network, the networks are listed, also without
    // a terminal, and no passphrase is read.
    for args in [&["wlan", "qr"][..], &["wlan", "qr", "--out", png][..]] {
        let error = failure(&run(&sim, args, password).await);
        assert_eq!(error, QR_NETWORKS, "{args:?}");
    }
    assert_eq!(passphrase_calls(&sim), 0);
    assert!(!Path::new(png).exists());

    // The guest network by `guest`; it is off.
    let output = run(&sim, &["wlan", "qr", "GUEST", "--out", png], password).await;
    let text = success(&output);
    assert_eq!(
        text,
        format!(
            "saved the code of wlan-2 to {png}\n\
             Service   WLANConfiguration3\n\
             SSID      wlan-2\n\
             Security  WPA\n\
             Hidden    no\n\
             Guest     yes\n"
        )
    );
    assert!(stderr(&output).contains("WLANConfiguration3 is switched off"));
    assert_eq!(
        decode_png(Path::new(png)),
        "WIFI:T:WPA;S:wlan-2;P:fake-qr-guest-passphrase;;"
    );
    assert_eq!(passphrase_calls(&sim), 1);

    // A network by its SSID, as SVG and as text.
    let svg = dir.path().join("code.svg");
    let svg = svg.to_str().unwrap();
    let text = success(&run(&sim, &["wlan", "qr", "wlan-1", "--out", svg], password).await);
    assert!(text.contains("Service   WLANConfiguration1\n"), "{text}");
    let image = std::fs::read_to_string(svg).unwrap();
    assert!(image.starts_with("<?xml"), "{image}");
    assert!(image.contains("<path fill=\"#000\" d=\"M"), "{image}");
    let plain = dir.path().join("code");
    let plain = plain.to_str().unwrap();
    let args = ["wlan", "qr", "1", "--out", plain, "--format", "text"];
    success(&run(&sim, &args, password).await);
    assert!(std::fs::read_to_string(plain).unwrap().contains('█'));
    assert_eq!(passphrase_calls(&sim), 3);

    // The passphrase is never logged, and the other keys never shown.
    let args = ["wlan", "qr", "1", "--out", png];
    let log = logged(&sim, &args, fritz_sim::PASSWORD, "trace").await;
    assert!(log.contains("GetSecurityKeys"), "{log}");
    assert!(!log.contains("fake-qr"), "{log}");

    // Errors, with the networks to choose from.
    let output = run(&sim, &["wlan", "qr", "nothing", "--out", png], password).await;
    let error = failure(&output);
    let (list, error) = error.split_at(error.find("Error: ").unwrap());
    assert_eq!(list, QR_NETWORKS.split("Error: ").next().unwrap());
    assert_eq!(
        error,
        "Error: no wireless network is named \"nothing\", like: fritz wlan qr 1 or \
         fritz wlan qr guest\n"
    );
    sim.inject(Injection::fault(
        "WLANConfiguration1",
        "GetSecurityKeys",
        606,
    ));
    let error = failure(&run(&sim, &["wlan", "qr", "1", "--out", png], password).await);
    assert!(!error.contains("fake-qr"), "{error}");
    let missing = dir.path().join("missing/code.png");
    let missing = missing.to_str().unwrap();
    let args = ["wlan", "qr", "guest", "--out", missing];
    let error = failure(&run(&sim, &args, password).await);
    assert!(error.contains("cannot write"), "{error}");
}

/// What `fritz wlan qr` prints without a network.
const QR_NETWORKS: &str = "\
NUMBER  SERVICE             SSID    BAND     GUEST  STATUS
1       WLANConfiguration1  wlan-1  2.4 GHz         on
2       WLANConfiguration2  wlan-1  5 GHz           on
3       WLANConfiguration3  wlan-2           guest  off
Error: name the network of the code, like: fritz wlan qr 1 or fritz wlan qr guest
";

#[tokio::test(flavor = "multi_thread")]
async fn needs_a_guest_network_for_guest() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap().with_answer(
        "WLANConfiguration3",
        "X_AVM-DE_GetWLANExtInfo",
        None,
        fritz_sim::Answer::Ok(std::collections::BTreeMap::from([(
            "NewX_AVM-DE_APType".to_owned(),
            "normal".to_owned(),
        )])),
    );
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("code.png");
    let args = ["wlan", "qr", "guest", "--out", png.to_str().unwrap()];
    let error = failure(&run(&sim, &args, Some(fritz_sim::PASSWORD)).await);
    assert!(error.contains("WLANConfiguration3"), "{error}");
    assert!(
        error.ends_with("Error: the device has no guest network, like: fritz wlan qr 1\n"),
        "{error}"
    );
    assert_eq!(passphrase_calls(&sim), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_the_interfaces() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let json = success(&run(&sim, &["--output", "json", "interfaces"], password).await);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        json["lan"][0]["bytes_sent"], 1_137_729_983_971_u64,
        "{json}"
    );
    assert_eq!(json["ports"][0]["name"], "LAN 1", "{json}");
    assert_eq!(json["wlan"].as_array().unwrap().len(), 3, "{json}");
    assert!(json.get("ports_unavailable").is_none(), "{json}");

    let text = success(&run(&sim, &["--output", "text", "interfaces"], password).await);
    assert!(text.starts_with("INTERFACE "), "{text}");
    assert!(
        text.contains("LANEthernetInterfaceConfig1  ") && text.contains("\nPORT "),
        "{text}"
    );

    sim.inject(Injection::counter(
        "LANEthernetInterfaceConfig1",
        "Stats.BytesSent",
        1000,
        None,
    ));
    let watch = |output: &str, count: &str| {
        let args = [
            "--output",
            output,
            "interfaces",
            "--watch",
            "--interval",
            "1",
            "--count",
            count,
        ];
        strings(&args)
    };
    let args = watch("json", "2");
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let lines = success(&run(&sim, &args, password).await);
    let samples: Vec<serde_json::Value> = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(samples.len(), 2, "{lines}");
    for sample in &samples {
        let lan = &sample["interfaces"][0];
        assert_eq!(lan["service"], "LANEthernetInterfaceConfig1", "{sample}");
        assert_eq!(lan["changes"]["bytes_sent"], 1000, "{sample}");
        assert!(lan["bytes_sent_per_second"].as_f64().unwrap() > 0.0);
    }
    let args = watch("text", "2");
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let text = success(&run(&sim, &args, password).await);
    assert!(text.starts_with("INTERFACE "), "{text}");
    assert!(text.contains("\n\nINTERFACE "), "{text}");
    assert!(text.contains("bit/s"), "{text}");

    let error = failure(&run(&sim, &["interfaces", "--watch"], Some("wrong")).await);
    assert!(error.contains("cannot read the interfaces"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_the_dsl_line() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let json = success(&run(&sim, &["--output", "json", "internet", "--dsl"], password).await);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["access_type"], "DSL", "{json}");
    assert_eq!(json["line"]["profile"], "35b", "{json}");
    assert_eq!(json["line"]["downstream_noise_margin"], 7.0, "{json}");
    assert_eq!(json["errors_total"]["crc"], 203, "{json}");
    assert_eq!(json["errors_since_sync"], serde_json::Value::Null, "{json}");
    assert_eq!(json["diagnosis"]["state"], "NONE", "{json}");
    assert_eq!(json["link"]["link_type"], "PPPoE", "{json}");
    assert!(json.get("note").is_none(), "{json}");

    let text = success(&run(&sim, &["--output", "text", "internet", "--dsl"], password).await);
    assert!(text.starts_with("Status        Up\n"), "{text}");
    assert!(text.contains("Standard      VDSL, profile 35b\n"), "{text}");
    assert!(text.contains("Diagnosis     none\n"), "{text}");
    assert!(
        text.contains("\nERRORS                    TOTAL\n"),
        "{text}"
    );
    assert!(text.contains("\nCRC                       203\n"), "{text}");

    let dsl = "WANDSLInterfaceConfig1";
    sim.inject(Injection::counter(dsl, "Stats.Total.CRCErrors", 1, None));
    let watch = |output: &str| {
        let args = [
            "--output",
            output,
            "internet",
            "--dsl",
            "--watch",
            "--interval",
            "1",
            "--count",
            "2",
        ];
        strings(&args)
    };
    let args = watch("json");
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let lines = success(&run(&sim, &args, password).await);
    let samples: Vec<serde_json::Value> = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(samples.len(), 2, "{lines}");
    for sample in &samples {
        // X_AVM-DE_GetDSLInfo and GetStatisticsTotal both read it.
        assert_eq!(sample["changes"]["crc"], 2, "{sample}");
        assert_eq!(sample["changes"]["fec"], 0, "{sample}");
        assert_eq!(sample["status"], "Up", "{sample}");
    }
    let args = watch("text");
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let text = success(&run(&sim, &args, password).await);
    assert!(
        text.starts_with("Status   Up\nChanges  CRC +2 in "),
        "{text}"
    );
    assert!(text.contains("\n\nStatus   Up\n"), "{text}");
    assert!(text.contains("Hint     CRC errors rose by 2 in "), "{text}");

    let error = failure(&run(&sim, &["internet", "--dsl"], Some("wrong")).await);
    assert!(error.contains("cannot read the DSL line"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn says_when_the_connection_is_not_dsl() {
    let cable =
        fritz_sim::Answer::Ok([("NewWANAccessType".to_owned(), "Ethernet".to_owned())].into());
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap().with_answer(
        "WANCommonInterfaceConfig1",
        "GetCommonLinkProperties",
        None,
        cable,
    );
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let watch = [
        "--output", "text", "internet", "--dsl", "--watch", "--count", "1",
    ];
    let text = success(&run(&sim, &watch, password).await);
    assert_eq!(
        text,
        "DSL  not available: the connection is not DSL but Ethernet\n"
    );
    let json = success(&run(&sim, &["--output", "json", "internet", "--dsl"], password).await);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["access_type"], "Ethernet", "{json}");
    assert_eq!(
        json["note"], "the connection is not DSL but Ethernet",
        "{json}"
    );
    assert!(json.get("line").is_none(), "{json}");
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_hosts_without_lan_devices() {
    // The repeater has no LAN devices in its web interface: the hosts are
    // read, only without their addressing.
    let fixture = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let output = run(
        &sim,
        &["--output", "json", "hosts"],
        Some(fritz_sim::PASSWORD),
    )
    .await;
    let json: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
    let hosts = json["hosts"].as_array().unwrap();
    assert!(!hosts.is_empty(), "{json}");
    assert!(
        hosts.iter().all(|h| h["permanent_address"].is_null()),
        "{json}"
    );
    assert!(
        sim.requests()
            .iter()
            .any(|r| r.path == "/api/v0/generic/landevice"),
        "{:?}",
        sim.requests()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_interfaces_without_ports() {
    // The repeater has no LAN ports in its web interface.
    let fixture = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let json = success(&run(&sim, &["--output", "json", "interfaces"], password).await);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let unavailable = json["ports_unavailable"].as_str().unwrap();
    assert!(
        unavailable.starts_with("cannot read the LAN ports"),
        "{unavailable}"
    );
    let text = success(&run(&sim, &["--output", "text", "interfaces"], password).await);
    assert!(text.contains("\nLAN ports  unavailable: "), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_the_state_as_text() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let text =
        async |command: &str| success(&run(&sim, &["--output", "text", command], password).await);

    let overview = text("overview").await;
    assert!(
        overview.starts_with("Model       FRITZ!Box 7690\n"),
        "{overview}"
    );
    assert!(overview.contains("Uptime      8d 19h 13m\n"), "{overview}");
    assert!(
        overview.contains("Internet    Connected over DSL (link Up), 2001:db8::1, for 9h 36m\n"),
        "{overview}"
    );
    let internet = text("internet").await;
    assert!(
        internet.contains("DSL rate       ↓ 274.8 Mbit/s  ↑ 45.9 Mbit/s\n"),
        "{internet}"
    );
    let wlan = text("wlan").await;
    assert!(
        wlan.starts_with("SERVICE             SSID    TYPE   BAND     CHANNEL"),
        "{wlan}"
    );
    assert!(
        wlan.contains(
            "WLANConfiguration1  wlan-1         2.4 GHz  6        be        Up        4\n"
        ),
        "{wlan}"
    );
    assert!(
        wlan.contains("WLANConfiguration3  wlan-2  guest           6"),
        "{wlan}"
    );
    let hosts = text("hosts").await;
    assert!(hosts.starts_with("NAME "), "{hosts}");
    assert!(hosts.contains("device-1 "), "{hosts}");
    let mesh = text("mesh").await;
    assert!(mesh.starts_with("NODE "), "{mesh}");
    assert!(mesh.contains("\nFROM "), "{mesh}");
    assert!(mesh.contains("device-50  device-51"), "{mesh}");
    assert!(
        mesh.starts_with(
            "NODE       IP          ROLE    MODEL                   MAC\n\
             device-50  192.0.2.34  master  FRITZ!Box 7690          AA:BB:CC:00:00:01\n\
             device-51  -           slave   FRITZ!Repeater 1200 AX  AA:BB:CC:00:00:52\n"
        ),
        "{mesh}"
    );
    let output = run(&sim, &["--output", "text", "mesh", "--tree"], password).await;
    assert_eq!(
        success(&output),
        "NODE               IP          ROLE    MODEL                   CONNECTION\n\
         device-50          192.0.2.34  master  FRITZ!Box 7690\n\
         ├── device-51      -           slave   FRITZ!Repeater 1200 AX  \
         WLAN 5 GHz ↓ 1201.0 Mbit/s  ↑ 1201.0 Mbit/s\n\
         │   └── device-47  192.0.2.30                                  LAN\n\
         └── device-2       192.0.2.2                                   \
         WLAN 5 GHz ↓ 866.7 Mbit/s  ↑ 433.3 Mbit/s\n"
    );
    let smarthome = text("smarthome").await;
    assert!(smarthome.starts_with("NAME "), "{smarthome}");
    assert!(smarthome.contains("23.4 W"), "{smarthome}");
    assert!(smarthome.contains("80%"), "{smarthome}");
    let ports = text("ports").await;
    assert_eq!(ports, "UPnP  on\nNo port forwardings.\n");
    let telephony = text("telephony").await;
    assert!(telephony.starts_with("NUMBER "), "{telephony}");
    assert!(telephony.contains("\nHANDSET "), "{telephony}");
    let capabilities = text("capabilities").await;
    assert!(capabilities.starts_with("Features "), "{capabilities}");
    assert!(capabilities.contains("dect"), "{capabilities}");
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_failed_reads() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    for (command, message) in [
        ("overview", "cannot read the overview"),
        ("internet", "cannot read the internet connection"),
        ("wlan", "cannot read the wireless networks"),
        ("interfaces", "cannot read the interfaces"),
        ("hosts", "cannot read the hosts"),
        ("mesh", "cannot read the mesh"),
        ("smarthome", "cannot log in to the web interface"),
        ("ports", "cannot read the port forwardings"),
        ("telephony", "cannot read the telephony"),
        ("capabilities", "cannot read the capabilities"),
    ] {
        let error = failure(&run(&sim, &[command], Some("wrong")).await);
        assert!(error.contains(message), "{message} in {error}");
    }
    let error = failure(&run(&sim, &["overview"], None).await);
    assert!(error.contains("no password for"), "{error}");
    let error = failure(&run(&sim, &["smarthome"], Some("wrong")).await);
    assert!(
        error.contains("the device rejected the user or the password"),
        "{error}"
    );
    sim.inject(Injection::fault("Hosts1", "X_AVM-DE_GetMeshListPath", 606));
    let error = failure(&run(&sim, &["mesh"], Some(fritz_sim::PASSWORD)).await);
    assert!(error.contains("the device has no mesh list"), "{error}");
    // Without the host list, the mesh is shown without the addresses of
    // hosts, and a note says why.
    let json =
        |output: &Output| -> serde_json::Value { serde_json::from_str(&success(output)).unwrap() };
    sim.clear_injections();
    sim.inject(Injection::fault("Hosts1", "X_AVM-DE_GetHostListPath", 606));
    sim.inject(Injection::fault("Hosts1", "GetHostNumberOfEntries", 606));
    let output = run(&sim, &["mesh"], Some(fritz_sim::PASSWORD)).await;
    let mesh = json(&output);
    assert_eq!(mesh["nodes"][0]["ip"], "192.0.2.34");
    assert_eq!(mesh["nodes"][2]["ip"], serde_json::Value::Null);
    assert_eq!(
        stderr(&output),
        "the device has no host list, or the user may not read it, \
         so the mesh shows no addresses of hosts\n"
    );
    sim.clear_injections();
    sim.inject(Injection::fault("Hosts1", "X_AVM-DE_GetHostListPath", 868));
    let output = run(&sim, &["mesh"], Some(fritz_sim::PASSWORD)).await;
    assert_eq!(json(&output)["nodes"][2]["ip"], serde_json::Value::Null);
    assert!(
        stderr(&output).starts_with("cannot read the hosts: "),
        "{}",
        stderr(&output)
    );
    sim.clear_injections();
    let url = unreachable_url("http");
    let output = fritz_with(
        &["--host", &url, "--user", "agent", "overview"],
        &[("FRITZ_PASSWORD", "x")],
    );
    let error = failure(&output);
    assert!(
        error.contains("cannot read the device description"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_second_factor_faults() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    // A field the user may not read is left out.
    sim.inject(Injection::fault("UserInterface1", "GetInfo", 866));
    let overview = success(&run(&sim, &["overview"], password).await);
    assert!(overview.contains("FRITZ!Box 7690"), "{overview}");

    // A blocked or busy second factor stops the read instead.
    sim.clear_injections();
    sim.inject(Injection::fault("UserInterface1", "GetInfo", 867));
    let error = failure(&run(&sim, &["overview"], password).await);
    assert!(
        error.contains(
            "blocks confirmations after failed ones; try again in up to an hour (UPnP error 867)"
        ),
        "{error}"
    );
    sim.clear_injections();
    sim.inject(Injection::fault("DeviceInfo1", "GetInfo", 868));
    let error = failure(&run(&sim, &["overview"], password).await);
    assert!(error.contains("(UPnP error 868)"), "{error}");

    sim.clear_injections();
    sim.inject(Injection::fault("DeviceInfo1", "GetInfo", 866));
    let error = failure(&tr64(&sim, &["call", "DeviceInfo1", "GetInfo"], password).await);
    assert!(
        error.contains("confirmed with a second factor, which fritz never does (UPnP error 866)"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_a_missing_smart_home_api() {
    // A device without the REST API, like one before FRITZ!OS 8.20.
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(
        Path::new(FIXTURE).join("tr64desc.xml"),
        dir.path().join("tr64desc.xml"),
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("scpd")).unwrap();
    std::fs::create_dir(dir.path().join("responses")).unwrap();
    let fixture = fritz_sim::Fixture::load(dir.path()).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let error = failure(&run(&sim, &["smarthome"], Some(fritz_sim::PASSWORD)).await);
    assert!(
        error.contains("cannot read the Smart Home devices"),
        "{error}"
    );
    assert!(!error.contains(SESSION), "{error}");
    // The session is closed anyway.
    assert_eq!(sim.requests().last().unwrap().path, "/login_sid.lua");
}

/// `fritz change`.
mod change {
    use fritz_core::identity::Identity;

    use super::*;

    /// The identity of the device of the fixture.
    fn identity() -> String {
        Identity::of("uuid:00000000-0000-4000-8000-000000000001", "AABBCC000001").to_string()
    }

    struct Setup {
        sim: fritz_sim::Sim,
        dir: tempfile::TempDir,
    }

    impl Setup {
        /// A simulator, and a configuration that allows changes to it.
        async fn new() -> Self {
            let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
            let setup = Self {
                sim: fritz_sim::Sim::start(fixture).await.unwrap(),
                dir: tempfile::tempdir().unwrap(),
            };
            setup.configure(&format!("[write]\nallow = [\"{}\"]\n", identity()));
            setup
        }

        fn configure(&self, text: &str) {
            std::fs::write(self.dir.path().join("config.toml"), text).unwrap();
        }

        /// Runs `fritz change` against the simulator with the password,
        /// the configuration, a state directory and the variables.
        async fn run(&self, args: &[&str], vars: &[(&str, &str)]) -> Output {
            let mut all = strings(&[
                "--host",
                self.sim.url().as_str(),
                "--user",
                fritz_sim::USERNAME,
                "change",
            ]);
            all.extend(strings(args));
            let dir = self.dir.path();
            let mut env = vec![
                ("FRITZ_PASSWORD".to_owned(), fritz_sim::PASSWORD.to_owned()),
                (
                    "FRITZ_CONFIG".to_owned(),
                    dir.join("config.toml").display().to_string(),
                ),
                (
                    "FRITZ_STATE_DIR".to_owned(),
                    dir.join("state").display().to_string(),
                ),
            ];
            env.extend(vars.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())));
            fritz_blocking(all, env, "").await
        }

        /// Plans `SetEnable` of the first network, and returns the token.
        async fn plan(&self, enable: &str) -> String {
            let argument = format!("NewEnable={enable}");
            let output = self
                .run(
                    &[
                        "--output",
                        "json",
                        "plan",
                        "WLANConfiguration1",
                        "SetEnable",
                        &argument,
                    ],
                    &[("FRITZ_ALLOW_WRITE", "1")],
                )
                .await;
            let plan: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
            plan["token"].as_str().unwrap().to_owned()
        }

        async fn apply(&self, enable: &str, token: &str, output: &str) -> Output {
            let argument = format!("NewEnable={enable}");
            self.run(
                &[
                    "--output",
                    output,
                    "apply",
                    "WLANConfiguration1",
                    "SetEnable",
                    &argument,
                    "--token",
                    token,
                ],
                &[("FRITZ_ALLOW_WRITE", "1")],
            )
            .await
        }

        fn enabled(&self) -> Option<String> {
            self.sim.state("WLANConfiguration1", "Enable")
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn prints_the_identity() {
        let setup = Setup::new().await;
        let output = success(&setup.run(&["identity"], &[]).await);
        assert_eq!(output, format!("{}\n", identity()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plans_changes_in_yaml() {
        let setup = Setup::new().await;
        let args = [
            "--output",
            "yaml",
            "plan",
            "WLANConfiguration1",
            "SetEnable",
            "NewEnable=0",
        ];
        let yaml = success(&setup.run(&args, &[("FRITZ_ALLOW_WRITE", "1")]).await);
        let plan: serde_json::Value = serde_saphyr::from_str(&yaml).unwrap();
        assert_eq!(plan["changes"][0]["argument"], "NewEnable", "{plan}");
        assert_eq!(plan["changes"][0]["after"], "0", "{plan}");
        assert_eq!(setup.enabled().as_deref(), Some("1"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plans_and_applies_changes() {
        let setup = Setup::new().await;
        let args = [
            "--output",
            "text",
            "plan",
            "WLANConfiguration1",
            "SetEnable",
            "NewEnable=0",
        ];
        let plan = success(&setup.run(&args, &[("FRITZ_ALLOW_WRITE", "1")]).await);
        let expected = format!(
            "device  {}\naction  WLANConfiguration1 SetEnable (write)\nchange  NewEnable: 1 -> 0\n",
            identity()
        );
        assert!(plan.starts_with(&expected), "{plan}");
        let token = plan
            .lines()
            .find_map(|l| l.strip_prefix("token   "))
            .and_then(|t| t.strip_suffix(" (valid for 300 s)"))
            .unwrap();
        assert!(plan.contains("\nnote    shows only the inputs"), "{plan}");
        assert_eq!(setup.enabled().as_deref(), Some("1"));

        // Like a device, which reports a network it turns off as disabled.
        setup.sim.inject(Injection::side_effect(
            "WLANConfiguration1",
            "SetEnable",
            "Status",
            "Disabled",
        ));
        let applied = success(&setup.apply("0", token, "text").await);
        assert_eq!(
            applied,
            format!(
                "device        {}\napplied       WLANConfiguration1 SetEnable\nnow           NewEnable: 0 (sent 0)\nverified      yes\nalso changed  GetInfo NewStatus: Up -> Disabled\n",
                identity()
            )
        );
        assert_eq!(setup.enabled().as_deref(), Some("0"));

        let error = failure(&setup.apply("0", token, "text").await);
        assert!(error.contains("the token is unknown, used"), "{error}");
        let audit = std::fs::read_to_string(setup.dir.path().join("state/audit.jsonl")).unwrap();
        assert_eq!(audit.lines().count(), 4, "{audit}");
        assert!(audit.contains("\"source\":\"cli\""), "{audit}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn prints_changes_as_json() {
        let setup = Setup::new().await;
        let token = setup.plan("0").await;
        let output = success(&setup.apply("0", &token, "json").await);
        let outcome: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(outcome["verified"], true);
        assert_eq!(outcome["checks"][0]["actual"], "0");
        assert_eq!(outcome["side_effects"], serde_json::json!([]));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fails_when_the_device_keeps_the_old_value() {
        let setup = Setup::new().await;
        setup
            .sim
            .inject(Injection::fault("WLANConfiguration1", "GetInfo", 820));
        let args = [
            "--output",
            "text",
            "plan",
            "WLANConfiguration1",
            "SetEnable",
            "NewEnable=0",
        ];
        let plan = success(&setup.run(&args, &[("FRITZ_ALLOW_WRITE", "1")]).await);
        assert!(plan.contains("change  NewEnable: ? -> 0\n"), "{plan}");
        let token = setup.plan("0").await;
        let output = success(&setup.apply("0", &token, "text").await);
        assert!(
            output.contains("now           NewEnable: ? (sent 0)\n"),
            "{output}"
        );
        assert!(output.contains("verified      unknown\n"), "{output}");

        setup.sim.clear_injections();
        let token = setup.plan("1").await;
        setup.sim.inject(Injection::DiscardWrites);
        let output = setup.apply("1", &token, "text").await;
        let error = failure(&output);
        assert!(
            error.contains("the device does not return the values it was given"),
            "{error}"
        );
        let text = stdout(&output);
        assert!(
            text.contains("now           NewEnable: 0 (sent 1)\n"),
            "{text}"
        );
        assert!(text.contains("verified      no\n"), "{text}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refuses_changes_that_are_not_allowed() {
        let setup = Setup::new().await;
        let plan = ["plan", "WLANConfiguration1", "SetEnable", "NewEnable=0"];
        let error = failure(&setup.run(&plan, &[]).await);
        assert!(
            error.contains("SetEnable is write; it needs FRITZ_ALLOW_WRITE=1"),
            "{error}"
        );
        let error = failure(
            &setup
                .run(&["plan", "WLANConfiguration1", "SetEnable", "x"], &[])
                .await,
        );
        assert!(error.contains("x is not NAME=VALUE"), "{error}");
        let error = failure(
            &setup
                .run(
                    &[
                        "apply",
                        "WLANConfiguration1",
                        "SetEnable",
                        "x",
                        "--token",
                        "t",
                    ],
                    &[],
                )
                .await,
        );
        assert!(error.contains("x is not NAME=VALUE"), "{error}");

        setup.configure(&format!("[write]\ndeny = [\"{}\"]\n", identity()));
        let error = failure(&setup.run(&plan, &[("FRITZ_ALLOW_WRITE", "1")]).await);
        assert!(error.contains("is on the deny list for changes"), "{error}");
        assert!(
            setup
                .sim
                .requests()
                .iter()
                .all(|r| r.action.as_deref() != Some("SetEnable"))
        );
    }
}

/// `fritz reboot`.
mod reboot {
    use fritz_core::identity::Identity;
    use fritz_sim::Injection;

    use super::*;

    /// A repeater with only a password, with the profile `repeater` that
    /// allows changes to it.
    struct Setup {
        sim: fritz_sim::Sim,
        dir: tempfile::TempDir,
    }

    impl Setup {
        async fn new() -> Self {
            let options = fritz_sim::Options {
                username: fritz_core::connection::PASSWORD_ONLY_USERNAME.to_owned(),
                ..fritz_sim::Options::default()
            };
            let fixture = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
            let setup = Self {
                sim: fritz_sim::Sim::start_with(fixture, options).await.unwrap(),
                dir: tempfile::tempdir().unwrap(),
            };
            let identity =
                Identity::of("uuid:00000000-0000-4000-8000-000000000001", "AABBCC00000A");
            let config = format!(
                "[profile.repeater]\nhost = \"{}\"\n\n[write]\nallow = [\"{identity}\"]\n",
                setup.sim.url()
            );
            std::fs::write(setup.dir.path().join("config.toml"), config).unwrap();
            setup
        }

        /// Runs `fritz --profile repeater reboot` with the password, the
        /// configuration, a state directory and `critical` as
        /// `FRITZ_ALLOW_CRITICAL`.
        async fn run(&self, args: &[&str], critical: &str) -> Output {
            let mut all = strings(&["--profile", "repeater", "reboot"]);
            all.extend(strings(args));
            let dir = self.dir.path();
            let env = [
                ("FRITZ_PASSWORD", fritz_sim::PASSWORD.to_owned()),
                (
                    "FRITZ_CONFIG",
                    dir.join("config.toml").display().to_string(),
                ),
                ("FRITZ_STATE_DIR", dir.join("state").display().to_string()),
                ("FRITZ_ALLOW_WRITE", "1".to_owned()),
                ("FRITZ_ALLOW_CRITICAL", critical.to_owned()),
            ];
            let env = env.into_iter().map(|(n, v)| (n.to_owned(), v)).collect();
            fritz_blocking(all, env, "").await
        }

        /// Plans the restart, and returns the token.
        async fn plan(&self) -> String {
            let output = self.run(&["--output", "json"], "1").await;
            let plan: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
            plan["token"].as_str().unwrap().to_owned()
        }

        /// Restarts with a new token and waits at most `budget`.
        async fn reboot(&self, budget: &str) -> Output {
            let token = self.plan().await;
            let args = [
                "--output",
                "json",
                "--token",
                &token,
                "--wait",
                "--interval",
                "10ms",
                "--budget",
                budget,
            ];
            self.run(&args, "1").await
        }

        fn reboots(&self) -> usize {
            let requests = self.sim.requests();
            let sent = requests
                .iter()
                .filter(|r| r.action.as_deref() == Some("Reboot"));
            sent.count()
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plans_a_restart_of_a_repeater() {
        let setup = Setup::new().await;
        let plan = success(&setup.run(&["--output", "text"], "1").await);
        assert!(plan.contains("model    FRITZ!Repeater 2400"), "{plan}");
        assert!(plan.contains("name     device-3"), "{plan}");
        assert!(plan.contains("uptime   17d 19h 48m"), "{plan}");
        assert!(plan.contains("internet, WLAN and telephony"), "{plan}");
        assert!(plan.contains("(valid for 300 s)"), "{plan}");
        assert_eq!(setup.reboots(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restarts_a_repeater_and_waits_until_it_is_back() {
        let setup = Setup::new().await;
        setup.sim.inject(Injection::reboot(2));
        let output = setup.reboot("5s").await;
        let report: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
        assert_eq!(report["outcome"], "back", "{report}");
        assert_eq!(report["uptime_before"], 1_540_118, "{report}");
        assert_eq!(report["uptime"], 0, "{report}");
        let progress = stderr(&output);
        assert!(progress.contains("rebooting: "), "{progress}");
        assert_eq!(setup.reboots(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restarts_without_waiting() {
        let setup = Setup::new().await;
        let token = setup.plan().await;
        let text = success(
            &setup
                .run(&["--output", "text", "--token", &token], "1")
                .await,
        );
        assert!(text.contains("outcome        accepted: "), "{text}");
        assert!(text.contains("uptime before  17d 19h 48m"), "{text}");
        assert_eq!(setup.reboots(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fails_when_the_device_is_not_back_in_time() {
        let setup = Setup::new().await;
        setup.sim.inject(Injection::reboot(u32::MAX));
        let output = setup.reboot("100ms").await;
        let error = failure(&output);
        assert!(
            error.contains("not back within the time to wait"),
            "{error}"
        );
        let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
        assert_eq!(report["outcome"], "timeout", "{report}");
        assert_eq!(setup.reboots(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fails_when_it_is_unknown_whether_the_restart_arrived() {
        let setup = Setup::new().await;
        setup
            .sim
            .inject(Injection::disconnect("DeviceConfig1", "Reboot"));
        let output = setup.reboot("5s").await;
        let error = failure(&output);
        assert!(error.contains("may or may not restart"), "{error}");
        let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
        assert_eq!(report["outcome"], "unknown", "{report}");
        assert!(
            report["error"].as_str().unwrap().contains("HTTP"),
            "{report}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn needs_the_permit_for_critical_changes() {
        let setup = Setup::new().await;
        let error = failure(&setup.run(&[], "0").await);
        assert!(error.contains("FRITZ_ALLOW_CRITICAL=1"), "{error}");
        let error = failure(&setup.run(&["--wait"], "1").await);
        assert!(error.contains("--token"), "{error}");
        assert_eq!(setup.reboots(), 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_the_firmware() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let text = success(&run(&sim, &["-o", "text", "firmware"], password).await);
    assert_eq!(
        text,
        "Installed         285.08.25 (release)\n\
         Offered           none\n\
         Auto update       install all updates\n\
         Provider updates  allowed\n\
         Last update       successful, 2026-08-02 03:28, from 285.08.22\n\
         State             no update offered\n"
    );
    let json = success(&run(&sim, &["-o", "json", "firmware"], password).await);
    let firmware: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        firmware,
        serde_json::json!({
            "state": "none",
            "installed": "285.08.25",
            "build_type": "Release",
            "offered": null,
            "info_url": null,
            "update_state": "Stopped",
            "auto_update": "all",
            "provider_updates": true,
            "last_update_time": "2026-08-02T03:28:11+02:00",
            "last_update_result": "succeeded",
            "previous_version": "285.08.22",
        })
    );
    // Only getters.
    assert!(
        sim.requests()
            .iter()
            .filter_map(|r| r.action.as_deref())
            .all(|a| a.starts_with("Get") || a.starts_with("X_AVM-DE_Get")),
        "{:?}",
        sim.requests()
    );
}

/// Runs `fritz firmware notes` with `args` against a FRITZ!Box 7690 with
/// 8.25 and a fake server of the vendor.
async fn firmware_notes(args: &[&str]) -> Output {
    let notes = "Version: FRITZ!OS 8.51\r\n\r\n# New in FRITZ!OS 8.51\r\n- IPv6\r\n\
                 \r\n# New in FRITZ!OS 8.25\r\n- Mesh \u{fc}ber WLAN\r\n";
    let notes: Vec<u8> = notes.chars().map(|c| u8::try_from(c).unwrap()).collect();
    let directory = "/fritzbox/fritzbox-7690/deutschland/fritz.os";
    let app = Router::new().route(&format!("{directory}/info_de.txt"), get(|| async { notes }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let device = sim.url().to_string();
    let mut all = strings(&["--host", &device, "--user", fritz_sim::USERNAME]);
    all.extend(strings(&["firmware", "notes"]));
    all.extend(strings(args));
    let env = [
        ("FRITZ_PASSWORD", fritz_sim::PASSWORD),
        ("FRITZ_NOTES_URL", &url),
        ("LC_ALL", "de_DE.UTF-8"),
    ];
    let env = env.map(|(n, v)| (n.to_owned(), v.to_owned()));
    fritz_blocking(all, env.into(), "").await
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_the_release_notes() {
    let text = success(&firmware_notes(&["-o", "text"]).await);
    assert!(
        text.starts_with("# New in FRITZ!OS 8.25\n- Mesh über WLAN\n\nSource: http://"),
        "{text}"
    );
    let text = success(&firmware_notes(&["-o", "text", "--list"]).await);
    assert!(text.starts_with("8.51\n8.25 (installed)\n\n"), "{text}");
    let text = success(&firmware_notes(&["-o", "text", "--all"]).await);
    assert!(text.contains("- IPv6\n\n# New in"), "{text}");

    let json = success(&firmware_notes(&["-o", "json", "08.51"]).await);
    let mut notes: serde_json::Value = serde_json::from_str(&json).unwrap();
    let url = notes.as_object_mut().unwrap().remove("url").unwrap();
    assert!(url.as_str().unwrap().ends_with("/info_de.txt"), "{url}");
    assert_eq!(
        notes,
        serde_json::json!({
            "model": "FRITZ!Box 7690",
            "installed": "285.08.25",
            "offered": null,
            "language": "de",
            "releases": [{ "version": "8.51", "text": "# New in FRITZ!OS 8.51\n- IPv6" }],
        })
    );

    let error = failure(&firmware_notes(&["8.40"]).await);
    assert!(
        error.contains("do not cover 8.40, only 8.51, 8.25"),
        "{error}"
    );
    let error = failure(&firmware_notes(&["--lang", "en"]).await);
    assert!(error.contains("info_en.txt"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn checks_for_a_new_firmware_version() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let state = tempfile::tempdir().unwrap();
    let dir = state.path().to_str().unwrap();
    // A read: no FRITZ_ALLOW_WRITE, no token, no allow list.
    let args = ["-o", "json", "firmware", "check", "--state-dir", dir];
    let json = success(&run(&sim, &args, password).await);
    let firmware: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(firmware["state"], "none", "{firmware}");
    assert_eq!(firmware["installed"], "285.08.25", "{firmware}");
    let calls: Vec<String> = sim
        .requests()
        .into_iter()
        .filter(|r| r.authorized)
        .filter_map(|r| r.action)
        .collect();
    assert_eq!(
        calls.first().map(String::as_str),
        Some("X_AVM-DE_CheckUpdate"),
        "{calls:?}"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| *c == "X_AVM-DE_CheckUpdate")
            .count(),
        1
    );

    sim.inject(fritz_sim::Injection::fault(
        "UserInterface1",
        "X_AVM-DE_CheckUpdate",
        820,
    ));
    let error = failure(&run(&sim, &["firmware", "check", "--state-dir", dir], password).await);
    assert!(error.contains("cannot check for a new version"), "{error}");

    // Both checks are logged, the failed one with its error.
    let audit = std::fs::read_to_string(state.path().join("audit.jsonl")).unwrap();
    let lines: Vec<serde_json::Value> = audit
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{audit}");
    assert_eq!(lines[0]["event"], "firmware_checked", "{audit}");
    assert_eq!(lines[0]["source"], "cli", "{audit}");
    assert_eq!(lines[0]["action"], "X_AVM-DE_CheckUpdate", "{audit}");
    assert_eq!(lines[0]["details"]["installed"], "285.08.25", "{audit}");
    assert!(lines[0].get("error").is_none(), "{audit}");
    assert!(
        lines[1]["error"].as_str().unwrap().contains("820"),
        "{audit}"
    );
    assert!(lines[1].get("details").is_none(), "{audit}");
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_the_powerline_adapters() {
    let service = "X_AVM-DE_Homeplug1";
    let ok = |out: &[(&str, &str)]| {
        fritz_sim::Answer::Ok(
            out.iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
        )
    };
    let entry = ok(&[
        ("NewMACAddress", "02:00:00:00:00:01"),
        ("NewActive", "0"),
        ("NewName", "Cellar"),
        ("NewModel", "FRITZ!Powerline 1260"),
        ("NewUpdateAvailable", "0"),
        ("NewUpdateSuccessful", "unknown"),
    ]);
    let fixture = fritz_sim::Fixture::load(FIXTURE)
        .unwrap()
        .with_answer(
            service,
            "GetNumberOfDeviceEntries",
            None,
            ok(&[("NewNumberOfEntries", "1")]),
        )
        .with_answer(service, "GetGenericDeviceEntry", Some(0), entry);
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let text = success(&run(&sim, &["-o", "text", "powerline"], password).await);
    assert_eq!(
        text,
        "NAME    MODEL                 MAC                ACTIVE  UPDATE\n\
         Cellar  FRITZ!Powerline 1260  02:00:00:00:00:01  no      none\n"
    );
    let json = success(&run(&sim, &["-o", "json", "powerline"], password).await);
    let powerline: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        powerline,
        serde_json::json!({
            "supported": true,
            "adapters": [{
                "name": "Cellar",
                "model": "FRITZ!Powerline 1260",
                "mac": "02:00:00:00:00:01",
                "active": false,
                "update_available": false,
                "update_result": null,
            }],
        })
    );
    // Only getters.
    assert!(
        sim.requests()
            .iter()
            .filter_map(|r| r.action.as_deref())
            .all(|a| a.starts_with("Get")),
        "{:?}",
        sim.requests()
    );

    // A device without powerline support.
    let fixture = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let text = success(&run(&sim, &["-o", "text", "powerline"], password).await);
    assert_eq!(text, "The device does not support powerline adapters.\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_what_is_reachable_from_the_internet() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let text = success(&run(&sim, &["-o", "text", "exposure", "--strict"], password).await);
    assert_eq!(
        text,
        "ITEM             STATE    LEVEL   DETAILS\n\
         Remote access    on       notice  HTTPS port 49032, Let's Encrypt off\n\
         MyFRITZ          on       info    registered, server-3.example.net, no services shared\n\
         Dynamic DNS      off      info\n\
         Port forwarding  none     info\n\
         Exposed host     off      info\n\
         UPnP             off      info\n\
         Storage via FTP  off      info\n\
         Shared links     none     info\n\
         VPN              unknown  info\n\
         TR-069           on       info    provider management, https://url-2.example.net/, \
         periodic inform off\n\
         USP              none     info\n\
         \n\
         notice   Remote access: web interface reachable from the internet, \
         certificate signed by the device itself\n\
         info     TR-069: the provider may manage the device\n"
    );
    let json = success(&run(&sim, &["-o", "json", "exposure"], password).await);
    let exposure: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(exposure["items"][0]["kind"], "remote_access", "{exposure}");
    assert_eq!(exposure["items"][0]["severity"], "notice", "{exposure}");
    assert_eq!(exposure["remote_access"]["port"], 49032, "{exposure}");
    assert_eq!(exposure["exposed_host"], false, "{exposure}");
    // Only getters, and the web interface only with GET.
    for request in sim.requests() {
        if let Some(action) = &request.action {
            assert!(
                action.starts_with("Get") || action.starts_with("X_AVM-DE_Get"),
                "{action}"
            );
        }
        if request.path.starts_with("/api/") {
            assert_eq!(request.method, "GET", "{request:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn hides_the_urls_of_shared_links() {
    let entry = [
        ("NewValid", "1"),
        ("NewPath", "/photos"),
        ("NewUrl", "https://link.example/token"),
    ];
    let fixture = fritz_sim::Fixture::load(FIXTURE)
        .unwrap()
        .with_answer(
            "X_AVM-DE_Filelinks1",
            "GetNumberOfFilelinkEntries",
            None,
            fritz_sim::Answer::Ok([("NewNumberOfEntries".to_owned(), "1".to_owned())].into()),
        )
        .with_answer(
            "X_AVM-DE_Filelinks1",
            "GetGenericFilelinkEntry",
            Some(0),
            fritz_sim::Answer::Ok(
                entry
                    .iter()
                    .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                    .collect(),
            ),
        );
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = fritz_sim::PASSWORD;
    let log = logged(&sim, &["exposure"], password, "trace").await;
    assert!(log.contains("GetGenericFilelinkEntry"), "{log}");
    assert!(log.contains(r#"NewUrl="***""#), "{log}");
    assert!(!log.contains("link.example"), "{log}");
    let call = [
        "-o",
        "json",
        "tr064",
        "call",
        "X_AVM-DE_Filelinks1",
        "GetGenericFilelinkEntry",
        "NewIndex=0",
    ];
    let output = success(&run(&sim, &call, Some(password)).await);
    assert!(output.contains("/photos"), "{output}");
    assert!(!output.contains("link.example"), "{output}");
}

#[tokio::test(flavor = "multi_thread")]
async fn fails_strictly_on_warnings_of_the_exposure() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap().with_api(
        "/api/v0/generic/forwardrules",
        r#"{"use_exposed_host": "1"}"#,
    );
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let text = success(&run(&sim, &["-o", "text", "exposure"], password).await);
    assert!(
        text.contains("Exposed host     on       warning\n"),
        "{text}"
    );
    assert!(
        text.contains("\nwarning  Exposed host: all ports of one host are open\n"),
        "{text}"
    );
    let strict = run(&sim, &["-o", "json", "exposure", "--strict"], password).await;
    assert_eq!(strict.status.code(), Some(3), "{}", stderr(&strict));
    let exposure: serde_json::Value = serde_json::from_str(&stdout(&strict)).unwrap();
    assert_eq!(exposure["exposed_host"], true, "{exposure}");

    // Without a login to the web interface, the exposed host is unknown.
    let fixture = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let text = success(&run(&sim, &["-o", "text", "exposure", "--strict"], password).await);
    assert!(text.contains("Exposed host     unknown  info"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_the_users() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let text = success(&run(&sim, &["-o", "text", "users"], password).await);
    assert_eq!(
        text,
        "Users                   user-1, user-2, user-3, user-4 (last login)\n\
         Your rights             BoxAdmin: readwrite, Phone: readwrite, Dial: readwrite, \
         NAS: readwrite, HomeAuto: readwrite, App: readwrite\n\
         Login without password  no\n\
         Login by button         no\n\
         Default password        no\n\
         Two-factor              off\n\
         Hints                   two-factor confirmation off\n"
    );
    let json = success(&run(&sim, &["-o", "json", "users"], password).await);
    let users: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(users["users"][3]["name"], "user-4", "{users}");
    assert_eq!(users["users"][3]["last_login"], true, "{users}");
    assert_eq!(
        users["login"],
        serde_json::json!({
            "anonymous": false,
            "button": false,
            "default_password": false,
            "two_factor": false,
        })
    );
    // Only getters.
    assert!(
        sim.requests()
            .iter()
            .filter_map(|r| r.action.as_deref())
            .all(|a| a.starts_with("Get") || a.starts_with("X_AVM-DE_Get")),
        "{:?}",
        sim.requests()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_the_load_of_the_device() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    // Only with --system.
    let overview: serde_json::Value =
        serde_json::from_str(&success(&run(&sim, &["overview"], password).await)).unwrap();
    assert!(overview.get("system").is_none(), "{overview}");

    let output = run(&sim, &["overview", "--system"], password).await;
    let overview: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
    assert_eq!(overview["model"], "FRITZ!Box 7690");
    assert_eq!(
        overview["system"],
        serde_json::json!({
            "cpu_load_percent": 8.0,
            "cpu_temperature_celsius": 67.0,
            "memory": {"used_percent": 49.0, "cache_percent": 11.0, "free_percent": 40.0},
            "history": {
                "hours": 24,
                "cpu_load_percent": {"min": 6.0, "avg": 8.2, "max": 15.0},
                "cpu_temperature_celsius": {"min": 62.0, "avg": 65.7, "max": 69.0},
                "memory_used_percent": {"min": 48.9, "avg": 49.0, "max": 49.0},
            },
        })
    );
    assert!(overview.get("system_note").is_none(), "{overview}");
    // The session ID goes in the form, never into the output, and the
    // session is closed again.
    assert!(!stdout(&output).contains(SESSION) && !stderr(&output).contains(SESSION));
    let pages: Vec<_> = sim
        .requests()
        .into_iter()
        .filter(|r| r.method == "POST" && (r.path == "/data.lua" || r.path == "/login_sid.lua"))
        .map(|r| r.path)
        .collect();
    assert_eq!(pages, ["/login_sid.lua", "/data.lua", "/login_sid.lua"]);

    let text = success(&run(&sim, &["-o", "text", "overview", "--system"], password).await);
    assert!(
        text.contains(
            "System           experimental, read from the web interface\n\
             CPU load         8% (24 h: min 6%, avg 8.2%, max 15%)\n\
             CPU temperature  67 °C (24 h: min 62 °C, avg 65.7 °C, max 69 °C)\n\
             Memory           49% used, 11% cache, 40% free (24 h: min 48.9%, avg 49%, max 49%)\n"
        ),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn leaves_out_the_load_of_devices_without_it() {
    // A device without the page.
    let fixture = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let read = async |format: &str| {
        let args = ["--output", format, "overview", "--system"];
        success(&run(&sim, &args, password).await)
    };
    let overview: serde_json::Value = serde_json::from_str(&read("json").await).unwrap();
    assert_eq!(overview["model"], "FRITZ!Repeater 2400");
    assert_eq!(overview.get("system"), Some(&serde_json::Value::Null));
    let note = overview["system_note"].as_str().unwrap();
    assert!(
        note.starts_with("the device shows no system load: "),
        "{note}"
    );
    let text = read("text").await;
    assert!(
        text.contains("\nSystem      the device shows no system load: "),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_devices_with_only_a_password() {
    // Devices with only a password, like FRITZ!Repeaters, take any user
    // name; without --user, fritz sends the historic default.
    for (fixture, model) in [
        ("fritzwlan-repeater-1750e/7.32", "FRITZ!WLAN Repeater 1750E"),
        ("fritz-repeater-2400/8.25", "FRITZ!Repeater 2400"),
    ] {
        let options = fritz_sim::Options {
            username: fritz_core::connection::PASSWORD_ONLY_USERNAME.to_owned(),
            ..fritz_sim::Options::default()
        };
        let fixture = fritz_sim::Fixture::bundled(fixture).unwrap();
        let sim = fritz_sim::Sim::start_with(fixture, options).await.unwrap();
        let read = |command: &str| {
            let args = strings(&["--host", sim.url().as_str(), "--output", "text", command]);
            fritz_async(args, vec![("FRITZ_PASSWORD", fritz_sim::PASSWORD)])
        };

        let overview = success(&read("overview").await);
        assert!(overview.contains(model), "{overview}");
        let wlan = success(&read("wlan").await);
        assert!(wlan.contains("wlan-1"), "{wlan}");
        let hosts = success(&read("hosts").await);
        assert!(hosts.contains("device-1"), "{hosts}");
    }
}

/// The values that must never be logged: the password, the session ID, the
/// nonce of the simulator, the WLAN keys of the fixture, the fake passphrases
/// of the QR code tests, and any part of an
/// `Authorization` header.
const SECRETS: &[&str] = &[
    fritz_sim::PASSWORD,
    SESSION,
    "F1A2B3C4D5E6F708",
    "fixture-wlan-key",
    "fixture-guest-key",
    "fake-qr-",
    "Authorization",
    "AVM-SID",
    "cnonce",
    "response=",
];

/// Runs `fritz` against `sim` once without and once with `FRITZ_LOG`, and
/// returns the log. stdout and the exit status must be the same, and the
/// log must not contain any of the [`SECRETS`].
async fn logged(sim: &fritz_sim::Sim, args: &[&str], password: &str, log: &str) -> String {
    let mut all = strings(&["--host", sim.url().as_str(), "--user", fritz_sim::USERNAME]);
    all.extend(strings(args));
    let password = ("FRITZ_PASSWORD".to_owned(), password.to_owned());
    let plain = fritz_blocking(all.clone(), vec![password.clone()], "").await;
    let env = vec![password, ("FRITZ_LOG".to_owned(), log.to_owned())];
    let output = fritz_blocking(all, env, "").await;
    assert_eq!(stdout(&output), stdout(&plain), "{args:?}");
    assert_eq!(output.status.code(), plain.status.code(), "{args:?}");
    let log = stderr(&output);
    for secret in SECRETS {
        assert!(
            !log.contains(secret),
            "{secret} in the log of {args:?}: {log}"
        );
    }
    log
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_requests_without_secrets() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = fritz_sim::PASSWORD;
    let authority = sim.url().authority().to_owned();

    let log = logged(&sim, &["hosts"], password, "trace").await;
    for expected in [
        &format!(
            "INFO tr064::client: request method=POST url=http://{authority}/upnp/control/hosts \
             action=\"urn:dslforum-org:service:Hosts:1#X_AVM-DE_GetHostListPath\" status=200"
        ),
        &format!("url=http://{authority}/devicehostlist.lua?sid=*** status=200"),
        r#"answer action="X_AVM-DE_GetHostListPath" arguments=NewX_AVM-DE_HostListPath="/devicehostlist.lua?sid=***""#,
        "the device asks for Digest authentication challenge=realm=",
        "the device accepted the Digest answer",
        "fritz::context: password found account=fritz-sim@127.0.0.1 source=the environment variable FRITZ_PASSWORD",
        "fritz::context: device url=http://",
        "TRACE tr064::client: document bytes=",
    ] {
        assert!(log.contains(expected), "{expected} in {log}");
    }

    // Secrets of the web interface, and the session.
    let log = logged(&sim, &["settings", "wlan"], password, "trace").await;
    assert!(
        log.contains("logged in to the web interface rights="),
        "{log}"
    );
    assert!(log.contains("/api/v0/generic/wlan status=200"), "{log}");
    logged(&sim, &["smarthome"], password, "trace").await;
    // Personal lists only with their size.
    let log = logged(&sim, &["calls"], password, "trace").await;
    assert!(log.contains("NewCallListURL=\"("), "{log}");
    assert!(
        log.contains("/calllist.lua?sid=***&max=50 status=200"),
        "{log}"
    );
    logged(&sim, &["phonebook"], password, "trace").await;
    let log = logged(&sim, &["overview"], password, "trace").await;
    assert!(log.contains(r#"NewDeviceLog="("#), "{log}");
    // A secret getter is refused before anything is sent.
    let call = ["tr064", "call", "WLANConfiguration1", "GetSecurityKeys"];
    let log = logged(&sim, &call, password, "trace").await;
    assert!(!log.contains("GetSecurityKeys\" status"), "{log}");

    // Failures.
    let log = logged(&sim, &["overview"], "wrong", "debug").await;
    assert!(
        log.contains("the device rejected the Digest answer"),
        "{log}"
    );
    let log = logged(&sim, &["smarthome"], "wrong", "debug").await;
    assert!(
        log.contains("the web interface rejected the login"),
        "{log}"
    );
    sim.inject(Injection::LockLogin);
    let log = logged(&sim, &["smarthome"], password, "debug").await;
    assert!(log.contains("the web interface blocks logins"), "{log}");
    sim.clear_injections();
    sim.inject(Injection::fault("DeviceInfo1", "GetInfo", 868));
    let call = ["tr064", "call", "DeviceInfo1", "GetInfo"];
    let log = logged(&sim, &call, password, "debug").await;
    assert!(
        log.contains("the device asks to wait status=\"busy\" retry_after_seconds=120"),
        "{log}"
    );
    sim.clear_injections();

    // -v is info, -vv debug, and trace only with FRITZ_LOG.
    let info = success(&run(&sim, &["-v", "wlan"], Some(password)).await);
    let output = run(&sim, &["-v", "wlan"], Some(password)).await;
    assert_eq!(stdout(&output), info);
    let log = stderr(&output);
    assert!(log.contains(" INFO tr064::client: request "), "{log}");
    assert!(!log.contains("DEBUG") && !log.contains("TRACE"), "{log}");
    let log = stderr(&run(&sim, &["-vv", "wlan"], Some(password)).await);
    assert!(log.contains("DEBUG") && !log.contains("TRACE"), "{log}");
    let log = stderr(&run(&sim, &["wlan"], Some(password)).await);
    assert_eq!(log, "");

    // Credentials in the host never reach the log.
    let mut host = sim.url().clone();
    host.set_username("intruder").unwrap();
    host.set_password(Some("host-secret")).unwrap();
    let args = ["--host", host.as_str(), "-vv", "tr064", "services"];
    let log = stderr(&fritz_with(&args, &[]));
    assert!(
        log.contains("fritz::context: device url=http://127.0.0.1:"),
        "{log}"
    );
    assert!(
        !log.contains("host-secret") && !log.contains("intruder"),
        "{log}"
    );

    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing/fritz.log");
    let env = [
        ("FRITZ_LOG", "debug"),
        ("FRITZ_LOG_FILE", missing.to_str().unwrap()),
    ];
    let error = failure(&fritz_with(&["config", "show"], &env));
    assert!(error.contains("cannot open the log file"), "{error}");

    let output = fritz_with(&["config", "show"], &[("FRITZ_LOG", "tr064=loud")]);
    assert!(
        failure(&output).contains("invalid FRITZ_LOG \"tr064=loud\""),
        "{}",
        stderr(&output)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_the_check_of_the_certificate() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let options = fritz_sim::Options {
        https: true,
        ..fritz_sim::Options::default()
    };
    let sim = fritz_sim::Sim::start_with(fixture, options).await.unwrap();
    let pinned = sim.fingerprint().unwrap().to_string();
    let host = sim.url().as_str();
    let debug = [("FRITZ_LOG", "debug")];

    let args = [
        "--host",
        host,
        "--fingerprint",
        &pinned,
        "tr064",
        "services",
    ];
    let output = fritz_with(&args, &debug);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(
        log.contains(&format!(
            "the certificate matches the pinned one fingerprint={pinned}"
        )),
        "{log}"
    );
    let args = [
        "--host",
        host,
        "--fingerprint",
        FINGERPRINT,
        "tr064",
        "services",
    ];
    let log = failure(&fritz_with(&args, &debug));
    assert!(
        log.contains("the certificate does not match the pinned one"),
        "{log}"
    );
    let args = ["--host", host, "tls", "fingerprint"];
    let output = fritz_with(&args, &debug);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(
        log.contains("no pinned certificate, reading its fingerprint"),
        "{log}"
    );
}

/// Runs `fritz` against `sim` without a password, with the cache in `dir`
/// and more variables.
async fn cached(sim: &fritz_sim::Sim, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut all = strings(&["--host", sim.url().as_str(), "--output", "text"]);
    all.extend(strings(args));
    let mut vars = vec![(
        "FRITZ_CACHE_DIR".to_owned(),
        dir.to_str().unwrap().to_owned(),
    )];
    vars.extend(env.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())));
    fritz_blocking(all, vars, "").await
}

/// The number of SCPDs the simulator served.
fn scpd_requests(sim: &fritz_sim::Sim) -> usize {
    sim.requests()
        .iter()
        .filter(|r| r.method == "GET" && r.path != "/tr64desc.xml")
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn caches_the_descriptions() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let actions = ["tr064", "actions", "DeviceConfig:1"];

    let first = success(&cached(&sim, &cache, &actions, &[]).await);
    assert_eq!(scpd_requests(&sim), 1);
    // The second run only fetches the device description, and classifies
    // the actions the same.
    let second = success(&cached(&sim, &cache, &actions, &[]).await);
    assert_eq!(second, first);
    assert_eq!(scpd_requests(&sim), 1);
    let describe = ["tr064", "describe", "DeviceConfig1", "Reboot"];
    let describe = success(&cached(&sim, &cache, &describe, &[]).await);
    assert!(describe.starts_with("Reboot (critical"), "{describe}");
    assert_eq!(scpd_requests(&sim), 1);

    // Without the cache, the SCPD is fetched.
    let mut no_cache = vec!["--no-cache"];
    no_cache.extend(actions);
    assert_eq!(success(&cached(&sim, &cache, &no_cache, &[]).await), first);
    let off = [("FRITZ_NO_CACHE", "1")];
    assert_eq!(success(&cached(&sim, &cache, &actions, &off).await), first);
    assert_eq!(scpd_requests(&sim), 3);

    let show = success(&cached(&sim, &cache, &["cache", "show"], &[]).await);
    assert!(show.starts_with("MODEL "), "{show}");
    assert!(
        show.contains(
            "FRITZ!Box 7690  285.08.25  uuid:00000000-0000-4000-8000-000000000001  1      "
        ),
        "{show}"
    );
    assert!(
        show.ends_with(&format!("in {}\n", cache.display())),
        "{show}"
    );
    let args = ["cache", "show", "--output", "json"];
    let json: serde_json::Value =
        serde_json::from_str(&success(&cached(&sim, &cache, &args, &[]).await)).unwrap();
    assert_eq!(json["dir"], cache.to_str().unwrap(), "{json}");
    assert_eq!(
        json["devices"][0]["device"]["firmware"], "285.08.25",
        "{json}"
    );
    assert_eq!(json["devices"][0]["scpds"], 1, "{json}");
    let args = ["cache", "show", "--output", "yaml"];
    let yaml = success(&cached(&sim, &cache, &args, &[]).await);
    assert!(yaml.contains("    firmware: \"285.08.25\"\n"), "{yaml}");

    let clear = success(&cached(&sim, &cache, &["cache", "clear"], &[]).await);
    assert_eq!(
        clear,
        format!(
            "removed the descriptions of 1 device from {}\n",
            cache.display()
        )
    );
    assert!(!cache.exists());
    let show = success(&cached(&sim, &cache, &["cache", "show"], &[]).await);
    assert_eq!(show, format!("the cache in {} is empty\n", cache.display()));
    let clear = success(&cached(&sim, &cache, &["cache", "clear"], &[]).await);
    assert!(
        clear.starts_with("removed the descriptions of 0 devices"),
        "{clear}"
    );
}

#[test]
fn reports_an_unreadable_cache() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "").unwrap();
    let file = file.to_str().unwrap();
    for (command, error) in [("show", "cannot read"), ("clear", "cannot clear")] {
        let output = fritz_with(&["cache", command], &[("FRITZ_CACHE_DIR", file)]);
        let message = failure(&output);
        assert!(message.contains(&format!("{error} {file}")), "{message}");
    }
}

/// A password command that prints `text` without a shell.
#[cfg(unix)]
fn printf(text: &str) -> String {
    serde_json::json!(["printf", "%s", text]).to_string()
}

#[cfg(unix)]
#[test]
fn saves_and_runs_a_password_command() {
    use std::os::unix::fs::PermissionsExt as _;

    let config = Config::new();
    let command = printf("from the command");
    let output = config.run(&[
        "config",
        "init",
        "--host",
        "192.168.178.1",
        "--user",
        "agent",
        "--password-command",
        &command,
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let saved = "password_command = [\"printf\", \"%s\", \"from the command\"]\n";
    assert!(config.text().ends_with(saved), "{}", config.text());

    // Another init keeps the command.
    let output = config.run(&["config", "init", "--user", "admin"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(config.text().contains("username = \"admin\"\n"));
    assert!(config.text().ends_with(saved), "{}", config.text());

    let output = config.run(&["auth", "status"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "the password of admin@192.168.178.1 comes from the command `printf`, \
         which ran successfully\n"
    );
    assert_eq!(stderr(&output), "");

    let output = config.run(&["config", "show"]);
    assert!(
        stdout(&output).ends_with("password     from the command `printf`\n"),
        "{}",
        stdout(&output)
    );

    let mode = std::fs::Permissions::from_mode(0o664);
    std::fs::set_permissions(&config.path, mode).unwrap();
    let output = config.run(&["auth", "status"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stderr(&output),
        format!(
            "warning: others may change {0}, which has the password command, \
             run `chmod go-w {0}`\n",
            config.path
        )
    );

    // The environment wins over the profile and is not checked.
    let output = fritz_with(
        &["auth", "status"],
        &[
            ("FRITZ_CONFIG", &config.path),
            ("FRITZ_PASSWORD_COMMAND", "echo from the environment"),
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("the command `echo`"));
    assert_eq!(stderr(&output), "");
}

#[cfg(unix)]
#[test]
fn reports_password_command_errors_without_the_output() {
    let args = [
        "--host",
        "192.168.178.1",
        "--user",
        "agent",
        "auth",
        "status",
    ];
    for (command, error) in [
        (
            r#"["sh", "-c", "echo topsecret; exit 3"]"#,
            "the password command `sh` failed with exit status: 3",
        ),
        ("true", "the password command `true` printed no password"),
        (
            "fritz-test-no-such-program",
            "cannot run the password command `fritz-test-no-such-program`",
        ),
        ("[\"sh\"", "FRITZ_PASSWORD_COMMAND is invalid"),
    ] {
        let output = fritz_with(&args, &[("FRITZ_PASSWORD_COMMAND", command)]);
        assert!(!output.status.success());
        assert!(stderr(&output).contains(error), "{}", stderr(&output));
        assert!(
            !stderr(&output).contains("topsecret"),
            "{}",
            stderr(&output)
        );
        assert!(
            !stdout(&output).contains("topsecret"),
            "{}",
            stdout(&output)
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn logs_in_with_a_password_command() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let args = strings(&[
        "--host",
        sim.url().as_str(),
        "--user",
        fritz_sim::USERNAME,
        "tr064",
        "call",
        "DeviceInfo1",
        "GetInfo",
    ]);
    let env = vec![
        (
            "FRITZ_PASSWORD_COMMAND".to_owned(),
            printf(&format!("{}\n", fritz_sim::PASSWORD)),
        ),
        ("FRITZ_LOG".to_owned(), "trace".to_owned()),
    ];
    let output = fritz_blocking(args, env, "").await;
    let info = success(&output);
    assert!(info.contains("NewModelName"), "{info}");
    assert!(!info.contains(fritz_sim::PASSWORD));
    let log = stderr(&output);
    assert!(!log.contains(fritz_sim::PASSWORD), "{log}");
    assert!(log.contains("password found"), "{log}");
}

/// Watches the traffic of `sim` twice a second apart, and returns the
/// samples.
async fn watch_traffic(sim: &fritz_sim::Sim) -> Vec<serde_json::Value> {
    let args = [
        "-o",
        "json",
        "traffic",
        "--watch",
        "--interval",
        "1",
        "--count",
        "2",
    ];
    let lines = success(&run(sim, &args, Some(fritz_sim::PASSWORD)).await);
    assert!(lines.ends_with('\n'), "{lines}");
    lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_the_traffic() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let json = success(&run(&sim, &["-o", "json", "traffic"], password).await);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["supported"], true, "{json}");
    let down = &json["downstream"];
    assert_eq!(down["current_bps"], 40_712 * 8, "{json}");
    assert_eq!(down["max_bps"], 33_547_250_u64 * 8, "{json}");
    assert_eq!(down["peak_bps"], 278_487 * 8, "{json}");
    assert_eq!(down["utilization_percent"], 0.1, "{json}");
    assert_eq!(down["total_bytes"], 412_704_614_674_u64, "{json}");
    assert_eq!(down["multicast_bps"], 0, "{json}");
    let up = &json["upstream"];
    assert_eq!(up["current_bps"], 51_470 * 8, "{json}");
    assert_eq!(up["priorities"]["realtime_bps"], 315 * 8, "{json}");
    assert!(up.get("multicast_bps").is_none(), "{json}");

    let text = success(&run(&sim, &["-o", "text", "traffic"], password).await);
    assert!(text.starts_with("      NOW "), "{text}");
    assert!(text.contains("\nDOWN  325.7 kbit/s"), "{text}");
    assert!(
        text.contains("\nUpstream   real time 2.5 kbit/s, high 0 bit/s"),
        "{text}"
    );
    assert!(text.ends_with("\nMulticast  0 bit/s\n"), "{text}");

    sim.inject(Injection::counter(
        "WANCommonInterfaceConfig1",
        "TotalBytesReceived",
        1000,
        None,
    ));
    for sample in watch_traffic(&sim).await {
        assert_eq!(sample["downstream"]["bytes"], 1000, "{sample}");
        assert!(sample["downstream"]["average_bps"].as_f64().unwrap() > 0.0);
        assert_eq!(sample["upstream"]["bytes"], 0, "{sample}");
    }
    let args = [
        "-o",
        "text",
        "traffic",
        "--watch",
        "--interval",
        "1",
        "--count",
        "2",
    ];
    let text = success(&run(&sim, &args, password).await);
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.lines().all(|row| row.starts_with("↓ ")), "{text}");
    // Only getters.
    let requests = sim.requests();
    let mut actions = requests.iter().filter_map(|r| r.action.as_deref());
    assert!(actions.all(|a| a.starts_with("Get") || a.starts_with("X_AVM-DE_Get")));

    let error = failure(&run(&sim, &["traffic"], Some("wrong")).await);
    assert!(error.contains("cannot read the traffic"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn watches_the_traffic_across_wraps_and_resets() {
    // A counter of 32 bits that wraps between the first and second sample.
    let wrapping = fritz_sim::Answer::Ok(
        [("NewTotalBytesReceived".to_owned(), "4294966000".to_owned())].into(),
    );
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap().with_answer(
        "WANCommonInterfaceConfig1",
        "GetTotalBytesReceived",
        None,
        wrapping,
    );
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let variable = "TotalBytesReceived";
    let wrap = Some(1 << 32);
    sim.inject(Injection::counter(
        "WANCommonInterfaceConfig1",
        variable,
        1000,
        wrap,
    ));
    let samples = watch_traffic(&sim).await;
    assert_eq!(samples.len(), 2);
    for sample in &samples {
        assert_eq!(sample["downstream"]["bytes"], 1000, "{sample}");
        assert!(sample["downstream"]["average_bps"].as_f64().unwrap() > 0.0);
    }

    // A counter of 64 bits that falls, like after a restart: no average
    // and no negative rate for that sample.
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let wrap = Some(412_704_616_000);
    sim.inject(Injection::counter(
        "WANCommonInterfaceConfig1",
        variable,
        1000,
        wrap,
    ));
    let samples = watch_traffic(&sim).await;
    let downstream: Vec<_> = samples.iter().map(|s| &s["downstream"]).collect();
    assert_eq!(
        downstream[0]["bytes"],
        serde_json::Value::Null,
        "{samples:?}"
    );
    assert_eq!(downstream[0]["average_bps"], serde_json::Value::Null);
    assert_eq!(downstream[1]["bytes"], 1000, "{samples:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn tells_when_the_device_has_no_traffic() {
    let fixture = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let message = "The device does not report the traffic of an internet connection.\n";
    let text = success(&run(&sim, &["-o", "text", "traffic"], password).await);
    assert_eq!(text, message);
    let text = success(&run(&sim, &["-o", "text", "traffic", "--watch"], password).await);
    assert_eq!(text, message);
    let json = success(&run(&sim, &["-o", "json", "traffic"], password).await);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["supported"], false, "{json}");
    assert_eq!(json["downstream"]["current_bps"], serde_json::Value::Null);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn stops_watching_on_ctrl_c() {
    use std::io::{BufRead as _, BufReader, Read as _};

    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let url = sim.url().to_string();
    let watch = move || {
        let cache = tempfile::tempdir().unwrap();
        let args = ["--host", &url, "--user", fritz_sim::USERNAME, "-o", "json"];
        let mut child = fritz_command(cache.path())
            .args(args)
            .args(["traffic", "--watch", "--interval", "1"])
            .env("FRITZ_PASSWORD", fritz_sim::PASSWORD)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut lines = String::new();
        stdout.read_line(&mut lines).unwrap();
        let pid = child.id().to_string();
        let kill = Command::new("kill").args(["-INT", &pid]).status().unwrap();
        assert!(kill.success());
        stdout.read_to_string(&mut lines).unwrap();
        (lines, child.wait_with_output().unwrap())
    };
    let (lines, output) = tokio::task::spawn_blocking(watch).await.unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    assert!(lines.ends_with('\n'), "{lines}");
    for line in lines.lines() {
        let sample: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(sample["seconds"].as_f64().unwrap() > 0.0, "{sample}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn diagnoses_hosts_it_cannot_pick() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);

    let output = run(&sim, &["-o", "text", "diagnose", "nobody"], password).await;
    assert_eq!(failure(&output).trim_end(), "Error: 1 check failed");
    assert_eq!(
        stdout(&output),
        "Diagnose nobody\n  ✗ known to the device\n      the device knows no host \"nobody\"; \
         check the name, or give its MAC or IP address\n"
    );
    let output = run(&sim, &["-o", "json", "diagnose", "device-14"], password).await;
    failure(&output);
    let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(report["target"], "device-14");
    assert_eq!(report["checks"][0]["detail"], "2 hosts match");
    let ports = ["diagnose", "router", "--port", "80"];
    assert!(failure(&run(&sim, &ports, password).await).contains("not for the device"));
}

#[tokio::test(flavor = "multi_thread")]
async fn diagnoses_the_device() {
    let fixture = || fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture()).await.unwrap();
    let text = success(&run(&sim, &["-o", "text", "diagnose", "router"], None).await);
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[1].starts_with("  ✓ private address    127.0.0.1 → 127.0.0.1"),
        "{text}"
    );
    assert!(
        lines[2].starts_with("  – TR-064 over HTTPS  the device is configured"),
        "{text}"
    );
    assert!(lines[3].starts_with("  ✓ TR-064 over HTTP"), "{text}");
    assert!(lines[4].starts_with("  ✓ web interface"), "{text}");
    assert_eq!(
        lines[5], "  – certificate        no certificate presented",
        "{text}"
    );

    let options = fritz_sim::Options {
        https: true,
        ..fritz_sim::Options::default()
    };
    let sim = fritz_sim::Sim::start_with(fixture(), options)
        .await
        .unwrap();
    let trusted = sim.fingerprint().unwrap().to_string();
    let json = async |fingerprint: &str| {
        let args = [
            "-o",
            "json",
            "--fingerprint",
            fingerprint,
            "diagnose",
            "router",
        ];
        run(&sim, &args, None).await
    };
    let report = success(&json(&trusted).await);
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    let statuses: Vec<&str> = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        statuses,
        ["pass", "pass", "skip", "pass", "pass"],
        "{report}"
    );

    let output = json(FINGERPRINT).await;
    assert_eq!(failure(&output).trim_end(), "Error: 2 checks failed");
    let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(report["checks"][3]["status"], "fail", "{report}");
    assert_eq!(report["checks"][4]["status"], "fail", "{report}");

    let unreachable = unreachable_url("https");
    let args = ["--host", &unreachable, "-o", "json", "diagnose", "router"];
    let output = fritz_async(strings(&args), Vec::new()).await;
    failure(&output);
    let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(report["checks"][1]["status"], "fail", "{report}");
    assert_eq!(report["checks"][3]["status"], "unknown", "{report}");

    let with_password = unreachable_url("http").replacen("://", "://user:secret-pw@", 1);
    let args = ["--host", &with_password, "-o", "json", "diagnose", "router"];
    let output = fritz_async(strings(&args), Vec::new()).await;
    failure(&output);
    let text = format!(
        "{}{}",
        stdout(&output),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!text.contains("secret-pw"), "{text}");
    assert!(!text.contains("user:"), "{text}");
}

/// The status and the detail of each check of `fritz doctor`.
type Checks = std::collections::BTreeMap<String, (String, String)>;

/// The checks `fritz doctor` printed, after making sure that no output
/// shows `password` or the session ID.
fn checks(output: &Output, password: &str) -> Checks {
    let all = format!("{}{}", stdout(output), stderr(output));
    assert!(!all.contains(password), "{all}");
    assert!(!all.contains(SESSION), "{all}");
    let checks: serde_json::Value = serde_json::from_str(&stdout(output)).expect(&all);
    let text = |value: &serde_json::Value| value.as_str().unwrap().to_owned();
    checks
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (text(&c["check"]), (text(&c["status"]), text(&c["detail"]))))
        .collect()
}

/// The status of a check.
fn status<'a>(checks: &'a Checks, name: &str) -> &'a str {
    checks[name].0.as_str()
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_checks_the_setup() {
    let sim = fritz_sim::Sim::start(fritz_sim::Fixture::load(FIXTURE).unwrap())
        .await
        .unwrap();
    let password = fritz_sim::PASSWORD;
    let output = run(&sim, &["doctor"], Some(password)).await;
    assert!(output.status.success(), "{}", stderr(&output));
    let found = checks(&output, password);
    for name in [
        "Configuration",
        "Host",
        "Reachable",
        "Password",
        "Login",
        "Rights",
    ] {
        assert_eq!(status(&found, name), "ok", "{name}: {found:?}");
    }
    assert_eq!(status(&found, "TLS"), "warn", "{found:?}");
    assert_eq!(status(&found, "Web interface"), "ok", "{found:?}");
    assert_eq!(status(&found, "Smart Home"), "ok", "{found:?}");
    assert_eq!(
        found["Password"].1,
        "from the environment variable FRITZ_PASSWORD"
    );
    assert_eq!(
        found["Login"].1,
        format!("logged in as {}", fritz_sim::USERNAME)
    );

    let output = run(&sim, &["--output", "text", "doctor"], Some(password)).await;
    let text = success(&output);
    assert!(text.starts_with("ok    Configuration  "), "{text}");
    assert!(text.contains("\nwarn  TLS            http: "), "{text}");
    assert!(text.contains("hint: use https"), "{text}");
    assert!(
        !text.contains(SESSION) && !text.contains(password),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_checks_whether_changes_are_allowed() {
    let sim = fritz_sim::Sim::start(fritz_sim::Fixture::load(FIXTURE).unwrap())
        .await
        .unwrap();
    let password = fritz_sim::PASSWORD;
    let output = run(&sim, &["doctor"], Some(password)).await;
    assert_eq!(status(&checks(&output, password), "Changes"), "skip");

    let mut args = strings(&["--host", sim.url().as_str(), "--user", fritz_sim::USERNAME]);
    args.push("doctor".to_owned());
    let env = vec![
        ("FRITZ_PASSWORD".to_owned(), password.to_owned()),
        ("FRITZ_ALLOW_WRITE".to_owned(), "1".to_owned()),
    ];
    let output = fritz_blocking(args, env, "").await;
    assert!(failure(&output).contains("checks failed: Changes"));
    let found = checks(&output, password);
    assert_eq!(found["Changes"].1, "the device is not on the allow list");
    let actions: Vec<_> = sim
        .requests()
        .into_iter()
        .filter_map(|r| r.action)
        .collect();
    assert!(actions.iter().all(|a| a.contains("Get")), "{actions:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_logs_in_only_once() {
    let sim = fritz_sim::Sim::start(fritz_sim::Fixture::load(FIXTURE).unwrap())
        .await
        .unwrap();
    let wrong = "not-the-password-4711";
    let output = run(&sim, &["doctor"], Some(wrong)).await;
    assert!(failure(&output).contains("checks failed: Login"));
    let found = checks(&output, wrong);
    assert_eq!(
        found["Login"].1,
        "the device rejected the user or the password"
    );
    let skipped = ("skip".to_owned(), "skipped: Login failed".to_owned());
    assert_eq!(found["Web interface"], skipped);
    let web = |r: &fritz_sim::Request| r.method == "POST" && r.path == "/login_sid.lua";
    assert!(!sim.requests().iter().any(web));

    sim.inject(Injection::LockLogin);
    let before = sim.requests().len();
    let output = run(&sim, &["doctor"], Some(fritz_sim::PASSWORD)).await;
    let found = checks(&output, fritz_sim::PASSWORD);
    assert_eq!(
        found["Login"].1,
        "the device blocks logins for 60 more seconds"
    );
    let requests = sim.requests();
    assert!(
        requests[before..]
            .iter()
            .all(|r| r.action.is_none() && !web(r))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_checks_the_certificate() {
    let options = fritz_sim::Options {
        https: true,
        ..fritz_sim::Options::default()
    };
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start_with(fixture, options).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let pinned = sim.fingerprint().unwrap().to_string();

    let found = checks(&run(&sim, &["doctor"], password).await, fritz_sim::PASSWORD);
    assert_eq!(found["TLS"].1, "no certificate is trusted for this device");
    assert_eq!(status(&found, "Login"), "skip");
    let output = run(&sim, &["--fingerprint", FINGERPRINT, "doctor"], password).await;
    let found = checks(&output, fritz_sim::PASSWORD);
    let other = "the device presents another certificate than the trusted one";
    assert_eq!(found["TLS"].1, other);
    assert!(!stdout(&output).contains(&pinned) && !stdout(&output).contains(FINGERPRINT));
    let output = run(&sim, &["--fingerprint", &pinned, "doctor"], password).await;
    assert_eq!(status(&checks(&output, fritz_sim::PASSWORD), "TLS"), "ok");

    // An address without TLS.
    let plain = fritz_sim::Sim::start(fritz_sim::Fixture::load(FIXTURE).unwrap())
        .await
        .unwrap();
    let host = plain.url().as_str().replace("http://", "https://");
    let args = strings(&["--host", &host, "--fingerprint", FINGERPRINT, "doctor"]);
    let output = fritz_blocking(args, Vec::new(), "").await;
    let found = checks(&output, fritz_sim::PASSWORD);
    assert_eq!(status(&found, "TLS"), "fail", "{found:?}");
    assert_eq!(status(&found, "Password"), "fail", "{found:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_names_what_is_missing() {
    let repeater = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
    let sim = fritz_sim::Sim::start(repeater).await.unwrap();
    let password = fritz_sim::PASSWORD;
    let found = checks(&run(&sim, &["doctor"], Some(password)).await, password);
    assert_eq!(status(&found, "Smart Home"), "skip", "{found:?}");
    assert!(
        found["Smart Home"].1.contains("no Smart Home API"),
        "{found:?}"
    );

    // The web interface wants no user where TR-064 wants the historic one,
    // which only a simulator does.
    let options = fritz_sim::Options {
        username: fritz_core::connection::PASSWORD_ONLY_USERNAME.to_owned(),
        ..fritz_sim::Options::default()
    };
    let repeater = fritz_sim::Fixture::bundled("fritz-repeater-2400/8.25").unwrap();
    let sim = fritz_sim::Sim::start_with(repeater, options).await.unwrap();
    let args = strings(&["--host", sim.url().as_str(), "doctor"]);
    let output = fritz_async(args, vec![("FRITZ_PASSWORD", password)]).await;
    let found = checks(&output, password);
    assert_eq!(found["Login"].1, "logged in with the password only");
    assert_eq!(status(&found, "Web interface"), "fail", "{found:?}");
    assert_eq!(found["Smart Home"].1, "skipped: Web interface failed");

    let rights = "<rights><path>HomeAuto</path><access>readwrite</access></rights>";
    let answer = fritz_sim::Answer::Ok(std::collections::BTreeMap::from([(
        "NewX_AVM-DE_CurrentUserRights".to_owned(),
        rights.to_owned(),
    )]));
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap().with_answer(
        "LANConfigSecurity1",
        "X_AVM-DE_GetCurrentUser",
        None,
        answer,
    );
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let output = run(&sim, &["doctor"], Some(password)).await;
    assert!(failure(&output).contains("checks failed: Rights"));
    let found = checks(&output, password);
    assert!(
        found["Rights"].1.starts_with("BoxAdmin missing"),
        "{found:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_reports_unreachable_devices_and_failed_logins() {
    let password = "not-the-password-4711";
    let env = || vec![("FRITZ_PASSWORD".to_owned(), password.to_owned())];
    let args = strings(&["--host", &unreachable_url("http"), "doctor"]);
    let found = checks(&fritz_blocking(args, env(), "").await, password);
    assert_eq!(status(&found, "Reachable"), "fail", "{found:?}");
    assert_eq!(found["TLS"].1, "skipped: Reachable failed");
    assert_eq!(found["Login"].1, "skipped: Reachable failed");

    let args = strings(&["--host", &device(Control::Unauthorized).await, "doctor"]);
    let found = checks(&fritz_blocking(args, env(), "").await, password);
    assert_eq!(status(&found, "Login"), "fail", "{found:?}");
}

#[test]
fn doctor_reports_configuration_errors() {
    let config = Config::new();
    std::fs::create_dir_all(Path::new(&config.path).parent().unwrap()).unwrap();
    std::fs::write(&config.path, "[profile.home\n").unwrap();
    let output = config.run(&["doctor"]);
    assert!(failure(&output).contains("checks failed: Configuration"));
    let found = checks(&output, fritz_sim::PASSWORD);
    assert!(found["Configuration"].1.contains("line 1"), "{found:?}");
    assert_eq!(found["Login"].1, "skipped: Configuration failed");

    let output = fritz(&["--profile", "lab", "doctor"]);
    let found = checks(&output, fritz_sim::PASSWORD);
    assert_eq!(status(&found, "Configuration"), "fail", "{found:?}");
    assert_eq!(status(&found, "Host"), "skip", "{found:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn diagnoses_name_resolution() {
    let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    // localhost: this machine answers it without the network, and the
    // DNS server on the loopback interface stands in for the router.
    let records = [("localhost", "127.0.0.1"), ("localhost", "::1")];
    let dns = fritz_sim::dns::DnsServer::start(&records).await.unwrap();
    let server = dns.address().to_string();

    let args = ["-o", "json", "dns", "localhost", "--router-dns", &server];
    let json = success(&run(&sim, &args, password).await);
    let report: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(report["router_answer"]["status"], "answered", "{report}");
    assert_eq!(report["router_answer"]["server"], server.as_str());
    assert_eq!(report["client_answer"]["status"], "answered", "{report}");
    assert_eq!(
        report["router"]["dns_servers"],
        serde_json::json!(["192.0.2.34"])
    );
    assert_eq!(report["router"]["domain"], serde_json::Value::Null);
    assert_eq!(report["verdict"]["cause"], "ok", "{report}");
    assert_eq!(dns.queries(), ["localhost", "localhost"]);

    let args = [
        "-o",
        "text",
        "dns",
        "localhost",
        "--router-dns",
        &server,
        "--expected-ip",
        "127.0.0.1",
    ];
    let text = success(&run(&sim, &args, password).await);
    assert!(text.starts_with("Name              localhost\n"), "{text}");
    assert!(
        text.contains("Expected          127.0.0.1: router yes, this machine yes\n"),
        "{text}"
    );
    assert!(text.contains("Verdict           ok: "), "{text}");

    // .local names are not asked by DNS.
    let args = ["-o", "json", "dns", "device-2.local"];
    let json = success(&run(&sim, &args, password).await);
    let report: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(report["verdict"]["cause"], "mdns", "{report}");
    assert_eq!(report["router"]["host"]["ip"], "192.0.2.2", "{report}");
    assert_eq!(report["router_answer"]["server"], "192.0.2.34", "{report}");
    assert_eq!(dns.queries().len(), 4);

    // Only getters.
    assert!(
        sim.requests()
            .iter()
            .filter_map(|r| r.action.as_deref())
            .all(|a| a.starts_with("Get") || a.starts_with("X_AVM-DE_Get")),
        "{:?}",
        sim.requests()
    );
    let before = sim.requests().len();
    for args in [
        &["dns", "a b"][..],
        &["dns", "192.0.2.1"],
        &["dns", "nas", "--router-dns", "router"],
        &["dns", "nas", "--expected-ip", "nas"],
    ] {
        let error = failure(&run(&sim, args, password).await);
        assert!(error.contains("nas") || error.contains("not"), "{error}");
    }
    assert_eq!(sim.requests().len(), before);
}

#[test]
fn mcp_reports_context_errors() {
    let output = fritz_with(
        &["--host", "192.168.178.1", "mcp"],
        &[("FRITZ_PASSWORD_COMMAND", "[\"sh\"")],
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("FRITZ_PASSWORD_COMMAND is invalid"),
        "{}",
        stderr(&output)
    );
}

/// `fritz firmware update`.
mod update {
    use std::collections::BTreeMap;

    use fritz_core::identity::Identity;
    use fritz_sim::{Answer, Injection};

    use super::*;

    const ACTION: &str = "X_AVM-DE_DoUpdate";

    /// A FRITZ!Box 7690 with 8.25 that offers 8.51, with the profile `box`
    /// that allows changes to it.
    struct Setup {
        sim: fritz_sim::Sim,
        dir: tempfile::TempDir,
    }

    impl Setup {
        async fn new() -> Self {
            let out: BTreeMap<String, String> = [
                ("NewPasswordRequired", "0"),
                ("NewPasswordUserSelectable", "1"),
                ("NewUpgradeAvailable", "1"),
                ("NewWarrantyDate", "0001-01-01T00:00:00"),
                ("NewX_AVM-DE_BuildType", "Release"),
                (
                    "NewX_AVM-DE_DownloadURL",
                    "http://download.example/FRITZ.Box_7690-08.51.image",
                ),
                ("NewX_AVM-DE_InfoURL", "http://download.example/info_de.txt"),
                ("NewX_AVM-DE_SetupAssistantStatus", "1"),
                ("NewX_AVM-DE_UpdateState", "Stopped"),
                ("NewX_AVM-DE_Version", "8.51"),
            ]
            .into_iter()
            .map(|(n, v)| (n.to_owned(), v.to_owned()))
            .collect();
            let fixture = fritz_sim::Fixture::bundled("fritzbox-7690/8.25")
                .unwrap()
                .with_answer("UserInterface1", "GetInfo", None, Answer::Ok(out));
            let setup = Self {
                sim: fritz_sim::Sim::start(fixture).await.unwrap(),
                dir: tempfile::tempdir().unwrap(),
            };
            let identity =
                Identity::of("uuid:00000000-0000-4000-8000-000000000001", "AABBCC000001");
            let config = format!(
                "[profile.box]\nhost = \"{}\"\nusername = \"{}\"\n\n[write]\nallow = [\"{identity}\"]\n",
                setup.sim.url(),
                fritz_sim::USERNAME,
            );
            std::fs::write(setup.dir.path().join("config.toml"), config).unwrap();
            setup
        }

        /// Runs `fritz --profile box firmware update` with the password, the
        /// configuration, a state directory and `critical` as
        /// `FRITZ_ALLOW_CRITICAL`.
        async fn run(&self, args: &[&str], critical: &str) -> Output {
            let mut all = strings(&["--profile", "box", "firmware", "update"]);
            all.extend(strings(args));
            let dir = self.dir.path();
            let env = [
                ("FRITZ_PASSWORD", fritz_sim::PASSWORD.to_owned()),
                (
                    "FRITZ_CONFIG",
                    dir.join("config.toml").display().to_string(),
                ),
                ("FRITZ_STATE_DIR", dir.join("state").display().to_string()),
                ("FRITZ_ALLOW_WRITE", "1".to_owned()),
                ("FRITZ_ALLOW_CRITICAL", critical.to_owned()),
            ];
            let env = env.into_iter().map(|(n, v)| (n.to_owned(), v)).collect();
            fritz_blocking(all, env, "").await
        }

        /// Plans the update, and returns the token.
        async fn plan(&self) -> String {
            let output = self.run(&["--output", "json"], "1").await;
            let plan: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
            assert_eq!(plan["offered"], "8.51", "{plan}");
            plan["token"].as_str().unwrap().to_owned()
        }

        /// Updates with a new token and waits at most `budget`.
        async fn update(&self, budget: &str) -> Output {
            let token = self.plan().await;
            let args = [
                "--output",
                "json",
                "--token",
                &token,
                "--expect",
                "8.51",
                "--interval",
                "10ms",
                "--budget",
                budget,
            ];
            self.run(&args, "1").await
        }

        fn sent(&self) -> usize {
            let requests = self.sim.requests();
            let sent = requests
                .iter()
                .filter(|r| r.action.as_deref() == Some(ACTION));
            sent.count()
        }

        /// The events in the audit log.
        fn events(&self) -> Vec<String> {
            let audit = self.dir.path().join("state").join("audit.jsonl");
            std::fs::read_to_string(audit)
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
                .map(|e| e["event"].as_str().unwrap().to_owned())
                .collect()
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plans_the_update() {
        let setup = Setup::new().await;
        let plan = success(&setup.run(&["--output", "text"], "1").await);
        assert!(plan.contains("FRITZ!Box 7690"), "{plan}");
        assert!(plan.contains("285.08.25"), "{plan}");
        assert!(plan.contains("offered"), "{plan}");
        assert!(plan.contains("internet, WLAN and telephony"), "{plan}");
        assert!(plan.contains("provider updates"), "{plan}");
        assert!(plan.contains("a wired connection to the device"), "{plan}");
        assert!(plan.contains("(valid for 300 s)"), "{plan}");
        assert!(plan.contains("--expect 8.51"), "{plan}");
        assert_eq!(setup.sent(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn installs_the_update_and_waits_until_the_device_runs_it() {
        let setup = Setup::new().await;
        setup.sim.inject(Injection::update("285.08.51", 2, 2));
        let output = setup.update("5s").await;
        let report: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
        assert_eq!(report["outcome"], "updated", "{report}");
        assert_eq!(report["installed_before"], "285.08.25", "{report}");
        assert_eq!(report["installed"], "285.08.51", "{report}");
        assert_eq!(report["uptime"], 0, "{report}");
        let progress = stderr(&output);
        for state in ["accepted: ", "installing: ", "restarting: ", "updated: "] {
            assert!(progress.contains(state), "{progress}");
        }
        assert!(progress.contains("00:0"), "{progress}");
        assert_eq!(setup.sent(), 1);
        let events = setup.events();
        assert_eq!(events.first().unwrap(), "planned", "{events:?}");
        assert_eq!(events.last().unwrap(), "update_finished", "{events:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sends_without_waiting() {
        let setup = Setup::new().await;
        setup.sim.inject(Injection::update("285.08.51", 2, 2));
        let token = setup.plan().await;
        let args = [
            "--output",
            "text",
            "--token",
            &token,
            "--expect",
            "8.51",
            "--no-wait",
        ];
        let text = success(&setup.run(&args, "1").await);
        assert!(text.contains("accepted: "), "{text}");
        // It returned without waiting for the install.
        assert!(!text.contains("installing: "), "{text}");
        assert!(!text.contains("updated: "), "{text}");
        assert_eq!(setup.sent(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fails_when_the_device_comes_back_with_the_old_version() {
        let setup = Setup::new().await;
        setup.sim.inject(Injection::Update {
            installed: None,
            installing: 1,
            down: 1,
            error: false,
            serial: None,
            model: None,
            certificate: false,
            state: None,
            fixture: None,
        });
        let output = setup.update("5s").await;
        failure(&output);
        let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
        assert_eq!(report["outcome"], "not_updated", "{report}");
        assert_eq!(setup.sent(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fails_when_the_device_is_not_back_in_time() {
        let setup = Setup::new().await;
        setup
            .sim
            .inject(Injection::update("285.08.51", 0, u32::MAX));
        let output = setup.update("100ms").await;
        failure(&output);
        let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
        assert_eq!(report["outcome"], "timeout", "{report}");
        assert_eq!(setup.sent(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fails_when_it_is_unknown_whether_the_update_arrived() {
        let setup = Setup::new().await;
        setup
            .sim
            .inject(Injection::disconnect("UserInterface1", ACTION));
        // It waits, since the device may update anyway; this one does not.
        let output = setup.update("100ms").await;
        failure(&output);
        let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
        assert_eq!(report["outcome"], "timeout", "{report}");
        assert_eq!(report["phases"][0]["state"], "unknown", "{report}");
        assert!(
            report["error"].as_str().unwrap().contains("HTTP"),
            "{report}"
        );
        let progress = stderr(&output);
        assert!(progress.contains("unknown: "), "{progress}");
        assert_eq!(setup.sent(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refuses_another_version() {
        let setup = Setup::new().await;
        let token = setup.plan().await;
        let error = failure(
            &setup
                .run(&["--token", &token, "--expect", "8.50"], "1")
                .await,
        );
        assert!(error.contains("8.50"), "{error}");
        assert_eq!(setup.sent(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn needs_the_permit_the_token_and_the_version() {
        let setup = Setup::new().await;
        let error = failure(&setup.run(&[], "0").await);
        assert!(error.contains("FRITZ_ALLOW_CRITICAL=1"), "{error}");
        let error = failure(&setup.run(&["--token", "t"], "1").await);
        assert!(error.contains("--expect"), "{error}");
        let error = failure(&setup.run(&["--expect", "8.51"], "1").await);
        assert!(error.contains("--token"), "{error}");
        let error = failure(&setup.run(&["--no-wait"], "1").await);
        assert!(error.contains("--token"), "{error}");
        assert_eq!(setup.sent(), 0);
    }
}

/// `fritz telephony update`.
mod handset_update {
    use fritz_core::identity::Identity;
    use fritz_sim::Injection;

    use super::*;

    const ACTION: &str = "DectDoUpdate";

    /// A FRITZ!Box 7690 with 8.55, with the profile `box` that allows
    /// changes to it.
    struct Setup {
        sim: fritz_sim::Sim,
        dir: tempfile::TempDir,
    }

    impl Setup {
        async fn new() -> Self {
            let fixture = fritz_sim::Fixture::bundled("fritzbox-7690/8.55").unwrap();
            let setup = Self {
                sim: fritz_sim::Sim::start(fixture).await.unwrap(),
                dir: tempfile::tempdir().unwrap(),
            };
            let identity =
                Identity::of("uuid:00000000-0000-4000-8000-000000000001", "AABBCC000001");
            let config = format!(
                "[profile.box]\nhost = \"{}\"\nusername = \"{}\"\n\n[write]\nallow = [\"{identity}\"]\n",
                setup.sim.url(),
                fritz_sim::USERNAME,
            );
            std::fs::write(setup.dir.path().join("config.toml"), config).unwrap();
            setup
        }

        /// A router that offers 5.39 for the handset 1, installed after
        /// `installing` requests.
        async fn offered(installing: u32, fail: bool) -> Self {
            let setup = Self::new().await;
            setup.sim.inject(Injection::HandsetUpdate {
                id: "1".to_owned(),
                version: "5.39".to_owned(),
                installing,
                fail,
            });
            setup
        }

        /// Runs `fritz --profile box telephony update 1` with the password,
        /// the configuration, a state directory and `critical` as
        /// `FRITZ_ALLOW_CRITICAL`.
        async fn run(&self, args: &[&str], critical: &str) -> Output {
            let mut all = strings(&["--profile", "box", "telephony", "update", "1"]);
            all.extend(strings(args));
            let dir = self.dir.path();
            let env = [
                ("FRITZ_PASSWORD", fritz_sim::PASSWORD.to_owned()),
                (
                    "FRITZ_CONFIG",
                    dir.join("config.toml").display().to_string(),
                ),
                ("FRITZ_STATE_DIR", dir.join("state").display().to_string()),
                ("FRITZ_ALLOW_WRITE", "1".to_owned()),
                ("FRITZ_ALLOW_CRITICAL", critical.to_owned()),
            ];
            let env = env.into_iter().map(|(n, v)| (n.to_owned(), v)).collect();
            fritz_blocking(all, env, "").await
        }

        /// Plans the update, and returns the token.
        async fn plan(&self) -> String {
            let output = self.run(&["--output", "json"], "1").await;
            let plan: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
            assert_eq!(plan["offered"], "5.39", "{plan}");
            plan["token"].as_str().unwrap().to_owned()
        }

        /// Updates with a new token and waits at most `budget`.
        async fn update(&self, budget: &str) -> Output {
            let token = self.plan().await;
            let args = [
                "--output",
                "json",
                "--token",
                &token,
                "--interval",
                "10ms",
                "--budget",
                budget,
            ];
            self.run(&args, "1").await
        }

        fn sent(&self) -> usize {
            let requests = self.sim.requests();
            let sent = requests
                .iter()
                .filter(|r| r.action.as_deref() == Some(ACTION));
            sent.count()
        }

        /// The events in the audit log.
        fn events(&self) -> Vec<String> {
            let audit = self.dir.path().join("state").join("audit.jsonl");
            std::fs::read_to_string(audit)
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
                .map(|e| e["event"].as_str().unwrap().to_owned())
                .collect()
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plans_the_update() {
        let setup = Setup::offered(1, false).await;
        let plan = success(&setup.run(&["--output", "text"], "1").await);
        assert!(plan.contains("5.39"), "{plan}");
        assert!(plan.contains("DectDoUpdate (critical"), "{plan}");
        assert!(plan.contains("Improved stability"), "{plan}");
        assert!(plan.contains("(valid for 300 s)"), "{plan}");
        assert!(plan.contains("fritz telephony update 1 --token "), "{plan}");
        assert_eq!(setup.sent(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn installs_the_update_and_waits_until_the_handset_runs_it() {
        let setup = Setup::offered(4, false).await;
        let output = setup.update("5s").await;
        let report: serde_json::Value = serde_json::from_str(&success(&output)).unwrap();
        assert_eq!(report["outcome"], "updated", "{report}");
        assert_eq!(report["offered"], "5.39", "{report}");
        assert_eq!(report["update_result"], "succeeded", "{report}");
        let progress = stderr(&output);
        for state in ["accepted: ", "installing: ", "updated: "] {
            assert!(progress.contains(state), "{progress}");
        }
        assert_eq!(setup.sent(), 1);
        let events = setup.events();
        assert_eq!(events.first().unwrap(), "planned", "{events:?}");
        assert_eq!(events.last().unwrap(), "update_finished", "{events:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sends_without_waiting() {
        let setup = Setup::offered(4, false).await;
        let token = setup.plan().await;
        let args = ["--output", "text", "--token", &token, "--no-wait"];
        let text = success(&setup.run(&args, "1").await);
        assert!(text.contains("accepted: "), "{text}");
        assert!(!text.contains("updated: "), "{text}");
        assert_eq!(setup.sent(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fails_when_the_handset_reports_a_failure() {
        let setup = Setup::offered(2, true).await;
        let output = setup.update("5s").await;
        let error = failure(&output);
        assert!(error.contains("update of the handset failed"), "{error}");
        let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
        assert_eq!(report["outcome"], "failed", "{report}");
        assert_eq!(setup.sent(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fails_when_the_handset_is_not_done_in_time() {
        let setup = Setup::offered(u32::MAX, false).await;
        let output = setup.update("100ms").await;
        failure(&output);
        let report: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
        assert_eq!(report["outcome"], "timeout", "{report}");
        assert_eq!(setup.sent(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refuses_without_an_offer() {
        let setup = Setup::new().await;
        let error = failure(&setup.run(&[], "1").await);
        assert!(error.contains("no update"), "{error}");
        assert_eq!(setup.sent(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn needs_the_permit_and_the_token() {
        let setup = Setup::offered(1, false).await;
        let error = failure(&setup.run(&[], "0").await);
        assert!(error.contains("FRITZ_ALLOW_CRITICAL=1"), "{error}");
        let error = failure(&setup.run(&["--no-wait"], "1").await);
        assert!(error.contains("--token"), "{error}");
        let error = failure(&setup.run(&["--token", "t"], "1").await);
        assert!(error.contains("token"), "{error}");
        assert_eq!(setup.sent(), 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_the_internet_access_and_the_access_profiles() {
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../fritz-sim/fixtures/fritzbox-7690/8.51"
    );
    let fixture = fritz_sim::Fixture::load(fixture).unwrap();
    let sim = fritz_sim::Sim::start(fixture).await.unwrap();
    let password = Some(fritz_sim::PASSWORD);
    let json =
        |output: &Output| -> serde_json::Value { serde_json::from_str(&success(output)).unwrap() };

    let args = [
        "-o",
        "json",
        "hosts",
        "--mac",
        "AA:BB:CC:00:00:15",
        "--access",
    ];
    let host = json(&run(&sim, &args, password).await);
    assert_eq!(host["access"]["internet"], "denied", "{host}");
    assert_eq!(host["access"]["blocked"], true, "{host}");
    assert_eq!(host["access"]["profile"]["name"], "name-2", "{host}");
    let args = ["-o", "text", "hosts", "device-16", "--access"];
    let text = success(&run(&sim, &args, password).await);
    assert!(text.contains("\nInternet           denied\n"), "{text}");
    assert!(text.contains("\nBlocked            yes\n"), "{text}");
    assert!(
        text.contains("\nProfile            name-2 (filtprof7361)\n"),
        "{text}"
    );
    let text = success(&run(&sim, &["-o", "text", "hosts", "device-16"], password).await);
    assert!(!text.contains("Profile"), "{text}");

    let error = failure(&run(&sim, &["hosts", "--access"], password).await);
    assert!(error.contains("--access"), "{error}");
    let error = failure(&run(&sim, &["hosts", "device-121", "--access"], password).await);
    assert!(
        error.contains("2 hosts are named \"device-121\", give one by --mac or --ip"),
        "{error}"
    );

    let profiles = json(&run(&sim, &["-o", "json", "profiles"], password).await);
    assert_eq!(profiles.as_array().unwrap().len(), 5, "{profiles}");
    assert_eq!(profiles[3]["name"], "name-2", "{profiles}");
    let text = success(&run(&sim, &["-o", "text", "profiles"], password).await);
    assert!(text.starts_with("ID "), "{text}");
    assert!(text.contains("filtprof7361  name-2"), "{text}");

    sim.inject(Injection::fault(
        "X_AVM-DE_HostFilter1",
        "GetFilterProfiles",
        606,
    ));
    let error = failure(&run(&sim, &["profiles"], password).await);
    assert!(
        error.contains("the device has no access profiles, or the user may not read them"),
        "{error}"
    );
    sim.clear_injections();
    sim.inject(Injection::truncate(
        "X_AVM-DE_HostFilter1",
        "GetFilterProfiles",
    ));
    let error = failure(&run(&sim, &["profiles"], password).await);
    assert!(error.contains("cannot read the access profiles"), "{error}");
    let error = failure(&run(&sim, &args, password).await);
    assert!(
        error.contains("cannot read the internet access of the host"),
        "{error}"
    );
}

/// `fritz fixture record` and `fritz fixture compare`.
mod scenario {
    use fritz_core::identity::Identity;

    use super::*;

    const SCENARIO: &str = r#"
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

    /// A configuration that allows changes to the device of the fixture,
    /// a scenario and a state directory.
    struct Setup {
        dir: tempfile::TempDir,
    }

    impl Setup {
        fn new() -> Self {
            let setup = Self {
                dir: tempfile::tempdir().unwrap(),
            };
            let identity =
                Identity::of("uuid:00000000-0000-4000-8000-000000000001", "AABBCC000001");
            let config = format!("[write]\nallow = [\"{identity}\"]\n");
            std::fs::write(setup.path("config.toml"), config).unwrap();
            std::fs::write(setup.path("scenario.toml"), SCENARIO).unwrap();
            setup
        }

        fn path(&self, name: &str) -> String {
            self.dir.path().join(name).display().to_string()
        }

        /// Runs `fritz` with the password, the configuration, the state
        /// directory and the variables.
        async fn run(&self, args: &[&str], vars: &[(&str, &str)]) -> Output {
            let mut env = vec![
                ("FRITZ_PASSWORD".to_owned(), fritz_sim::PASSWORD.to_owned()),
                ("FRITZ_CONFIG".to_owned(), self.path("config.toml")),
                ("FRITZ_STATE_DIR".to_owned(), self.path("state")),
            ];
            env.extend(vars.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())));
            fritz_blocking(strings(args), env, "").await
        }

        /// Records the scenario against a new simulator into `out`.
        async fn record(&self, out: &str, vars: &[(&str, &str)]) -> Output {
            let fixture = fritz_sim::Fixture::load(FIXTURE).unwrap();
            let sim = fritz_sim::Sim::start(fixture).await.unwrap();
            let (scenario, out) = (self.path("scenario.toml"), self.path(out));
            let args = [
                "--host",
                sim.url().as_str(),
                "--user",
                fritz_sim::USERNAME,
                "fixture",
                "record",
                &scenario,
                "--out",
                &out,
            ];
            self.run(&args, vars).await
        }

        async fn compare(&self, output: &str) -> Output {
            let (a, b) = (self.path("a.json"), self.path("b.json"));
            self.run(&["-o", output, "fixture", "compare", &a, &b], &[])
                .await
        }

        /// Changes the transcript `b.json`.
        fn edit(&self, change: impl FnOnce(&mut serde_json::Value)) {
            let path = self.path("b.json");
            let text = std::fs::read_to_string(&path).unwrap();
            let mut json: serde_json::Value = serde_json::from_str(&text).unwrap();
            change(&mut json);
            std::fs::write(&path, json.to_string()).unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn records_and_compares_runs() {
        let setup = Setup::new();
        let write = [("FRITZ_ALLOW_WRITE", "1")];
        let recorded = setup.record("a.json", &write).await;
        let printed = success(&recorded);
        assert!(
            printed.starts_with("recorded 4 steps of \"guest network on\" from FRITZ!Box 7690 "),
            "{printed}"
        );
        let progress = stderr(&recorded);
        assert!(
            progress
                .contains("step 2/4 change WLANConfiguration3:SetEnable NewEnable=1: outputs ("),
            "{progress}"
        );
        assert!(
            progress.contains("step 3/4 wait 10ms: waited ("),
            "{progress}"
        );
        success(&setup.record("b.json", &write).await);

        let same = success(&setup.compare("text").await);
        assert_eq!(same, "no differences\n");

        setup.edit(|json| {
            json["steps"][3]["outcome"]["outputs"]["NewEnable"] = "0".into();
            json["steps"][1]["elapsed_ms"] = 100_000.into();
        });
        let output = setup.compare("text").await;
        assert_eq!(output.status.code(), Some(1));
        let text = stdout(&output);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "step 4: read WLANConfiguration3:GetInfo: NewEnable: \"1\" vs \"0\""
        );
        assert!(
            lines[1].starts_with(
                "note: step 2: change WLANConfiguration3:SetEnable NewEnable=1: took "
            ),
            "{text}"
        );
        assert!(lines[1].ends_with(" vs 100000 ms"), "{text}");
        assert_eq!(lines[2..], ["1 difference"]);

        setup.edit(|json| {
            json["steps"][0]["outcome"]["outputs"]["NewSSID"] = "other".into();
        });
        let output = setup.compare("json").await;
        assert_eq!(output.status.code(), Some(1));
        let json: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
        assert_eq!(json["equal"], false);
        assert_eq!(json["differences"][0]["step"], 1);
        assert_eq!(json["differences"].as_array().unwrap().len(), 2);
        let text = stdout(&setup.compare("text").await);
        assert!(text.ends_with("\n2 differences\n"), "{text}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refuses_changes_without_the_permit() {
        let setup = Setup::new();
        let error = failure(&setup.record("a.json", &[]).await);
        assert!(
            error.contains("step 2 (change WLANConfiguration3:SetEnable NewEnable=1) is refused"),
            "{error}"
        );
        assert!(error.contains("FRITZ_ALLOW_WRITE=1"), "{error}");
        assert!(!setup.dir.path().join("a.json").exists());
    }

    #[test]
    fn needs_a_scenario_and_transcripts() {
        let setup = Setup::new();
        let missing = setup.path("missing.toml");
        let out = setup.path("a.json");
        let args = ["fixture", "record", &missing, "--out", &out];
        let error = failure(&fritz(&args));
        assert!(error.contains("cannot load the scenario"), "{error}");

        let scenario = setup.path("scenario.toml");
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("transcript.json");
        let inside = inside.display().to_string();
        let args = ["fixture", "record", &scenario, "--out", &inside];
        let error = failure(&fritz(&args));
        assert!(error.contains("inside the git repository"), "{error}");

        // Below a file: no directory can be created there.
        let nowhere = format!("{scenario}/transcript.json");
        let args = ["fixture", "record", &scenario, "--out", &nowhere];
        let error = failure(&fritz(&args));
        assert!(error.contains("cannot create the directory"), "{error}");

        let args = ["fixture", "compare", &out, &out];
        let error = failure(&fritz(&args));
        assert!(error.contains("cannot load"), "{error}");
    }
}
