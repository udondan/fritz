//! `fritz firmware notes`: the release notes of FRITZ!OS for the model of the
//! device, from the server of the vendor.
//!
//! Only this command and the tool `fritz_firmware_notes` ask that server.
//! The request tells it the model and the language, in the path of the file,
//! and nothing else. The notes are untrusted text.

use std::io::Write;
use std::time::Duration;

use anyhow::{Context as _, bail};
use clap::{Args, ValueEnum};
use fritz_core::firmware::{self, State};
use fritz_core::read::Reader;
use fritz_core::release_notes::{self, HOST, Release, Selection};
use reqwest::Url;
use reqwest::redirect::Policy;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

use crate::context::Context;
use crate::output::{Format, show};
use crate::status::{self, clean};
use crate::web::{self, TIMEOUT};

/// Replaces the server of the vendor, for tests. Plain HTTP is only allowed
/// to loopback addresses.
const ENV_NOTES_URL: &str = "FRITZ_NOTES_URL";

/// The most bytes of a file with release notes. The largest one seen has
/// 150 kB.
const MAX_SIZE: usize = 1024 * 1024;

#[derive(Debug, Args)]
pub(crate) struct NotesArgs {
    /// Only this version, like 8.51. Without it, the versions after the
    /// installed one up to the offered one, or the installed version if the
    /// device offers no update.
    version: Option<String>,
    /// All versions in the release notes.
    #[arg(long, conflicts_with = "version")]
    all: bool,
    /// Only list the versions in the release notes.
    #[arg(long, conflicts_with_all = ["version", "all"])]
    list: bool,
    /// The language. Without it German if `LC_ALL`, `LC_MESSAGES` or `LANG`
    /// or else the operating system is set to German, and English otherwise.
    #[arg(long, value_enum)]
    lang: Option<Language>,
}

/// The languages of the release notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub(crate) enum Language {
    De,
    En,
}

impl Language {
    fn code(self) -> &'static str {
        match self {
            Self::De => "de",
            Self::En => "en",
        }
    }

    /// The language of the system: that of the first variable with a value,
    /// in the order of POSIX, or `preferred`, the setting of the operating
    /// system, if that names no language, like `C.UTF-8`.
    fn system(
        variable: impl Fn(&str) -> Option<String>,
        preferred: impl FnOnce() -> Option<String>,
    ) -> Self {
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(variable)
            .find(|value| !value.is_empty());
        let language = |locale: &str| {
            let language = locale.split(['_', '-', '.', '@']).next();
            language.unwrap_or_default().to_owned()
        };
        let named = locale.map(|l| language(&l));
        let named = named.filter(|l| l != "C" && l != "POSIX");
        match named.or_else(|| preferred().map(|l| language(&l))) {
            Some(language) if language == "de" => Self::De,
            _ => Self::En,
        }
    }
}

/// What to show of the release notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Show {
    /// What the device installs next, or runs.
    Current,
    Version(String),
    All,
    /// The versions without their notes.
    List,
}

/// The release notes of a device.
#[derive(Debug, Serialize)]
pub(crate) struct Notes {
    model: String,
    installed: Option<String>,
    /// The version the device offers as an update.
    offered: Option<String>,
    language: Language,
    url: String,
    /// The newest version first.
    releases: Vec<Entry>,
}

#[derive(Debug, Serialize)]
struct Entry {
    version: String,
    /// The notes; left out in a list of the versions.
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

/// Where the release notes of a device are, and its versions.
#[derive(Debug)]
pub(crate) struct Source {
    model: String,
    installed: Option<String>,
    offered: Option<String>,
    info_url: Option<String>,
}

impl Source {
    /// Reads the model and the versions, without asking the vendor.
    pub(crate) async fn read(reader: &mut Reader) -> anyhow::Result<Self> {
        let firmware = firmware::firmware(reader).await;
        let firmware = firmware.context("cannot read the firmware")?;
        let available = firmware.state == State::Available;
        let model = reader.description().device.model_name.clone();
        Ok(Self {
            model: model.context("the device does not report its model")?,
            installed: firmware.installed,
            offered: firmware.offered.filter(|_| available),
            info_url: firmware.info_url,
        })
    }

    /// Asks the vendor for the release notes, in the language of the system
    /// if none is given.
    pub(crate) async fn notes(
        self,
        show: &Show,
        language: Option<Language>,
    ) -> anyhow::Result<Notes> {
        let language = language.unwrap_or_else(|| {
            Language::system(|name| std::env::var(name).ok(), sys_locale::get_locale)
        });
        let given = std::env::var(ENV_NOTES_URL).ok();
        let server = web::url(ENV_NOTES_URL, given.as_deref(), &format!("https://{HOST}"))?;
        self.notes_from(&server, show, language, TIMEOUT).await
    }

