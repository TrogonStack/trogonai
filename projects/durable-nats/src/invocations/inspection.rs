use super::{json, response, Invocation, OriginState, KIND};
use std::collections::BTreeMap;

impl Invocation {
    pub(super) fn metadata(&self) -> serde_json::Value {
        let status = match self.task.state.as_str() {
            "pending" => "queued",
            "acquired" => "running",
            other => other,
        };
        let mut fields = json!({
            "invocationId": self.task.id, "sequence": self.sequence, "method": self.method,
            "status": status, "attempt": self.task.attempt.unwrap_or(0),
            "maxAttempts": self.max_attempts, "checkpointIndex": self.checkpoint_index,
        });
        if let Some(wait_id) = &self.wait_id {
            fields["waitId"] = json!(wait_id);
        }
        if let Some(child) = &self.child {
            fields["child"] = json!(child);
        }
        fields
    }

    fn summary(&self) -> serde_json::Value {
        let mut fields = self.metadata();
        fields["leaseExpirations"] = json!(self.lease_expirations);
        fields["pendingInstructions"] = json!(self.instructions.pending());
        fields
    }
}

pub(super) fn inspect(
    origin: &mut OriginState,
    corr_id: &str,
    name: &str,
    key: &str,
    after: u32,
    limit: usize,
    now: i64,
) -> Vec<u8> {
    let mut page = BTreeMap::new();
    let mut more = false;
    if let Some(inbox) = origin
        .actor_inboxes
        .get_mut(name)
        .and_then(|keys| keys.get_mut(key))
    {
        inbox.expire(now);
        // The retained records are indexed by ID. Bound temporary memory even
        // when the actor has a long history of terminal invocations.
        for entry in inbox
            .records
            .values()
            .filter(|entry| entry.sequence > after)
        {
            page.insert(entry.sequence, entry);
            if page.len() > limit {
                page.pop_last();
                more = true;
            }
        }
    }
    let entries: Vec<_> = page.values().map(|entry| entry.summary()).collect();
    let mut data = json!({"status":"inspected","name":name,"key":key,"entries":entries});
    if more {
        data["nextSequence"] = json!(page.last_key_value().expect("positive page size").0);
    }
    response(KIND, corr_id, 200, data)
}
