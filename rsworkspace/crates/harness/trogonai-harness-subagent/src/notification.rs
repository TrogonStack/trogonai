//! When a child is supposed to say something back.

use crate::lifecycle::State;
use crate::limits::{MAX_MILESTONES, MAX_STOP_CONDITIONS};
use crate::name::SubagentName;
use crate::validation::ValidationError;

/// Which endings are worth telling somebody about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalEvents {
    /// Tell somebody when the child finishes its work.
    pub completed: bool,
    /// Tell somebody when it stops because something went wrong.
    pub failed: bool,
    /// Tell somebody when it stops because somebody said so.
    pub cancelled: bool,
}

impl Default for TerminalEvents {
    fn default() -> Self {
        Self {
            completed: true,
            failed: true,
            cancelled: true,
        }
    }
}

/// What ends a run of reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopCondition {
    /// The child reached an ending.
    Terminal,
    /// The time the reports were asked to cover ran out.
    DurationElapsed,
}

impl StopCondition {
    /// The spelling this condition is written and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::DurationElapsed => "duration_elapsed",
        }
    }
}

/// What somebody asked to be told about, before any of it was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationPolicyInput {
    /// Which endings are worth telling somebody about.
    pub terminal: TerminalEvents,
    /// The named points in the work worth reporting.
    pub milestones: Vec<String>,
    /// How often to report while the child is working.
    pub report_interval_ms: Option<u64>,
    /// How long those reports should go on for.
    pub report_duration_ms: Option<u64>,
    /// What ends the run of reports.
    pub stop_conditions: Vec<StopCondition>,
}

impl Default for NotificationPolicyInput {
    fn default() -> Self {
        Self {
            terminal: TerminalEvents::default(),
            milestones: Vec::new(),
            report_interval_ms: None,
            report_duration_ms: None,
            stop_conditions: vec![StopCondition::Terminal],
        }
    }
}

/// What somebody asked to be told about, checked and settled.
///
/// A run of reports with no end is a child that talks forever.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotificationPolicy {
    /// Which endings are worth telling somebody about.
    pub terminal: TerminalEvents,
    /// The named points in the work worth reporting.
    pub milestones: Vec<SubagentName>,
    /// How often to report while the child is working.
    pub report_interval_ms: Option<u64>,
    /// How long those reports should go on for.
    pub report_duration_ms: Option<u64>,
    /// What ends the run of reports.
    pub stop_conditions: Vec<StopCondition>,
}

impl NotificationPolicy {
    /// The policy somebody asked for, if it is one.
    ///
    /// # Errors
    ///
    /// [`ValidationError`] naming the first thing wrong with the request.
    pub fn validated(input: NotificationPolicyInput) -> Result<Self, ValidationError> {
        if input.milestones.len() > MAX_MILESTONES || input.stop_conditions.len() > MAX_STOP_CONDITIONS {
            return Err(ValidationError::InvalidNotificationPolicy);
        }
        if input.report_duration_ms.is_some() && input.report_interval_ms.is_none() {
            return Err(ValidationError::InvalidNotificationPolicy);
        }
        if input.report_interval_ms == Some(0) || input.report_duration_ms == Some(0) {
            return Err(ValidationError::InvalidNotificationPolicy);
        }

        let mut milestones = Vec::with_capacity(input.milestones.len());
        for name in &input.milestones {
            let name = SubagentName::new(name.clone())?;
            if milestones.contains(&name) {
                return Err(ValidationError::DuplicateMilestone);
            }
            milestones.push(name);
        }

        let mut has_duration_stop = false;
        for (index, condition) in input.stop_conditions.iter().enumerate() {
            if input.stop_conditions[..index].contains(condition) {
                return Err(ValidationError::DuplicateStopCondition);
            }
            if *condition == StopCondition::DurationElapsed {
                if input.report_duration_ms.is_none() {
                    return Err(ValidationError::InvalidNotificationPolicy);
                }
                has_duration_stop = true;
            }
        }

        let mut stop_conditions = input.stop_conditions;
        if input.report_duration_ms.is_some() && !has_duration_stop {
            stop_conditions.push(StopCondition::DurationElapsed);
        }
        if stop_conditions.len() > MAX_STOP_CONDITIONS {
            return Err(ValidationError::InvalidNotificationPolicy);
        }

        Ok(Self {
            terminal: input.terminal,
            milestones,
            report_interval_ms: input.report_interval_ms,
            report_duration_ms: input.report_duration_ms,
            stop_conditions,
        })
    }

    /// Whether this policy names that as something which ends the reports.
    #[must_use]
    pub fn stops_on(&self, condition: StopCondition) -> bool {
        self.stop_conditions.contains(&condition)
    }

    /// Whether stopping in that state is worth telling somebody about.
    ///
    /// A state a child does not stop in is never worth reporting as an ending,
    /// so this answers no for every one of those.
    #[must_use]
    pub const fn reports_ending(&self, state: State) -> bool {
        match state {
            State::Completed => self.terminal.completed,
            State::Failed => self.terminal.failed,
            State::Cancelled => self.terminal.cancelled,
            _ => false,
        }
    }

    /// Whether the communication record will store this policy.
    ///
    /// A policy somebody merely asked about may name none, so the extra rule lives here rather
    /// than in the constructor.
    #[must_use]
    pub fn admissible(&self) -> bool {
        !self.stop_conditions.is_empty()
    }
}

#[cfg(test)]
mod tests;
