//! Waiting for an update: reads only, until the device runs the offered
//! version, reports an error, or the time to wait is over.

use tokio::time::Instant;
use tr064::Client;

use super::super::reboot::{Info, Wait};
use super::super::{Changer, Error, Event, subject};
use super::{
    ACTION, Phase, SERVICE, Sources, State, UPDATE_STATE, Update, UpdateReport, chain,
    report_details, same_version,
};
use crate::generic;
use crate::identity::Identity;

/// What one read while waiting returns.
struct Poll {
    info: Info,
    /// The update state, if `UserInterface:GetInfo` answered.
    update_state: Option<String>,
}

/// What came of one read while waiting.
enum Answer {
    Poll(Poll),
    /// No answer, or none in time.
    Silent,
    /// The device presented another certificate than the pinned one.
    NewCertificate,
}

/// What a read while waiting means.
enum Next {
    /// Read again.
    Wait,
    /// The device restarted: read its firmware.
    Back,
    /// The update failed.
    Failed,
}

/// Where a wait stands.
struct Watch {
    start: Instant,
    deadline: Instant,
    /// Whether the device stopped answering.
    down: bool,
    polls: u64,
    /// The last uptime the device reported: a restart sets it back. The
    /// install itself takes longer than a device that restarted shortly
    /// before the update has been up.
    uptime: Option<u64>,
}

impl Watch {
    /// Sleeps one interval; the time left afterwards, or `None` once the
    /// time to wait is over.
    async fn sleep(&mut self, interval: std::time::Duration) -> Option<std::time::Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        tokio::time::sleep(interval.min(left)).await;
        self.polls += 1;
        // No time left for a poll: one would only time out, like a device
        // that does not answer.
        Some(self.deadline.saturating_duration_since(Instant::now())).filter(|left| !left.is_zero())
    }
}

impl Sources {
    /// One read while waiting: `DeviceInfo:GetInfo`, and the update state
    /// if `UserInterface:GetInfo` answers.
    async fn poll(&self, client: &Client) -> Result<Poll, Error> {
        let info = self.probe.read(client).await?;
        let (service, action) = &self.interface;
        let update_state = match generic::call(client, service, action, &[]).await {
            Ok(out) => out
                .into_iter()
                .find(|(name, _)| name == UPDATE_STATE)
                .map(|(_, value)| value),
            Err(error) => {
                tracing::debug!(error = %chain(&error), "cannot read the update state");
                None
            }
        };
        Ok(Poll { info, update_state })
    }
}

impl Changer {
    /// Waits until an [accepted](State::Accepted) update is done: reads
    /// `DeviceInfo:GetInfo` and the update state every interval until the
    /// device answers with a lower uptime than before, or, if it reports
    /// none, answers again after it stopped, and then reads which version
    /// it runs. A device that presents another certificate than the pinned
    /// one ends the wait at once in [`State::CertificateChanged`], without
    /// reading its version. Calls `progress` with every new state. Never sends the
    /// update again. Also waits after an [unknown](State::Unknown) answer,
    /// since the device may update anyway; a device that does not restart
    /// within the budget ends in [`State::Timeout`] then.
    ///
    /// # Errors
    ///
    /// [`Error::OtherDevice`] if a device with another serial number comes
    /// back.
    pub async fn wait_update(
        &self,
        update: &Update,
        wait: Wait,
        mut progress: impl FnMut(State),
    ) -> Result<UpdateReport, Error> {
        let mut report = update.report.clone();
        if !matches!(report.outcome, State::Accepted | State::Unknown) {
            return Ok(report);
        }
        let start = Instant::now();
        let mut watch = Watch {
            start,
            deadline: start + wait.budget,
            down: false,
            polls: 0,
            uptime: report.uptime_before,
        };
        let mut back = false;
        // After an unknown answer, nothing shows yet that it installs.
        if report.outcome == State::Accepted {
            self.step(update, &mut report, State::Installing, &mut progress);
        }
        while let Some(left) = watch.sleep(wait.interval).await {
            if !back {
                // A poll gets an interval at least: one cut short by the
                // end of the wait would look like a device that is down.
                let limit = left.max(wait.interval);
                let answer = tokio::time::timeout(limit, update.sources.poll(&self.client)).await;
                let poll = match poll_answer(watch.polls, answer, &mut report) {
                    Answer::Poll(poll) => Some(poll),
                    Answer::Silent => None,
                    Answer::NewCertificate => {
                        report.outcome = State::CertificateChanged;
                        self.step(
                            update,
                            &mut report,
                            State::CertificateChanged,
                            &mut progress,
                        );
                        return Ok(self.finish_wait(report, &watch));
                    }
                };
                match self.observe(update, &mut report, &mut watch, poll, &mut progress)? {
                    Next::Wait => continue,
                    Next::Failed => return Ok(self.finish_wait(report, &watch)),
                    Next::Back => back = true,
                }
            }
            // Back: read which version it runs, until that works, within
            // the time to wait.
            let left = watch.deadline.saturating_duration_since(Instant::now());
            let read = tokio::time::timeout(left, self.check_back(update, &mut report)).await;
            if read.unwrap_or(Ok(false))? {
                let outcome = report.outcome;
                self.step(update, &mut report, outcome, &mut progress);
                return Ok(self.finish_wait(report, &watch));
            }
        }
        report.outcome = State::Timeout;
        self.step(update, &mut report, State::Timeout, &mut progress);
        Ok(self.finish_wait(report, &watch))
    }