    async fn notes_from(
        self,
        server: &Url,
        show: &Show,
        language: Language,
        timeout: Duration,
    ) -> anyhow::Result<Notes> {
        let path = release_notes::path(&self.model, self.info_url.as_deref(), language.code());
        let path = path.with_context(|| {
            let model = clean(&self.model);
            format!("cannot tell where the release notes of the model `{model}` are")
        })?;
        // Unlike `join`, this never changes the host.
        let mut url = server.clone();
        url.set_path(&path);
        let releases = release_notes::parse(&fetch(&url, timeout).await?);
        let selection = match show {
            Show::Current => Selection::Current {
                installed: self.installed.as_deref(),
                offered: self.offered.as_deref(),
            },
            Show::Version(version) => Selection::Version(version),
            Show::All | Show::List => Selection::All,
        };
        let releases =
            release_notes::select(releases, selection).with_context(|| format!("read {url}"))?;
        let list = *show == Show::List;
        let entry = |release: Release| Entry {
            version: release.version,
            text: (!list).then_some(release.text),
        };
        Ok(Notes {
            model: self.model,
            installed: self.installed,
            offered: self.offered,
            language,
            url: url.into(),
            releases: releases.into_iter().map(entry).collect(),
        })
    }
}

/// Prints the release notes.
pub(crate) async fn run(
    context: &Context,
    args: NotesArgs,
    format: Format,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let what = match args.version {
        Some(version) => Show::Version(version),
        None if args.all => Show::All,
        None if args.list => Show::List,
        None => Show::Current,
    };
    let source = Source::read(&mut status::reader(context).await?).await?;
    let notes = source.notes(&what, args.lang).await?;
    show(&notes, format, out, text)
}

/// The notes as the vendor wrote them, or only the versions, and their
/// source.
fn text(notes: &Notes, out: &mut impl Write) -> anyhow::Result<()> {
    let is = |version: &str, other: Option<&String>| {
        other.is_some_and(|o| fritz_core::change::update::same_version(version, o))
    };
    for release in &notes.releases {
        let Some(text) = &release.text else {
            let note = if is(&release.version, notes.installed.as_ref()) {
                " (installed)"
            } else if is(&release.version, notes.offered.as_ref()) {
                " (offered)"
            } else {
                ""
            };
            writeln!(out, "{}{note}", release.version)?;
            continue;
        };
        for line in text.lines() {
            writeln!(out, "{}", clean(line))?;
        }
        writeln!(out)?;
    }
    if notes.releases.iter().all(|r| r.text.is_none()) {
        writeln!(out)?;
    }
    writeln!(out, "Source: {}", clean(&notes.url))?;
    Ok(())
}

/// Reads a file with release notes. Follows no redirect, so that only the
/// server of the vendor is asked.
async fn fetch(url: &Url, timeout: Duration) -> anyhow::Result<Vec<u8>> {
    let server = url.host_str().unwrap_or_default();
    let client = web::client(url, timeout, Policy::none())?;
    let response = client.get(url.clone()).send().await;
    let mut response = response.map_err(|e| web::error(server, &e, timeout))?;
    let status = response.status();
    if !status.is_success() {
        bail!("found no release notes at {url}: the server answered with {status}");
    }
    let mut content = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| web::error(server, &e, timeout))?
    {
        content.extend_from_slice(&chunk);
        if content.len() > MAX_SIZE {
            bail!("the release notes at {url} are larger than {MAX_SIZE} bytes");
        }
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::{StatusCode, header};
    use axum::response::{IntoResponse as _, Response};
    use axum::routing::get;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    const PATH: &str = "/fritzbox/fritzbox-7690/deutschland/fritz.os/info_de.txt";

    /// A server with `response` as the German release notes of the 7690,
    /// given after `delay`.
    async fn server(response: fn() -> Response, delay: Duration) -> Url {
        let answer = move || async move {
            tokio::time::sleep(delay).await;
            response()
        };
        let app = Router::new().route(PATH, get(answer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Url::parse(&url).unwrap()
    }

    async fn error(model: &str, response: fn() -> Response, delay: Duration) -> String {
        let source = Source {
            model: model.to_owned(),
            installed: Some("285.08.55".to_owned()),
            offered: None,
            info_url: None,
        };
        let url = server(response, delay).await;
        let timeout = Duration::from_millis(500);
        let notes = source.notes_from(&url, &Show::Current, Language::De, timeout);
        format!("{:#}", notes.await.unwrap_err())
    }

    #[tokio::test]
    async fn tells_what_is_wrong_with_the_answer() {
        let model = "FRITZ!Box 7690";
        let ok = || "# FRITZ!OS 8.50".into_response();
        let missing = error(model, ok, Duration::ZERO).await;
        assert!(missing.contains("do not cover 285.08.55"), "{missing}");
        assert!(missing.contains(PATH), "{missing}");
        let empty = error(model, || "nothing".into_response(), Duration::ZERO).await;
        assert!(empty.contains("found no versions"), "{empty}");
        let large = || vec![b' '; MAX_SIZE + 1].into_response();
        let large = error(model, large, Duration::ZERO).await;
        assert!(large.contains("larger than"), "{large}");
        let moved = || {
            let location = [(header::LOCATION, "http://127.0.0.1:1/")];
            (StatusCode::FOUND, location).into_response()
        };
        let moved = error(model, moved, Duration::ZERO).await;
        assert!(moved.contains("answered with 302"), "{moved}");
        let late = error(model, ok, Duration::from_secs(5)).await;
        assert!(late.contains("did not answer within"), "{late}");
        let other = error("FRITZ!Box 1", ok, Duration::ZERO).await;
        assert!(other.contains("answered with 404"), "{other}");
        let unknown = error("Router", ok, Duration::ZERO).await;
        assert!(unknown.contains("the model `Router`"), "{unknown}");
    }

    #[tokio::test]
    async fn tells_when_the_answer_breaks_off() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/info_de.txt", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).await;
            let head = b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n#";
            stream.write_all(head).await.unwrap();
        });
        let error = fetch(&Url::parse(&url).unwrap(), TIMEOUT).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains("cannot reach 127.0.0.1"), "{error}");
    }

    #[test]
    fn follows_the_language_of_the_system() {
        let (de, en) = (Language::De, Language::En);
        for (variables, preferred, expected) in [
            (&[("LANG", "de_DE.UTF-8")][..], Some("en-US"), de),
            (&[("LANG", "de")], None, de),
            (&[("LANG", "en_US.UTF-8")], Some("de-DE"), en),
            (&[("LANG", "den_CA")], None, en),
            (&[("LANG", "de_DE"), ("LC_ALL", "C")], None, en),
            (&[("LANG", "en_US"), ("LC_MESSAGES", "de_AT")], None, de),
            (&[("LANG", "de_DE"), ("LC_ALL", "")], None, de),
            (&[("LANG", "C.UTF-8")], Some("de-DE"), de),
            (&[("LANG", "POSIX")], Some("en-DE"), en),
            (&[], Some("de"), de),
            (&[], None, en),
        ] {
            let variable = |name: &str| {
                let found = variables.iter().find(|(n, _)| *n == name);
                found.map(|(_, value)| (*value).to_owned())
            };
            let system = Language::system(variable, || preferred.map(str::to_owned));
            assert_eq!(system, expected, "{variables:?} {preferred:?}");
        }
    }

    #[test]
    fn prints_versions_and_notes() {
        let entry = |version: &str, text: Option<&str>| Entry {
            version: version.to_owned(),
            text: text.map(str::to_owned),
        };
        let mut notes = Notes {
            model: "FRITZ!Box 7690".to_owned(),
            installed: Some("285.08.51".to_owned()),
            offered: Some("8.55".to_owned()),
            language: Language::En,
            url: "https://example.com/info_en.txt".to_owned(),
            releases: ["8.55", "8.51", "8.50"].map(|v| entry(v, None)).into(),
        };
        let print = |notes: &Notes| status::tests::text(|out| text(notes, out));
        assert_eq!(
            print(&notes),
            "8.55 (offered)\n8.51 (installed)\n8.50\n\n\
             Source: https://example.com/info_en.txt\n"
        );
        notes.releases = vec![
            entry("8.55", Some("# FRITZ!OS 8.55\n- a\u{1b}[31m")),
            entry("8.51", Some("# FRITZ!OS 8.51\n- b")),
        ];
        assert_eq!(
            print(&notes),
            "# FRITZ!OS 8.55\n- a\u{FFFD}[31m\n\n# FRITZ!OS 8.51\n- b\n\n\
             Source: https://example.com/info_en.txt\n"
        );
    }
}
