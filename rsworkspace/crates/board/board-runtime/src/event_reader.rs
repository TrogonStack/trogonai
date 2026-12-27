//! Reads stored events by subject without a consumer.
//!
//! A reactor that follows a few events at a time asks the stream leader for each one. Opening a
//! consumer for that would leave one behind, under a random name, for every event.

use std::cmp::Reverse;

use anyhow::Result;
use async_nats::jetstream::{
    message::StreamMessage,
    stream::{RawMessageErrorKind, Stream},
};
use futures_util::future::try_join_all;

/// The first message at or after `from` on `filter`.
pub(crate) async fn next_event(stream: &Stream, filter: &str, from: u64) -> Result<Option<StreamMessage>> {
    match stream.get_first_raw_message_by_subject(filter, from).await {
        Ok(message) => Ok(Some(message)),
        Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The events any of several filters selects, in stream order.
pub(crate) struct EventReader<'a> {
    stream: &'a Stream,
    lanes: Vec<Lane>,
}

struct Lane {
    filter: String,
    from: u64,
    head: Head,
}

enum Head {
    /// Not read since `from` moved.
    Unread,
    Next(Box<StreamMessage>),
    End,
}

impl<'a> EventReader<'a> {
    pub(crate) fn new(stream: &'a Stream, filters: Vec<String>, from: u64) -> Self {
        let lanes = filters
            .into_iter()
            .map(|filter| Lane {
                filter,
                from,
                head: Head::Unread,
            })
            .collect();
        Self { stream, lanes }
    }

    /// The next event, or `None` once every filter reached the end of the stream.
    pub(crate) async fn next(&mut self) -> Result<Option<StreamMessage>> {
        let stream = self.stream;
        try_join_all(
            self.lanes
                .iter_mut()
                .filter(|lane| matches!(lane.head, Head::Unread))
                .map(async |lane| {
                    lane.head = next_event(stream, &lane.filter, lane.from)
                        .await?
                        .map_or(Head::End, |message| Head::Next(Box::new(message)));
                    anyhow::Ok(())
                }),
        )
        .await?;
        let Some(lane) = self
            .lanes
            .iter_mut()
            .filter(|lane| lane.sequence().is_some())
            .max_by_key(|lane| Reverse(lane.sequence()))
        else {
            return Ok(None);
        };
        let Head::Next(message) = std::mem::replace(&mut lane.head, Head::Unread) else {
            return Ok(None);
        };
        // Filters may overlap, so every lane that stood on this event moves past it.
        for lane in &mut self.lanes {
            if lane.sequence().is_none_or(|sequence| sequence == message.sequence) && !matches!(lane.head, Head::End) {
                lane.from = message.sequence + 1;
                lane.head = Head::Unread;
            }
        }
        Ok(Some(*message))
    }
}

impl Lane {
    fn sequence(&self) -> Option<u64> {
        match &self.head {
            Head::Next(message) => Some(message.sequence),
            Head::Unread | Head::End => None,
        }
    }
}

#[cfg(test)]
mod tests;
