//! The release notes of FRITZ!OS: where the vendor publishes them for a
//! model, and the changes of each version in them.
//!
//! The vendor has one text file per model and language, which each release
//! replaces and which keeps the notes of older versions. This module sends
//! nothing: [`path`] names the file, and [`parse`] reads its content. The
//! text is untrusted.

use thiserror::Error;

use crate::change::update::numbers;

/// The server of the vendor with the release notes. [`path`] only names
/// files on it.
pub const HOST: &str = "download.avm.de";

/// The groups of models on the server, by the start of the model name.
const GROUPS: [(&str, &str); 4] = [
    ("fritzbox-", "fritzbox"),
    ("fritzrepeater-", "fritzwlan"),
    ("fritzwlan-repeater-", "fritzwlan"),
    ("fritzpowerline-", "fritzpowerline"),
];

/// The headings of the instructions at the end of the files, which belong
/// to no version.
const INSTRUCTIONS: [&str; 2] = ["Durchführung des Updates", "installing the update"];

/// The most characters of a heading.
const MAX_HEADING: usize = 100;

/// The changes of one version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The version, like `8.55`.
    pub version: String,
    /// The notes with their headings, as the vendor wrote them.
    pub text: String,
}

/// Which versions to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection<'a> {
    /// The versions after the installed one up to the offered one, or the
    /// installed version if the device offers none.
    Current {
        installed: Option<&'a str>,
        offered: Option<&'a str>,
    },
    /// One version, like `8.51` or `285.08.51`.
    Version(&'a str),
    /// All versions.
    All,
}

/// Why there are no notes to show.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Error {
    #[error("`{0}` is not a version like 8.51")]
    NotAVersion(String),
    #[error("the device does not report the installed version")]
    NotInstalled,
    #[error("the release notes do not cover {wanted}, only {}", versions.join(", "))]
    Missing {
        wanted: String,
        versions: Vec<String>,
    },
    #[error("found no versions in the release notes")]
    Empty,
}

/// The path of the release notes on [`HOST`] for a model, like
/// `FRITZ!Box 7690`, in a language, `de` or `en`. Takes the directory from
/// `reported`, the address the device gives, if it names release notes on
/// [`HOST`], and else derives it from the model. `None` for models without a
/// known place.
pub fn path(model: &str, reported: Option<&str>, language: &str) -> Option<String> {
    // An empty part would make `//host/…` of the path, the address of another
    // host.
    let safe = |directory: &String| {
        let plain = |c: char| c.is_ascii_alphanumeric() || "/._-".contains(c);
        let part = |part: &str| !part.is_empty() && !part.contains("..");
        directory.chars().all(plain) && directory.split('/').all(part)
    };
    let derived = || {
        // Some names end with a variant, like `FRITZ!Box 7590 (UI)`.
        let name = model.split(" (").next()?.trim();
        let name = name.replace('!', "").replace(' ', "-").to_lowercase();
        let (_, group) = GROUPS.iter().find(|(start, _)| name.starts_with(start))?;
        Some(format!("{group}/{name}/deutschland/fritz.os"))
    };
    let reported = reported.and_then(directory).map(str::to_owned);
    let directory = reported.filter(safe).or_else(|| derived().filter(safe))?;
    Some(format!("/{directory}/info_{language}.txt"))
}

/// The directory of an address like
/// `http://download.avm.de/fritzbox/…/info_de.txt`; `None` for any other.
fn directory(url: &str) -> Option<&str> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let (host, path) = rest.split_once('/')?;
    let (directory, file) = path.rsplit_once('/')?;
    let notes = file.starts_with("info_");
    (matches!(scheme, "http" | "https") && host == HOST && notes).then_some(directory)
}

