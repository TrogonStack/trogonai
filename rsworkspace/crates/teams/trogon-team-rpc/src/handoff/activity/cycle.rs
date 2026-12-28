//! A completed cycle is a closed set of six acknowledged messages. Resolve
//! each edge from current Peer histories, independently of activity paging.
use super::{
    Directory, Error, Host, Member, Selection, TeamCaller, TeamScope,
    forwards::{self, Row},
    page,
};
use crate::handoff::constants::REVIEW_PREFIX;
use trogonai_proto::teams::GetReviewCycleResponse;

fn acknowledged<'a>(directory: &'a Directory, id: &str) -> Result<Row<'a>, Error> {
    let (mut matches, _) = page::visible(directory, Selection::One(id))?;
    let row = matches.pop().ok_or(Error::NotFound)?;
    if row.entry.status.as_deref() != Some("acknowledged")
        || !row
            .recipient
            .history
            .state()
            .inbox
            .iter()
            .any(|item| item.message == row.outbox.message)
    {
        return Err(Error::NotFound);
    }
    Ok(row)
}

fn keyed<'a>(directory: &'a Directory, sender: &Member, key: &str) -> Result<Row<'a>, Error> {
    let mut found = sender
        .history
        .state()
        .outbox
        .iter()
        .filter(|item| item.idempotency_key.as_deref() == Some(key));
    let item = found.next().ok_or(Error::NotFound)?;
    if found.next().is_some() {
        return Err(Error::InvalidHistory);
    }
    let id = item.message.message_id.as_deref().ok_or(Error::InvalidHistory)?;
    let row = acknowledged(directory, id)?;
    if row.sender.id() != sender.id() || row.entry.requested_work.is_set() {
        return Err(Error::NotFound);
    }
    Ok(row)
}

fn reply<'a>(directory: &'a Directory, request: &Row<'_>) -> Result<Row<'a>, Error> {
    let parent = request.entry.handoff_id.as_deref().ok_or(Error::InvalidHistory)?;
    let response = keyed(directory, request.recipient, &format!("managed-reply-{parent}"))?;
    if request.entry.reply_to.is_some() || !response.managed_reply_to(request) {
        return Err(Error::NotFound);
    }
    Ok(response)
}

fn exchange<'a>(directory: &'a Directory, id: &str) -> Result<[Row<'a>; 6], Error> {
    let review = acknowledged(directory, id)?;
    if !review.entry.requested_work.is_set() || review.entry.reply_to.is_some() {
        return Err(Error::NotFound);
    }
    let implementation_id = review
        .outbox
        .idempotency_key
        .as_deref()
        .and_then(|key| key.strip_prefix(REVIEW_PREFIX))
        .ok_or(Error::NotFound)?;
    let implementation = acknowledged(directory, implementation_id)?;
    let original = acknowledged(
        directory,
        implementation.entry.reply_to.as_deref().ok_or(Error::NotFound)?,
    )?;
    if !implementation.managed_reply_to(&original)
        || original.entry.reply_to.is_some()
        || original.entry.requested_work.is_set()
        || implementation.entry.requested_work.is_set()
        || original.sender.id() != review.sender.id()
    {
        return Err(Error::NotFound);
    }
    let feedback = reply(directory, &review)?;
    let feedback_id = feedback.entry.handoff_id.as_deref().ok_or(Error::InvalidHistory)?;
    let revision = keyed(directory, review.sender, &format!("cycle-revise-{feedback_id}"))?;
    if revision.recipient.id() != original.recipient.id() {
        return Err(Error::NotFound);
    }
    let result = reply(directory, &revision)?;
    let rows = [original, implementation, review, feedback, revision, result];
    let ids = rows
        .iter()
        .map(|row| row.entry.handoff_id.as_deref())
        .collect::<std::collections::BTreeSet<_>>();
    if ids.len() != rows.len() {
        return Err(Error::NotFound);
    }
    Ok(rows)
}

impl Host {
    pub(crate) async fn review_cycle(
        &self,
        caller: &TeamCaller,
        scope: &TeamScope,
        id: Option<&str>,
    ) -> Result<GetReviewCycleResponse, Error> {
        self.admin(caller, scope).await?;
        let team = scope.team_id.value.as_deref().ok_or(Error::InvalidInput)?;
        let review_id = trogon_peer::MessageId::new(id.ok_or(Error::InvalidInput)?).map_err(|_| Error::InvalidInput)?;
        let directory = self.directory(Some(team)).await?;
        let mut rows = exchange(&directory, review_id.as_str())?;
        // Only the review has role terms, so this loads one pinned Work history.
        self.enrich(team, &mut rows, true).await?;
        forwards::link(&mut rows, &directory);
        let [original, implementation, review, feedback, revision, _] = &rows;
        if review.entry.forwarded_from != implementation.entry.handoff_id
            || revision.entry.forwarded_from != feedback.entry.handoff_id
            || review.entry.automatic_work_status.as_deref() != Some("completed")
            || rows
                .iter()
                .any(|row| row.entry.status.as_deref() != Some("acknowledged"))
        {
            return Err(Error::NotFound);
        }
        // Reject disappearing or re-bound participants after the history reads.
        for member in [original.sender, original.recipient, review.recipient] {
            match self.binding(member.binding.identity.owner()).await {
                Ok(binding) if binding == member.binding => {}
                Ok(_) | Err(Error::Denied | Error::NotFound | Error::AgentUnavailable) => return Err(Error::NotFound),
                Err(error) => return Err(error),
            }
        }
        self.admin(caller, scope).await?;
        Ok(GetReviewCycleResponse {
            entries: rows.into_iter().map(|row| row.entry).collect(),
        })
    }
}
