use std::collections::BTreeMap;

use anyhow::Result;
use board_domain::insights::{InsightsReport, IssueHistory, StatusTransition, UtcDateRange, calculate};
use board_domain::workflow_step::WorkflowBaseStatus as WorkStatus;
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamPosition, StreamRead};

use crate::issues::{LedgerEvent, proto};
use crate::snapshot::PAGE;
use crate::{Family, Store, board_id};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardInsights {
    pub board_id: String,
    pub range: UtcDateRange,
    pub report: InsightsReport,
    pub last_processed_event_at_ms: Option<u64>,
    pub complete: bool,
}

impl Store {
    /// Rebuilds the report from the authoritative issue history after applying the caller's current
    /// channel grants. No aggregate is cached across requests.
    pub async fn board_insights(
        &self,
        board: &str,
        caller: &crate::access::Caller,
        range: UtcDateRange,
    ) -> Result<BoardInsights> {
        board_id(board)?;
        let visible = self.list_issues(board, caller).await?;
        if visible.is_empty() {
            return Ok(BoardInsights {
                board_id: board.to_owned(),
                range,
                report: calculate(range, &[]),
                last_processed_event_at_ms: None,
                complete: true,
            });
        }
        let visible = visible
            .into_iter()
            .map(|issue| (issue.id.clone(), issue))
            .collect::<BTreeMap<_, _>>();
        let (histories, last_processed_event_at_ms, complete) = self.insight_histories(board, &visible).await?;
        Ok(BoardInsights {
            board_id: board.to_owned(),
            range,
            report: calculate(range, &histories),
            last_processed_event_at_ms,
            complete,
        })
    }

    async fn insight_histories(
        &self,
        board: &str,
        visible: &BTreeMap<String, board_domain::issue::Issue>,
    ) -> Result<(Vec<IssueHistory>, Option<u64>, bool)> {
        let adapter = self.aggregate(board, Family::Issues)?;
        let mut histories = BTreeMap::<String, IssueHistory>::new();
        let mut last_processed_event_at_ms = None;
        let mut from = ReadFrom::Beginning;
        let mut position = 0;
        let mut head = None;
        let mut complete = false;

        loop {
            let page = Box::pin(adapter.read_stream_bounded(
                ReadStreamRequest {
                    stream_id: "issues",
                    from,
                },
                PAGE.get(),
            ))
            .await?;
            let page_head = page.current_position.map_or(0, |position| position.as_u64());
            let target = *head.get_or_insert(page_head);
            if target == 0 {
                complete = true;
                break;
            }
            if page.events.is_empty() {
                break;
            }
            let previous = position;
            for record in page.events {
                let sequence = record.stream_position.as_u64();
                if sequence > target {
                    break;
                }
                position = sequence;
                let Some(event) = record
                    .decode::<LedgerEvent>()?
                    .into_decoded()
                    .as_ref()
                    .map(proto::decode_issue)
                    .transpose()?
                    .flatten()
                else {
                    continue;
                };
                let Some(issue) = visible.get(&event.issue.id) else {
                    continue;
                };
                last_processed_event_at_ms = u64::try_from(record.recorded_at.timestamp_millis()).ok();
                let Some(change) = event.status_change else {
                    continue;
                };
                let Some(to) = WorkStatus::from_id(change.to.id) else {
                    continue;
                };
                let from = match change.from {
                    Some(from) => match WorkStatus::from_id(from.id) {
                        Some(from) => Some(from),
                        None => continue,
                    },
                    None => None,
                };
                let history = histories.entry(issue.id.clone()).or_insert_with(|| IssueHistory {
                    id: issue.id.clone(),
                    number: issue.number,
                    title: issue.data.title.clone(),
                    transitions: Vec::new(),
                });
                let at_ms = (event.issue.updated_at_ms > 0).then_some(event.issue.updated_at_ms);
                history
                    .transitions
                    .push(StatusTransition::new(sequence, at_ms, from, to));
            }
            if position >= target {
                complete = true;
                break;
            }
            if position <= previous {
                break;
            }
            from = ReadFrom::after(StreamPosition::try_new(position)?)?;
        }

        Ok((histories.into_values().collect(), last_processed_event_at_ms, complete))
    }
}