/// The versions in a file with release notes, the newest first. Sections
/// about the same version are joined. Leaves out what belongs to no version:
/// the start of the file and the instructions at its end.
pub fn parse(content: &[u8]) -> Vec<Release> {
    let content = decode(content);
    let lines: Vec<&str> = content.lines().map(str::trim_end).collect();
    let mut sections: Vec<((u32, u32), Vec<&str>)> = Vec::new();
    let mut current = None;
    for (index, line) in lines.iter().copied().enumerate() {
        let empty = |index: Option<usize>| {
            let line = index.and_then(|i| lines.get(i));
            line.is_none_or(|l| l.is_empty() || is_rule(l))
        };
        let alone = empty(index.checked_sub(1)) && empty(Some(index + 1));
        if let Some(version) = heading(line, alone) {
            let known = sections.iter().position(|(v, _)| *v == version);
            current = Some(known.unwrap_or_else(|| {
                sections.push((version, Vec::new()));
                sections.len() - 1
            }));
        } else if is_marked(line) && INSTRUCTIONS.iter().any(|i| line.contains(i)) {
            break;
        }
        if let Some((_, text)) = current.and_then(|c| sections.get_mut(c)) {
            let blank = line.is_empty() || is_rule(line);
            if !blank {
                text.push(line);
            } else if text.last().is_some_and(|l| !l.is_empty()) {
                text.push("");
            }
        }
    }
    sections.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
    sections
        .into_iter()
        .map(|((major, minor), text)| Release {
            version: format!("{major}.{minor:02}"),
            text: text.join("\n").trim_end().to_owned(),
        })
        .collect()
}

/// Selects from the versions of [`parse`].
///
/// # Errors
///
/// If the release notes do not have what is asked for, or it is not a
/// version.
pub fn select(releases: Vec<Release>, selection: Selection) -> Result<Vec<Release>, Error> {
    if releases.is_empty() {
        return Err(Error::Empty);
    }
    let parse = |v: &str| numbers(v).ok_or_else(|| Error::NotAVersion(v.to_owned()));
    let (after, last, wanted) = match selection {
        Selection::All => return Ok(releases),
        Selection::Version(version) => (None, parse(version)?, version),
        Selection::Current { installed, offered } => {
            let installed = installed.ok_or(Error::NotInstalled)?;
            match offered {
                Some(offered) => (Some(parse(installed)?), parse(offered)?, offered),
                None => (None, parse(installed)?, installed),
            }
        }
    };
    let versions = releases.iter().map(|r| r.version.clone()).collect();
    let selected: Vec<Release> = releases
        .into_iter()
        .filter(|r| {
            numbers(&r.version).is_some_and(|v| match after {
                Some(after) => v > after && v <= last,
                None => v == last,
            })
        })
        .collect();
    // Also if there are notes of versions in between: those alone would pass
    // for the notes of the offered version.
    if !selected.iter().any(|r| numbers(&r.version) == Some(last)) {
        return Err(Error::Missing {
            wanted: wanted.to_owned(),
            versions,
        });
    }
    Ok(selected)
}

/// The version of a heading like `# Improvements of FRITZ!OS 8.55`. A line
/// without markup only counts if it stands `alone`.
fn heading(line: &str, alone: bool) -> Option<(u32, u32)> {
    let title = line.trim_matches(|c: char| "#*:".contains(c) || c.is_whitespace());
    let (before, version) = title.rsplit_once("FRITZ!OS")?;
    // Entries start with markup too: `**Fixed** …` or `- …`.
    let entry = before.contains("**") || before.starts_with('-');
    let plain = alone && !before.contains(':');
    if entry || !(is_marked(line) || plain) || title.chars().count() > MAX_HEADING {
        return None;
    }
    numbers(version)
}

fn is_marked(line: &str) -> bool {
    line.starts_with('#') || line.starts_with("**")
}

/// Whether the line only separates sections.
fn is_rule(line: &str) -> bool {
    line.len() >= 3 && line.chars().all(|c| c == '-')
}

