//! `fritz telephony update`: installs the firmware update the device offers
//! for a DECT handset and waits until the handset runs it.

use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::bail;
use clap::Args;
use fritz_core::change::handset::{HandsetPlan, HandsetReport, State};
use fritz_core::change::reboot::Wait;

use crate::change::{StateDir, changer};
use crate::context::Context;
use crate::output::{Format, show};
use crate::reboot::parse_duration;
use crate::status::{clean, pairs, yes_no};
use crate::update::clock;

#[derive(Debug, Args)]
pub(crate) struct HandsetArgs {
    /// The ID of the handset, as `fritz telephony` lists it.
    id: String,
    #[command(flatten)]
    state: StateDir,
    /// Start the update with the token of the plan. Without it, only shows
    /// the plan and issues the token. The update is only sent while the
    /// device offers the version of the plan.
    #[arg(long)]
    token: Option<String>,
    /// Do not wait until the handset runs the new version; only send the
    /// update.
    #[arg(long, requires = "token")]
    no_wait: bool,
    /// The time between two reads while waiting, like `10s`.
    #[arg(long, requires = "token", conflicts_with = "no_wait", default_value = "10s", value_parser = parse_duration)]
    interval: Duration,
    /// The longest time to wait, like `10m`, at most `1h`.
    #[arg(long, requires = "token", conflicts_with = "no_wait", default_value = "10m", value_parser = parse_duration)]
    budget: Duration,
}

/// Runs `fritz telephony update`. Prints progress with the time since the
/// update was sent to `progress`, and fails unless the handset installed
/// the update, or, with `--no-wait`, the device accepted it.
pub(crate) async fn run(
    context: &Context,
    args: HandsetArgs,
    format: Format,
    out: &mut impl Write,
    progress: &mut impl Write,
) -> anyhow::Result<()> {
    let mut changer = changer(context, args.state).await?;
    let Some(token) = args.token else {
        let plan = changer.plan_handset_update(&args.id).await?;
        return show(&plan, format, out, plan_text);
    };
    let start = Instant::now();
    let update = changer.handset_update(&token, &args.id).await?;
    let outcome = update.report().outcome;
    let _ = writeln!(
        progress,
        "{} {outcome}: {}",
        clock(start),
        outcome.meaning()
    );
    let report = if args.no_wait {
        update.report().clone()
    } else {
        let wait = Wait {
            interval: args.interval,
            budget: args.budget,
        };
        changer
            .wait_handset_update(&update, wait, |state| {
                // Progress only; a closed stderr does not stop the wait.
                let _ = writeln!(progress, "{} {state}: {}", clock(start), state.meaning());
            })
            .await
    };
    show(&report, format, out, |r, out| pairs(&report_pairs(r), out))?;
    match report.outcome {
        State::Updated => Ok(()),
        State::Accepted if args.no_wait => Ok(()),
        outcome => bail!("{}", outcome.meaning()),
    }
}

/// The plan, with the release notes of the offered version below it.
fn plan_text(plan: &HandsetPlan, out: &mut impl Write) -> anyhow::Result<()> {
    pairs(&plan_pairs(plan), out)?;
    let notes = plan.notes.iter();
    for line in notes.flat_map(|n| std::iter::once("").chain(n.lines())) {
        writeln!(out, "{}", clean(line))?;
    }
    Ok(())
}

fn plan_pairs(plan: &HandsetPlan) -> Vec<(&'static str, Option<String>)> {
    let id = plan.handset.id.clone().unwrap_or_default();
    vec![
        ("device", Some(plan.device.to_string())),
        ("handset", Some(id.clone())),
        ("name", plan.handset.name.clone()),
        ("model", plan.handset.model.clone()),
        ("offered", Some(plan.offered.clone())),
        (
            "action",
            Some(format!("X_AVM-DE_Dect1 DectDoUpdate ({})", plan.class)),
        ),
        ("warning", Some(plan.warning.to_owned())),
        (
            "token",
            Some(format!("{} (valid for {} s)", plan.token, plan.expires_in)),
        ),
        (
            "apply",
            Some(format!(
                "fritz telephony update {id} --token {}",
                plan.token
            )),
        ),
    ]
}

fn report_pairs(report: &HandsetReport) -> Vec<(&'static str, Option<String>)> {
    let outcome = format!("{}: {}", report.outcome, report.outcome.meaning());
    let phases = report
        .phases
        .iter()
        .map(|p| format!("{} after {} s", p.state, p.after))
        .collect::<Vec<_>>()
        .join(", ");
    vec![
        ("device", Some(report.device.to_string())),
        ("handset", Some(report.id.clone())),
        ("name", report.name.clone()),
        ("model", report.model.clone()),
        ("outcome", Some(outcome)),
        ("offered", Some(report.offered.clone())),
        ("update offered", report.update_available.map(yes_no)),
        ("last update", report.update_result.clone()),
        ("waited", report.waited.map(|s| format!("{s} s"))),
        ("phases", Some(phases).filter(|p| !p.is_empty())),
        ("error", report.error.clone()),
    ]
}
