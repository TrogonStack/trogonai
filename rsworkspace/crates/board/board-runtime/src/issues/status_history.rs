use super::*;
use board_domain::issue_status::StatusChange;

impl Store {
    pub(crate) async fn current_feed_status(
        &self,
        board: &str,
        id: &str,
    ) -> Result<Option<board_domain::issue_status::StatusDescriptor>> {
        let book = self.issue_book(board).await?;
        Ok(book.issues.get(id).map(|issue| (&issue.data.status).into()))
    }

    pub(crate) async fn captured_status(&self, board: &str, event: &IssueEvent) -> Result<Option<StatusChange>> {
        if event.status_change.is_some() || matches!(event.kind, Kind::Updated) {
            return Ok(event.status_change.clone());
        }
        let current = &event.issue;
        if matches!(event.kind, Kind::Created) {
            return Ok(StatusChange::capture(None, current));
        }
        // Legacy journals recorded the full issue at each revision. A transfer
        // arrival can be the predecessor of the first edit in the new board.
        let adapter = self.aggregate(board, Family::Issues)?;
        let mut from = ReadFrom::Beginning;
        loop {
            let page = adapter
                .read_stream_bounded(
                    ReadStreamRequest {
                        stream_id: STREAM,
                        from,
                    },
                    crate::snapshot::PAGE.get(),
                )
                .await?;
            let Some(end) = page.events.last().map(|e| e.stream_position) else {
                return Ok(None);
            };
            for entry in page.events {
                let Some(event) = entry.decode::<LedgerEvent>()?.into_decoded() else {
                    continue;
                };
                let value = if let Some(record) = super::proto::decode_issue(&event)? {
                    record.issue
                } else {
                    match super::proto::decode_transfer(&event)? {
                        Some(transfers::TransferEvent::Arrived { issue, .. }) => *issue,
                        _ => continue,
                    }
                };
                if value.id == current.id {
                    if value.revision.checked_add(1) == Some(current.revision) {
                        return Ok(StatusChange::capture(Some(&value), current));
                    }
                    if value.revision >= current.revision {
                        return Ok(None);
                    }
                }
            }
            from = ReadFrom::after(end)?;
        }
    }
}
