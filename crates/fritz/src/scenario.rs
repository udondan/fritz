//! `fritz fixture record` and `fritz fixture compare`: runs a scenario
//! against a device and records what it answers, and compares two such
//! runs, like one of a real device and one of `fritz-sim`.

use std::io::Write;
use std::path::PathBuf;

use anyhow::Context as _;
use clap::Args;
use fritz_core::scenario::{self, Comparison, Scenario, Transcript};

use crate::change::{StateDir, changer};
use crate::context::Context;
use crate::output::{Format, show};

#[derive(Debug, Args)]
pub(crate) struct RecordArgs {
    /// The scenario, a TOML file with a `name`, the outputs to `ignore` and
    /// the steps, each with `read`, `change` or `wait`.
    scenario: PathBuf,
    /// The file for the transcript, outside a git repository: a transcript
    /// of a real device can be personal.
    #[arg(long)]
    out: PathBuf,
    #[command(flatten)]
    state: StateDir,
}

#[derive(Debug, Args)]
pub(crate) struct CompareArgs {
    /// The first transcript.
    first: PathBuf,
    /// The second transcript.
    second: PathBuf,
}

/// Runs `fritz fixture record`: checks the whole scenario, runs it, prints
/// each step to `progress` and writes the transcript.
pub(crate) async fn record(
    context: &Context,
    args: RecordArgs,
    out: &mut impl Write,
    progress: &mut impl Write,
) -> anyhow::Result<()> {
    let scenario = Scenario::load(&args.scenario)
        .with_context(|| format!("cannot load the scenario {}", args.scenario.display()))?;
    crate::check_outside_git(&args.out)?;
    // Before a change runs, not after. The parent of `a.json` is empty,
    // which needs nothing; `/` has none.
    let dir = args.out.parent().unwrap_or(&args.out);
    std::fs::create_dir_all(dir)
        .with_context(|| format!("cannot create the directory {}", dir.display()))?;
    let mut changer = changer(context, args.state).await?;
    let total = scenario.steps.len();
    let version = env!("CARGO_PKG_VERSION");
    let transcript = scenario::record(&mut changer, &scenario, version, |number, entry| {
        let (step, outcome) = (&entry.step, entry.outcome.summary());
        // Progress only; a closed stderr does not stop the run.
        let _ = writeln!(
            progress,
            "step {number}/{total} {step}: {outcome} ({} ms)",
            entry.elapsed_ms
        );
    })
    .await?;
    transcript.save(&args.out)?;
    writeln!(
        out,
        "recorded {total} steps of {:?} from {} into {}",
        transcript.scenario,
        transcript.device,
        args.out.display()
    )
    .map_err(Into::into)
}

/// Runs `fritz fixture compare`, and returns whether the transcripts are
/// equal.
pub(crate) fn compare(
    args: &CompareArgs,
    format: Format,
    out: &mut impl Write,
) -> anyhow::Result<bool> {
    let load = |path: &PathBuf| {
        Transcript::load(path).with_context(|| format!("cannot load {}", path.display()))
    };
    let comparison = scenario::compare(&load(&args.first)?, &load(&args.second)?);
    show(&comparison, format, out, text)?;
    Ok(comparison.equal)
}

fn text(comparison: &Comparison, out: &mut impl Write) -> anyhow::Result<()> {
    for difference in &comparison.differences {
        writeln!(out, "{difference}")?;
    }
    for note in &comparison.notes {
        writeln!(out, "note: {note}")?;
    }
    match comparison.differences.len() {
        0 => writeln!(out, "no differences")?,
        1 => writeln!(out, "1 difference")?,
        n => writeln!(out, "{n} differences")?,
    }
    Ok(())
}
