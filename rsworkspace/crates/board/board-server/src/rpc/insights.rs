use super::{Gateway, api, invalid, service_error};
use board_domain::insights::UtcDateRange;
use board_runtime::insights::BoardInsights;
use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};

fn issue_out(issue: board_domain::insights::ContributingIssue) -> api::InsightIssue {
    api::InsightIssue {
        id: issue.id,
        number: issue.number,
        title: issue.title,
        completed_at_ms: issue.completed_at_ms,
        started_at_ms: issue.started_at_ms,
        cycle_time_ms: issue.cycle_time_ms,
        exclusion_reason: issue.exclusion.map_or("", |reason| reason.as_str()).into(),
        ..Default::default()
    }
}

fn output(value: BoardInsights) -> api::BoardInsights {
    let report = value.report;
    api::BoardInsights {
        board_id: value.board_id,
        start_date: value.range.start_date(),
        end_date: value.range.end_date(),
        start_at_ms: value.range.start_at_ms(),
        end_at_ms: value.range.end_at_ms(),
        throughput: report.throughput,
        median_cycle_time_ms: report.median_cycle_time_ms,
        eligible_sample_size: report.eligible_sample_size,
        excluded: api::InsightExcludedCounts {
            missing_start: report.excluded.missing_start,
            inconsistent_timestamps: report.excluded.inconsistent_timestamps,
            reopened: report.excluded.reopened,
            not_planned: report.excluded.not_planned,
            duplicate: report.excluded.duplicate,
            ..Default::default()
        }
        .into(),
        excluded_count: report.excluded.total(),
        issues: report.issues.into_iter().map(issue_out).collect(),
        excluded_completions: report.excluded_completions.into_iter().map(issue_out).collect(),
        last_processed_event_at_ms: value.last_processed_event_at_ms,
        complete: value.complete,
        ..Default::default()
    }
}

impl Gateway {
    pub(super) async fn handle_get_board_insights(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetBoardInsightsRequest>,
    ) -> ServiceResult<api::BoardInsights> {
        let request = input.to_owned_message();
        let caller = self.caller(&ctx, &request.board_id).await?;
        let range = UtcDateRange::parse(&request.start_date, &request.end_date).map_err(invalid)?;
        let insights = self
            .store
            .board_insights(&request.board_id, &caller, range)
            .await
            .map_err(service_error)?;
        Response::ok(output(insights))
    }
}
