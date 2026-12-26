//! `fritz firmware update`: installs the firmware update the device offers
//! and waits until it runs it.

use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::bail;
use clap::Args;
use fritz_core::change::reboot::Wait;
use fritz_core::change::update::{State, UpdatePlan, UpdateReport};

use crate::change::{StateDir, changer};
use crate::context::Context;
use crate::output::{Format, show};
use crate::reboot::parse_duration;
use crate::status::{duration, pairs, provider_updates};

#[derive(Debug, Args)]
pub(crate) struct UpdateArgs {
    #[command(flatten)]
    state: StateDir,
    /// Start the update with the token of the plan. Without it, only shows
    /// the plan and issues the token.
    #[arg(long, requires = "expect")]
    token: Option<String>,
    /// The version the plan showed, like `8.51`. The update is only sent
    /// while the device offers exactly this version.
    #[arg(long, requires = "token")]
    expect: Option<String>,
    /// Do not wait until the device runs the new version; only send the
    /// update.
    #[arg(long, requires = "token")]
    no_wait: bool,
    /// The time between two reads while waiting, like `10s`.
    #[arg(long, requires = "token", conflicts_with = "no_wait", default_value = "10s", value_parser = parse_duration)]
    interval: Duration,
    /// The longest time to wait, like `30m`, at most `1h`.
    #[arg(long, requires = "token", conflicts_with = "no_wait", default_value = "30m", value_parser = parse_duration)]
    budget: Duration,
}

/// Runs `fritz firmware update`. Prints progress with the time since the
/// update was sent to `progress`, and fails unless the device runs the new
/// version, or, with `--no-wait`, accepted the update.
pub(crate) async fn run(
    context: &Context,
    args: UpdateArgs,
    format: Format,
    out: &mut impl Write,
    progress: &mut impl Write,
) -> anyhow::Result<()> {
    let mut changer = changer(context, args.state).await?;
    let (Some(token), Some(expect)) = (args.token, args.expect) else {
        let plan = changer.plan_update().await?;
        return show(&plan, format, out, |p, out| pairs(&plan_pairs(p), out));
    };
    let start = Instant::now();
    let update = changer.update(&token, &expect).await?;
    let outcome = update.report().outcome;
    let _ = writeln!(
        progress,
        "{} {outcome}: {}",
        clock(start),
        outcome.meaning()
    );
    // After an unknown answer, waiting tells whether the update arrived.
    let report = if args.no_wait || !matches!(outcome, State::Accepted | State::Unknown) {
        update.report().clone()
    } else {
        let wait = Wait {
            interval: args.interval,
            budget: args.budget,
        };
        changer
            .wait_update(&update, wait, |state| {
                // Progress only; a closed stderr does not stop the wait.
                let _ = writeln!(progress, "{} {state}: {}", clock(start), state.meaning());
            })
            .await?
    };
    show(&report, format, out, |r, out| pairs(&report_pairs(r), out))?;
    match report.outcome {
        State::Updated => Ok(()),
        State::Accepted if args.no_wait => Ok(()),
        outcome => bail!("{}", outcome.meaning()),
    }
}

/// The time since `start`, like `02:15`.
pub(crate) fn clock(start: Instant) -> String {
    let seconds = start.elapsed().as_secs();
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

fn plan_pairs(plan: &UpdatePlan) -> Vec<(&'static str, Option<String>)> {
    vec![
        ("device", Some(plan.device.to_string())),
        ("model", plan.model.clone()),
        ("name", plan.name.clone()),
        ("installed", plan.installed.clone()),
        ("offered", Some(plan.offered.clone())),
        ("build type", plan.build_type.clone()),
        ("info", plan.info_url.clone()),
        ("update state", plan.update_state.clone()),
        ("automatic updates", plan.auto_update.clone()),
        (
            "provider updates",
            plan.provider_updates.map(provider_updates),
        ),
        ("uptime", plan.uptime.map(duration)),
        (
            "action",
            Some(format!("UserInterface1 X_AVM-DE_DoUpdate ({})", plan.class)),
        ),
        ("warning", Some(plan.warning.to_owned())),
        ("before", Some(plan.preconditions.join("; "))),
        (
            "token",
            Some(format!("{} (valid for {} s)", plan.token, plan.expires_in)),
        ),
        (
            "apply",
            Some(format!(
                "fritz firmware update --token {} --expect {}",
                plan.token, plan.offered
            )),
        ),
    ]
}

fn report_pairs(report: &UpdateReport) -> Vec<(&'static str, Option<String>)> {
    let outcome = format!("{}: {}", report.outcome, report.outcome.meaning());
    let phases = report
        .phases
        .iter()
        .map(|p| format!("{} after {} s", p.state, p.after))
        .collect::<Vec<_>>()
        .join(", ");
    vec![
        ("device", Some(report.device.to_string())),
        ("outcome", Some(outcome)),
        ("installed before", report.installed_before.clone()),
        ("offered", Some(report.offered.clone())),
        ("installed", report.installed.clone()),
        ("update state", report.update_state.clone()),
        ("last update", report.last_update_result.clone()),
        ("uptime before", report.uptime_before.map(duration)),
        ("uptime", report.uptime.map(duration)),
        ("waited", report.waited.map(|s| format!("{s} s"))),
        ("phases", Some(phases).filter(|p| !p.is_empty())),
        ("error", report.error.clone()),
    ]
}
