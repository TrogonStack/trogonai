use serde_json::Value;

use super::{InboxError, InboxPushInput};
use crate::pull_watchers::constants::{EXTERNAL_TARGET_MAX, EXTERNAL_TARGET_MIN, INBOX_EVENT_ID_MAX};

pub(super) struct InboxPush {
    input: InboxPushInput,
}

impl InboxPush {
    pub(super) fn new(key: &str, input: InboxPushInput) -> Result<Self, InboxError> {
        if !(1..=INBOX_EVENT_ID_MAX).contains(&input.platform_id.encode_utf16().count()) {
            return Err(InboxError::EventId);
        }
        let prefix = format!("{key}:");
        for location in [&input.channel, &input.thread] {
            if !location.starts_with(&prefix)
                || !(EXTERNAL_TARGET_MIN..=EXTERNAL_TARGET_MAX).contains(&location.encode_utf16().count())
            {
                return Err(InboxError::Location);
            }
        }
        if input.event.get("channel").and_then(Value::as_str) != Some(input.channel.as_str())
            || input.event.get("thread").and_then(Value::as_str) != Some(input.thread.as_str())
        {
            return Err(InboxError::Envelope);
        }
        if let Some(location) = input.event.get("subthread").filter(|value| !value.is_null()) {
            let location = location.as_str().ok_or(InboxError::Location)?;
            if !location.starts_with(&prefix)
                || !(EXTERNAL_TARGET_MIN..=EXTERNAL_TARGET_MAX).contains(&location.encode_utf16().count())
            {
                return Err(InboxError::Location);
            }
        }
        if let Some(raw) = &input.raw_json {
            serde_json::from_str::<Value>(raw).map_err(InboxError::RawJson)?;
        }
        Ok(Self { input })
    }

    pub(super) fn into_input(self) -> InboxPushInput {
        self.input
    }
}