    /// What one read while waiting means: no answer, a device that still
    /// installs or failed, or one that restarted.
    fn observe(
        &self,
        update: &Update,
        report: &mut UpdateReport,
        watch: &mut Watch,
        poll: Option<Poll>,
        progress: &mut impl FnMut(State),
    ) -> Result<Next, Error> {
        let Some(poll) = poll else {
            if !watch.down {
                watch.down = true;
                self.step(update, report, State::Restarting, progress);
            }
            return Ok(Next::Wait);
        };
        if poll.update_state.is_some() {
            report.update_state.clone_from(&poll.update_state);
        }
        let restarted = poll
            .info
            .uptime
            .zip(watch.uptime)
            .map_or(watch.down, |(now, last)| now < last);
        if restarted {
            self.same_device(update, report, &poll.info)?;
            report.uptime = poll.info.uptime;
            report.error = None;
            return Ok(Next::Back);
        }
        watch.uptime = poll.info.uptime.or(watch.uptime);
        if watch.down {
            // Answers again without a restart, like after a short hiccup.
            watch.down = false;
            self.step(update, report, State::Installing, progress);
        }
        if poll.update_state.as_deref() != Some("Error") {
            return Ok(Next::Wait);
        }
        report.outcome = State::Failed;
        report.error = Some("the update state is Error".to_owned());
        self.step(update, report, State::Failed, progress);
        Ok(Next::Failed)
    }

    /// Records a new state of an update: in the report, the trace, the
    /// audit log, and with `progress`.
    fn step(
        &self,
        update: &Update,
        report: &mut UpdateReport,
        state: State,
        progress: &mut impl FnMut(State),
    ) {
        report.phases.push(Phase {
            state,
            after: update.sent.elapsed().as_secs(),
        });
        tracing::info!(%state, after = ?update.sent.elapsed(), "{}", state.meaning());
        let mut details = report_details(report);
        details.insert("state".to_owned(), state.to_string());
        // Progress only; the outcome is logged at the end.
        let _ = self.log_details(
            Event::UpdateProgress,
            subject(SERVICE, ACTION, &[]),
            None,
            None,
            Some(&details),
        );
        progress(state);
    }

    /// Checks that the device that answers after the restart is the one
    /// the update was sent to: the same identity, and the same model if it
    /// names one.
    fn same_device(
        &self,
        update: &Update,
        report: &mut UpdateReport,
        info: &Info,
    ) -> Result<(), Error> {
        let identity = Identity::of(&update.udn, info.serial.as_deref().unwrap_or_default());
        let error = if identity != report.device {
            tracing::warn!(%identity, "another device answers after the restart");
            Error::OtherDevice(identity)
        } else if let (Some(before), Some(after)) = (&update.model, &info.model)
            && before != after
        {
            tracing::warn!(before, after, "another model answers after the restart");
            Error::OtherModel {
                before: before.clone(),
                after: after.clone(),
            }
        } else {
            return Ok(());
        };
        report.outcome = State::Failed;
        report.error = Some(error.to_string());
        self.finish(report);
        Err(error)
    }

    /// Reads the firmware once the device is back, and sets the outcome.
    /// `false` if it cannot be read yet.
    async fn check_back(&self, update: &Update, report: &mut UpdateReport) -> Result<bool, Error> {
        let (info, firmware) = match update.sources.firmware(&self.client).await {
            Ok(read) => read,
            Err(error) => {
                tracing::debug!(error = %chain(&error), "back, but cannot read the firmware yet");
                report.error = Some(chain(&error));
                return Ok(false);
            }
        };
        // The device that answers may have changed since the last poll.
        self.same_device(update, report, &info)?;
        report.uptime = info.uptime.or(report.uptime);
        report.installed.clone_from(&firmware.installed);
        report.update_state.clone_from(&firmware.update_state);
        report
            .last_update_result
            .clone_from(&firmware.last_update_result);
        report.error = None;
        let updated = firmware
            .installed
            .as_deref()
            .is_some_and(|installed| same_version(installed, &report.offered));
        report.outcome = if updated {
            State::Updated
        } else {
            State::NotUpdated
        };
        let details = report_details(report);
        tracing::info!(?details, "{}", report.outcome.meaning());
        Ok(true)
    }

    /// Ends the wait: sets the time waited and logs the outcome.
    fn finish_wait(&self, mut report: UpdateReport, watch: &Watch) -> UpdateReport {
        report.waited = Some(watch.start.elapsed().as_secs());
        tracing::info!(polls = watch.polls, "stopped waiting");
        self.finish(&report);
        report
    }
}

/// What one poll got, with the cause logged if the device does not answer.
/// A device that presents another certificate does answer: it is not down,
/// and waiting longer does not change that.
fn poll_answer(
    polls: u64,
    answer: Result<Result<Poll, Error>, tokio::time::error::Elapsed>,
    report: &mut UpdateReport,
) -> Answer {
    match answer {
        Ok(Ok(poll)) => {
            let (uptime, version) = (poll.info.uptime, &poll.info.version);
            let state = &poll.update_state;
            tracing::debug!(polls, ?uptime, ?version, ?state, "the device answers");
            Answer::Poll(poll)
        }
        Ok(Err(error)) => {
            report.error = Some(chain(&error));
            if let Error::Call(generic::Error::Tr064(tr064::Error::CertificateMismatch {
                found,
                ..
            })) = &error
            {
                tracing::warn!(polls, %found, "the device presents another certificate");
                return Answer::NewCertificate;
            }
            tracing::debug!(polls, error = %chain(&error), "no answer");
            Answer::Silent
        }
        Err(_) => {
            tracing::debug!(polls, "no answer in time");
            Answer::Silent
        }
    }
}