/// The text of a file in UTF-8 or, as the vendor writes them, Windows-1252.
fn decode(content: &[u8]) -> String {
    /// The characters from 0x80 to 0x9F, where it differs from Latin-1.
    const HIGH: [char; 32] = [
        '€', '\u{FFFD}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{FFFD}', 'Ž',
        '\u{FFFD}', '\u{FFFD}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ',
        '\u{FFFD}', 'ž', 'Ÿ',
    ];
    if let Ok(text) = std::str::from_utf8(content) {
        return text.to_owned();
    }
    content
        .iter()
        .map(|&byte| match byte {
            0x80..=0x9F => HIGH[usize::from(byte - 0x80)],
            _ => char::from(byte),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "**Achtung:** Nur f\u{fc}r FRITZ!Box 7690 geeignet!\r\n\
        Beachten Sie die Hinweise zur Durchf\u{fc}hrung des Updates.\r\n\
        \r\n\
        Version:        FRITZ!OS 8.55\r\n\
        \r\n\
        **Neue Features:**\r\n\
        ------------\r\n\
        - Vorschau\r\n\
        \r\n\
        # Neue Funktionen in FRITZ!OS 8.50\r\n\
        ------------\r\n\
        ## Internet:\r\n\
        - **NEU** Filter f\u{fc}r Namen [1]\r\n\
        **Behoben** Fehler nach Update auf FRITZ!OS 8.00\r\n\
        \r\n\
        [1] Filter\r\n\
        \r\n\
        Mit FRITZ!OS 8.50 ist es einfach.\r\n\
        Voraussetzung: FRITZ!OS 8.10\r\n\
        und auch ein Repeater mit FRITZ!OS 8.10\r\n\
        \r\n\
        \r\n\
        Weitere Verbesserungen in FRITZ!OS 08.55\r\n\
        \r\n\
        - Sicherheit\r\n\
        \r\n\
        **Neuigkeiten mit FRITZ!OS 8.25:**\r\n\
        - Mesh\r\n\
        # Weitere Verbesserungen im FRITZ!OS\r\n\
        - WLAN\r\n\
        # Weitere Verbesserungen im FRITZ!OS 8.50 \r\n\
        - Telefonie\r\n\
        ------------\r\n\
        **Hinweise zur Durchf\u{fc}hrung des Updates:**\r\n\
        - Datei laden\r\n";

    /// The text in Latin-1, which Windows-1252 extends.
    fn latin1(text: &str) -> Vec<u8> {
        text.chars()
            .map(|c| u8::try_from(u32::from(c)).unwrap())
            .collect()
    }

    fn versions(releases: &[Release]) -> Vec<&str> {
        releases.iter().map(|r| r.version.as_str()).collect()
    }

    #[test]
    fn splits_the_notes_by_version() {
        let releases = parse(&latin1(FILE));
        assert_eq!(versions(&releases), ["8.55", "8.50", "8.25"]);
        assert_eq!(
            releases[0].text,
            "Weitere Verbesserungen in FRITZ!OS 08.55\n\n- Sicherheit"
        );
        assert_eq!(
            releases[1].text,
            "# Neue Funktionen in FRITZ!OS 8.50\n\n\
             ## Internet:\n\
             - **NEU** Filter für Namen [1]\n\
             **Behoben** Fehler nach Update auf FRITZ!OS 8.00\n\n\
             [1] Filter\n\n\
             Mit FRITZ!OS 8.50 ist es einfach.\n\
             Voraussetzung: FRITZ!OS 8.10\n\
             und auch ein Repeater mit FRITZ!OS 8.10\n\n\
             # Weitere Verbesserungen im FRITZ!OS 8.50\n\
             - Telefonie"
        );
        assert_eq!(
            releases[2].text,
            "**Neuigkeiten mit FRITZ!OS 8.25:**\n- Mesh\n\
             # Weitere Verbesserungen im FRITZ!OS\n- WLAN"
        );
        // The same file in UTF-8.
        assert_eq!(parse(FILE.as_bytes()), releases);
        assert_eq!(parse(b"<html>Not found</html>"), Vec::new());
    }

    #[test]
    fn decodes_windows_1252() {
        assert_eq!(decode(b"\x84\xfc\x93 \x80 \x81"), "„ü“ € \u{FFFD}");
    }

    #[test]
    fn selects_versions() {
        let select = |selection| {
            select(parse(&latin1(FILE)), selection)
                .map(|r| versions(&r).join(" "))
                .map_err(|e| e.to_string())
        };
        let current = |installed, offered| Selection::Current { installed, offered };
        for (selection, expected) in [
            (Selection::All, "8.55 8.50 8.25"),
            (Selection::Version("8.50"), "8.50"),
            (Selection::Version("285.08.25"), "8.25"),
            (current(Some("285.08.50"), None), "8.50"),
            (current(Some("285.08.25"), Some("8.55")), "8.55 8.50"),
            (current(Some("285.08.25"), Some("8.50")), "8.50"),
        ] {
            assert_eq!(select(selection).as_deref(), Ok(expected), "{selection:?}");
        }
        let covered = "the release notes do not cover 8.60, only 8.55, 8.50, 8.25";
        for (selection, expected) in [
            (Selection::Version("8.60"), covered),
            (current(Some("285.08.55"), Some("8.60")), covered),
            (current(Some("285.08.25"), Some("8.60")), covered),
            (
                Selection::Version("new"),
                "`new` is not a version like 8.51",
            ),
            (
                current(None, None),
                "the device does not report the installed version",
            ),
        ] {
            let error = select(selection).unwrap_err();
            assert_eq!(error, expected, "{selection:?}");
        }
        assert_eq!(super::select(vec![], Selection::All), Err(Error::Empty));
    }

    #[test]
    fn finds_the_file_of_a_model() {
        for (model, expected) in [
            ("FRITZ!Box 7690", "fritzbox/fritzbox-7690"),
            ("FRITZ!Box 7590 (UI)", "fritzbox/fritzbox-7590"),
            ("FRITZ!Box 6690 Cable", "fritzbox/fritzbox-6690-cable"),
            ("FRITZ!Repeater 2400", "fritzwlan/fritzrepeater-2400"),
            (
                "FRITZ!WLAN Repeater 1750E",
                "fritzwlan/fritzwlan-repeater-1750e",
            ),
            (
                "FRITZ!Powerline 1260E",
                "fritzpowerline/fritzpowerline-1260e",
            ),
        ] {
            assert_eq!(
                path(model, None, "de"),
                Some(format!("/{expected}/deutschland/fritz.os/info_de.txt"))
            );
        }
        for model in ["Router 1", "", "FRITZ!Box ../x", "FRITZ!Box 1?a=b"] {
            assert_eq!(path(model, None, "de"), None, "{model}");
        }
    }

    #[test]
    fn takes_only_addresses_of_the_vendor() {
        let model = "FRITZ!Box 7520";
        let reported = "http://download.avm.de/fritzbox/fritzbox-7520-b/other/fritz.os/info_de.txt";
        assert_eq!(
            path(model, Some(reported), "en").as_deref(),
            Some("/fritzbox/fritzbox-7520-b/other/fritz.os/info_en.txt")
        );
        for other in [
            "http://download.example/fritzbox/fritzbox-7520/info_de.txt",
            "http://download.avm.de@example.com/a/info_de.txt",
            "http://download.avm.de:81/a/info_de.txt",
            "ftp://download.avm.de/a/info_de.txt",
            "http://download.avm.de/a/FRITZ.Box_7520.image",
            "http://download.avm.de",
            "http://download.avm.de//evil.example/info_de.txt",
            "http://download.avm.de/info_de.txt",
            "http://download.avm.de/a/../b/info_de.txt",
            "nothing",
        ] {
            assert_eq!(
                path(model, Some(other), "de").as_deref(),
                Some("/fritzbox/fritzbox-7520/deutschland/fritz.os/info_de.txt"),
                "{other}"
            );
        }
    }
}
