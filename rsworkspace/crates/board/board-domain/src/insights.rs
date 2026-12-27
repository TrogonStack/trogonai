use chrono::NaiveDate;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InsightsError {
    #[error("invalid UTC date, expected YYYY-MM-DD")]
    InvalidDate,
    #[error("UTC end date must be after the start date")]
    InvalidRange,
}

use crate::workflow_step::WorkflowBaseStatus as WorkStatus;

fn is_started(status: WorkStatus) -> bool {
    matches!(status, WorkStatus::InProgress | WorkStatus::InReview)
}

fn is_closed(status: WorkStatus) -> bool {
    matches!(
        status,
        WorkStatus::Done | WorkStatus::NotPlanned | WorkStatus::Duplicate
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UtcDateRange {
    start: NaiveDate,
    end: NaiveDate,
}

impl UtcDateRange {
    /// Builds a half-open UTC range: the start date is included and the end date is excluded.
    pub fn parse(start: &str, end: &str) -> Result<Self, InsightsError> {
        let start = parse_date(start)?;
        let end = parse_date(end)?;
        if end <= start {
            return Err(InsightsError::InvalidRange);
        }
        Ok(Self { start, end })
    }

    pub fn start_date(self) -> String {
        self.start.format("%Y-%m-%d").to_string()
    }

    pub fn end_date(self) -> String {
        self.end.format("%Y-%m-%d").to_string()
    }

    pub fn start_at_ms(self) -> u64 {
        midnight_ms(self.start)
    }

    pub fn end_at_ms(self) -> u64 {
        midnight_ms(self.end)
    }

    pub fn contains(self, at_ms: u64) -> bool {
        (self.start_at_ms()..self.end_at_ms()).contains(&at_ms)
    }
}

fn parse_date(value: &str) -> Result<NaiveDate, InsightsError> {
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| InsightsError::InvalidDate)?;
    if value.len() != 10 || date.format("%Y-%m-%d").to_string() != value || date < NaiveDate::default() {
        return Err(InsightsError::InvalidDate);
    }
    Ok(date)
}

fn midnight_ms(date: NaiveDate) -> u64 {
    date.signed_duration_since(NaiveDate::default()).num_milliseconds() as u64
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusTransition {
    pub sequence: u64,
    pub at_ms: Option<u64>,
    pub from: Option<WorkStatus>,
    pub to: WorkStatus,
}

impl StatusTransition {
    pub fn new(sequence: u64, at_ms: Option<u64>, from: Option<WorkStatus>, to: WorkStatus) -> Self {
        Self {
            sequence,
            at_ms,
            from,
            to,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueHistory {
    pub id: String,
    pub number: u64,
    pub title: String,
    pub transitions: Vec<StatusTransition>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exclusion {
    MissingStart,
    InconsistentTimestamps,
    Reopened,
    NotPlanned,
    Duplicate,
}

impl Exclusion {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reopened => "reopened",
            Self::NotPlanned => "not_planned",
            Self::Duplicate => "duplicate",
            Self::MissingStart => "missing_start",
            Self::InconsistentTimestamps => "inconsistent_timestamps",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExcludedCounts {
    pub missing_start: u64,
    pub inconsistent_timestamps: u64,
    pub reopened: u64,
    pub not_planned: u64,
    pub duplicate: u64,
}

impl ExcludedCounts {
    pub fn total(self) -> u64 {
        self.missing_start + self.inconsistent_timestamps + self.reopened + self.not_planned + self.duplicate
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContributingIssue {
    pub id: String,
    pub number: u64,
    pub title: String,
    pub completed_at_ms: u64,
    pub started_at_ms: Option<u64>,
    pub cycle_time_ms: Option<u64>,
    pub exclusion: Option<Exclusion>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InsightsReport {
    pub range: UtcDateRange,
    pub throughput: u64,
    pub median_cycle_time_ms: Option<u64>,
    pub eligible_sample_size: u64,
    pub excluded: ExcludedCounts,
    pub issues: Vec<ContributingIssue>,
    pub excluded_completions: Vec<ContributingIssue>,
}

fn final_period(transitions: &[StatusTransition]) -> &[StatusTransition] {
    let first = transitions
        .iter()
        .rposition(|step| step.from.is_some_and(is_closed) && step.from != Some(step.to))
        .unwrap_or(0);
    &transitions[first..]
}

fn duration(period: &[StatusTransition], completed: u64) -> (Option<u64>, Result<u64, Exclusion>) {
    let Some(start) = period
        .iter()
        .find(|step| is_started(step.to) && !step.from.is_some_and(is_started))
    else {
        return (None, Err(Exclusion::MissingStart));
    };
    // Sequence orders the ledger. Sorting by wall time would hide clocks moving backwards.
    if period.iter().any(|step| step.at_ms.is_none()) || period.windows(2).any(|pair| pair[0].at_ms > pair[1].at_ms) {
        return (start.at_ms, Err(Exclusion::InconsistentTimestamps));
    }
    (
        start.at_ms,
        start
            .at_ms
            .and_then(|at| completed.checked_sub(at))
            .ok_or(Exclusion::InconsistentTimestamps),
    )
}

/// The middle value, or the midpoint of the middle two when the count is even.
pub fn median(mut values: Vec<u64>) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let middle = values.len() / 2;
    Some(if values.len() % 2 == 1 {
        values[middle]
    } else {
        values[middle - 1].midpoint(values[middle])
    })
}

/// Calculates throughput and final-period cycle time from complete issue status histories.
///
/// The range is half-open. An issue contributes at most once, using its latest entry into Done in
/// the range, and only when it is still Done at the range end. Cycle time starts at the first entry
/// into In progress or In review in that final work period.
pub fn calculate(range: UtcDateRange, histories: &[IssueHistory]) -> InsightsReport {
    let mut issues = Vec::new();
    let mut excluded = ExcludedCounts::default();

    let mut excluded_completions = Vec::new();
    for history in histories {
        let mut transitions = history.transitions.clone();
        transitions.sort_by_key(|step| step.sequence);
        transitions.dedup_by_key(|step| step.sequence);
        transitions.retain(|step| step.at_ms.is_none_or(|at| at < range.end_at_ms()));
        let Some((index, completion)) = transitions
            .iter()
            .enumerate()
            .rev()
            .find(|(_, step)| step.to == WorkStatus::Done && step.from != Some(WorkStatus::Done))
        else {
            continue;
        };
        let Some(completed_at_ms) = completion.at_ms.filter(|at| range.contains(*at)) else {
            continue;
        };
        let Some(last) = transitions.last() else { continue };
        let (started_at_ms, elapsed) = match last.to {
            WorkStatus::Done => duration(final_period(&transitions[..=index]), completed_at_ms),
            WorkStatus::NotPlanned => (None, Err(Exclusion::NotPlanned)),
            WorkStatus::Duplicate => (None, Err(Exclusion::Duplicate)),
            _ => (None, Err(Exclusion::Reopened)),
        };
        match elapsed {
            Err(Exclusion::MissingStart) => excluded.missing_start += 1,
            Err(Exclusion::InconsistentTimestamps) => excluded.inconsistent_timestamps += 1,
            Err(Exclusion::NotPlanned) => excluded.not_planned += 1,
            Err(Exclusion::Duplicate) => excluded.duplicate += 1,
            Err(Exclusion::Reopened) => excluded.reopened += 1,
            Ok(_) => {}
        }
        let rows = if last.to == WorkStatus::Done {
            &mut issues
        } else {
            &mut excluded_completions
        };
        rows.push(ContributingIssue {
            id: history.id.clone(),
            number: history.number,
            title: history.title.clone(),
            completed_at_ms,
            started_at_ms,
            cycle_time_ms: elapsed.ok(),
            exclusion: elapsed.err(),
        });
    }

    issues.sort_by(|left, right| {
        (left.completed_at_ms, left.number, &left.id).cmp(&(right.completed_at_ms, right.number, &right.id))
    });
    let eligible_sample_size = issues.iter().filter(|issue| issue.cycle_time_ms.is_some()).count() as u64;
    let median_cycle_time_ms = median(issues.iter().filter_map(|issue| issue.cycle_time_ms).collect());
    InsightsReport {
        range,
        throughput: issues.len() as u64,
        median_cycle_time_ms,
        eligible_sample_size,
        excluded,
        excluded_completions,
        issues,
    }
}

#[cfg(test)]
mod tests;
