//! Resolve an exclusive cursor only against the currently authorized directory.
//! A new arrival cannot move an older handoff past a saved message ID.
use std::collections::BTreeSet;

use super::super::constants::ACTIVITY_LIMIT;
use super::{Directory, Error, HandoffActivity, activity, forwards::Row};

#[derive(Clone, Copy)]
pub(super) enum Selection<'a> {
    One(&'a str),
    Page { before: Option<&'a str> },
}

pub(super) struct Page {
    pub entries: Vec<HandoffActivity>,
    pub next_before_handoff_id: Option<String>,
}

pub(super) fn visible<'a>(
    directory: &'a Directory,
    selection: Selection<'_>,
) -> Result<(Vec<Row<'a>>, Option<String>), Error> {
    let mut rows = Vec::new();
    for sender in &directory.0 {
        for outbox in &sender.history.state().outbox {
            if let Selection::One(id) = selection
                && outbox.message.message_id.as_deref() != Some(id)
            {
                continue;
            }
            let target = outbox
                .message
                .recipient_peer_id
                .as_deref()
                .ok_or(Error::InvalidHistory)?;
            let Some(recipient) = directory.target(target) else {
                continue;
            };
            if recipient.binding.collaboration != sender.binding.collaboration {
                return Err(Error::InvalidHistory);
            }
            rows.push(Row {
                entry: activity(sender, recipient, outbox)?,
                sender,
                recipient,
                outbox,
                evidence: None,
            });
        }
    }
    let Selection::Page { before } = selection else {
        if rows.len() > 1 {
            return Err(Error::InvalidHistory);
        }
        return Ok((rows, None));
    };
    let next = paginate(&mut rows, before, |row| &row.entry)?;
    Ok((rows, next))
}

fn paginate<T>(
    rows: &mut Vec<T>,
    before: Option<&str>,
    entry: impl Fn(&T) -> &HandoffActivity,
) -> Result<Option<String>, Error> {
    if let Some(cursor) = before {
        trogon_peer::MessageId::new(cursor).map_err(|_| Error::InvalidInput)?;
    }
    rows.sort_unstable_by(|left, right| {
        let (a, b) = (entry(left), entry(right));
        b.timestamp_ms
            .cmp(&a.timestamp_ms)
            .then_with(|| b.handoff_id.cmp(&a.handoff_id))
    });
    let mut ids = BTreeSet::new();
    let mut start = None;
    for (index, row) in rows.iter().enumerate() {
        let id = entry(row).handoff_id.as_deref().ok_or(Error::InvalidHistory)?;
        if !ids.insert(id) {
            return Err(Error::InvalidHistory);
        }
        if Some(id) == before {
            start = Some(index + 1);
        }
    }
    if before.is_some() {
        rows.drain(..start.ok_or(Error::NotFound)?);
    }
    if rows.len() <= ACTIVITY_LIMIT {
        return Ok(None);
    }
    rows.truncate(ACTIVITY_LIMIT);
    Ok(rows.last().and_then(|row| entry(row).handoff_id.clone()))
}

#[cfg(test)]
mod tests;
