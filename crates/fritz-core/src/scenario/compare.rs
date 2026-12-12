//! Compares two [transcripts](super::Transcript) step by step.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;

use super::{Entry, Outcome, Transcript};

/// How much slower one run of a step has to be than the other, and by how
/// many milliseconds at least, to be noted.
const SLOWER: (u64, u64) = (3, 1000);

/// A difference, or a note, about a step or the whole transcripts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The number of the step, from 1, if it is about one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<usize>,
    pub message: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.step {
            Some(step) => write!(f, "step {step}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

/// The differences of two transcripts, and notes that are no differences,
/// like another device or a step that took much longer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Comparison {
    /// Whether there are no differences.
    pub equal: bool,
    pub differences: Vec<Finding>,
    pub notes: Vec<Finding>,
}

impl Comparison {
    fn differ(&mut self, step: Option<usize>, message: String) {
        self.differences.push(Finding { step, message });
    }

    fn note(&mut self, step: Option<usize>, message: String) {
        self.notes.push(Finding { step, message });
    }
}

/// Compares two transcripts: the same scenario name, the same steps, and
/// for each the same kind
/// of outcome, the same fault code or error class, the same output names,
/// and the same values except those of the outputs either transcript
/// ignores. Stops at the first step that is another step, or if the number
/// of steps differs. Another device, or a step that took at least three times and
/// one second longer, is a note.
pub fn compare(a: &Transcript, b: &Transcript) -> Comparison {
    let mut comparison = Comparison::default();
    if a.scenario != b.scenario {
        let message = format!("scenario {:?} vs {:?}", a.scenario, b.scenario);
        comparison.differ(None, message);
    }
    if a.device != b.device {
        comparison.note(None, format!("device: {} vs {}", a.device, b.device));
    }
    let ignore: BTreeSet<&str> = a
        .ignore
        .iter()
        .chain(&b.ignore)
        .map(String::as_str)
        .collect();
    if a.steps.len() == b.steps.len() {
        for (i, (x, y)) in a.steps.iter().zip(&b.steps).enumerate() {
            if !step(&mut comparison, i + 1, x, y, &ignore) {
                break;
            }
        }
    } else {
        let message = format!("{} steps vs {}", a.steps.len(), b.steps.len());
        comparison.differ(None, message);
    }
    comparison.equal = comparison.differences.is_empty();
    comparison
}

/// Compares a step; `false` if the steps themselves differ.
fn step(
    comparison: &mut Comparison,
    number: usize,
    a: &Entry,
    b: &Entry,
    ignore: &BTreeSet<&str>,
) -> bool {
    let number = Some(number);
    if a.step != b.step {
        comparison.differ(number, format!("{} vs {}", a.step, b.step));
        return false;
    }
    match (&a.outcome, &b.outcome) {
        (Outcome::Outputs { outputs: x }, Outcome::Outputs { outputs: y }) => {
            for message in outputs(x, y, ignore) {
                comparison.differ(number, format!("{}: {message}", a.step));
            }
        }
        (x, y) if x.summary() != y.summary() => {
            let message = format!("{}: {} vs {}", a.step, x.summary(), y.summary());
            comparison.differ(number, message);
        }
        _ => {}
    }
    let (fast, slow) = (
        a.elapsed_ms.min(b.elapsed_ms),
        a.elapsed_ms.max(b.elapsed_ms),
    );
    if slow > fast.saturating_mul(SLOWER.0) && slow - fast > SLOWER.1 {
        let message = format!(
            "{}: took {} ms vs {} ms",
            a.step, a.elapsed_ms, b.elapsed_ms
        );
        comparison.note(number, message);
    }
    true
}

/// The differences of two sets of outputs. A name in `ignore` matches an
/// output of that name, and side effects of it, like `GetInfo.NewUpTime`.
fn outputs(
    a: &BTreeMap<String, String>,
    b: &BTreeMap<String, String>,
    ignore: &BTreeSet<&str>,
) -> Vec<String> {
    let ignored = |name: &str| {
        ignore.contains(name)
            || name
                .rsplit_once('.')
                .is_some_and(|(_, last)| ignore.contains(last))
    };
    let names: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    names
        .into_iter()
        .filter_map(|name| match (a.get(name), b.get(name)) {
            (Some(_), None) => Some(format!("{name} only in the first")),
            (None, Some(_)) => Some(format!("{name} only in the second")),
            (Some(x), Some(y)) if x != y && !ignored(name) => {
                Some(format!("{name}: {x:?} vs {y:?}"))
            }
            _ => None,
        })
        .collect()
}
