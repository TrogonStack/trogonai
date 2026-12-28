use super::{
    encode, identifier, invalid, malformed_reply, payload, ActorClient, ActorContext,
    ActorInvocation, ActorStatus, ClientError, Json, Result, KIND,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;

pub const OBJECT_COORDINATION_CAPABILITY: &str = "object.coordination.v1";

/// Stable identity of a child invocation in the same origin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActorAddress {
    pub name: String,
    pub key: String,
    pub invocation_id: String,
}

impl From<&ActorInvocation> for ActorAddress {
    fn from(child: &ActorInvocation) -> Self {
        Self {
            name: child.name.clone(),
            key: child.key.clone(),
            invocation_id: child.invocation_id.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActorInstruction {
    pub sequence: u32,
    pub instruction_id: String,
    #[serde(deserialize_with = "payload")]
    pub instruction: Json,
}

/// One page of invocation metadata in FIFO order, excluding payloads and leases.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActorInspection {
    pub name: String,
    pub key: String,
    pub entries: Vec<ActorInspectionEntry>,
    pub next_sequence: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActorInspectionEntry {
    pub invocation_id: String,
    pub sequence: u32,
    pub method: String,
    pub status: ActorStatus,
    pub attempt: u32,
    pub max_attempts: u32,
    pub checkpoint_index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child: Option<ActorAddress>,
    pub pending_instructions: u32,
    pub lease_expirations: u32,
}

pub(super) fn valid_wait(
    status: ActorStatus,
    wait_id: Option<&str>,
    child: Option<&ActorAddress>,
) -> bool {
    match (status, wait_id, child) {
        (ActorStatus::Suspended, Some(id), None) => identifier(id, "waitId").is_ok(),
        (ActorStatus::Suspended, None, Some(child)) => {
            identifier(&child.name, "name").is_ok()
                && identifier(&child.key, "key").is_ok()
                && identifier(&child.invocation_id, "invocationId").is_ok()
        }
        (status, None, None) => status != ActorStatus::Suspended,
        _ => false,
    }
}

fn instruction_request(id: &str, instruction: impl Serialize) -> Result<Json> {
    identifier(id, "instructionId")?;
    let mut value = serde_json::to_value(instruction)?;
    value.sort_all_objects();
    Ok(json!({"action":"enqueueinstruction","instructionId":id,"instruction":encode(&value)?}))
}

impl ActorClient {
    /// Start at zero, then pass the returned next_sequence until it is absent.
    pub async fn inspect(&self, after_sequence: u32, limit: u32) -> Result<ActorInspection> {
        if !(1..=100).contains(&limit) {
            return Err(invalid("limit must be between 1 and 100"));
        }
        let request = json!({"action":"inspect","name":self.name,"key":self.key,
            "afterSequence":after_sequence,"limit":limit});
        let mut data = self.transport.send(KIND, request).await?.data;
        if data["status"] != "inspected" {
            return Err(malformed_reply("missing actor inspection"));
        }
        data.as_object_mut()
            .expect("inspection object")
            .remove("status");
        let page: ActorInspection =
            serde_json::from_value(data).map_err(ClientError::MalformedReply)?;
        if page.name != self.name
            || page.key != self.key
            || page.entries.len() > limit as usize
            || page.next_sequence.is_some_and(|next| {
                page.entries.len() != limit as usize
                    || page.entries.last().map(|e| e.sequence) != Some(next)
            })
        {
            return Err(malformed_reply("inconsistent actor inspection page"));
        }
        let mut previous = after_sequence;
        for entry in &page.entries {
            if entry.sequence <= previous
                || identifier(&entry.invocation_id, "invocationId").is_err()
                || identifier(&entry.method, "method").is_err()
                || !(1..=100).contains(&entry.max_attempts)
                || entry.attempt > entry.max_attempts
                || entry.lease_expirations > entry.attempt
                || entry.pending_instructions > 100
                || !valid_wait(entry.status, entry.wait_id.as_deref(), entry.child.as_ref())
            {
                return Err(malformed_reply("inconsistent actor inspection entry"));
            }
            previous = entry.sequence;
        }
        Ok(page)
    }

    /// Append a durable instruction. Retry with the same ID and payload.
    pub async fn enqueue_instruction(
        &self,
        invocation_id: &str,
        instruction_id: &str,
        instruction: impl Serialize,
    ) -> Result<ActorInvocation> {
        self.request(
            invocation_id,
            instruction_request(instruction_id, instruction)?,
        )
        .await
    }
}

impl<S: Serialize + DeserializeOwned> ActorContext<S> {
    /// Return a terminal child or release the current lease and retain FIFO position.
    /// Propagate the suspension with `?` and repeat the same call on re-entry.
    pub async fn wait_for_child(
        &mut self,
        child: impl Into<ActorAddress>,
    ) -> Result<ActorInvocation> {
        self.active()?;
        let child = child.into();
        let target = ActorClient::new(
            self.lease.actor.transport.clone(),
            child.name.clone(),
            child.key.clone(),
        )?;
        let current = target.get(&child.invocation_id).await?;
        if current.status.is_terminal() {
            return Ok(current);
        }
        self.uncertain = true;
        let record = self
            .lease
            .send(json!({
                "action":"waitchild","targetName":child.name,"targetKey":child.key,
                "childInvocationId":child.invocation_id,
            }))
            .await?;
        if record.checkpoint_index != self.invocation.checkpoint_index
            || !(record.status == ActorStatus::Queued
                || (record.status == ActorStatus::Suspended
                    && record.child.as_ref() == Some(&child)))
        {
            return Err(malformed_reply("inconsistent actor child wait"));
        }
        self.invocation = record;
        self.uncertain = false;
        Err(ClientError::ActorSuspended)
    }

    /// Enqueue an instruction under the current attempt's lease.
    pub async fn enqueue_instruction(
        &mut self,
        instruction_id: &str,
        instruction: impl Serialize,
    ) -> Result<()> {
        self.active()?;
        let record = self
            .lease
            .send(instruction_request(instruction_id, instruction)?)
            .await?;
        if record.status != ActorStatus::Running
            || record.checkpoint_index != self.invocation.checkpoint_index
        {
            return Err(malformed_reply("inconsistent actor instruction receipt"));
        }
        Ok(())
    }

    /// Return new instructions in sequence order. Only a successful checkpoint
    /// or completion acknowledges them. A lost lease redelivers uncommitted reads.
    pub async fn read_steering(&mut self) -> Result<Vec<ActorInstruction>> {
        self.active()?;
        let (record, instructions) = self.lease.request(json!({"action":"readsteering"})).await?;
        let mut batch: Vec<ActorInstruction> =
            serde_json::from_value(instructions).map_err(ClientError::MalformedReply)?;
        let mut ids = HashSet::new();
        let through = self.read_through.unwrap_or(0);
        if record.status != ActorStatus::Running
            || record.checkpoint_index != self.invocation.checkpoint_index
            || batch.len() > 100
            || batch.iter().any(|item| {
                item.sequence == 0
                    || identifier(&item.instruction_id, "instructionId").is_err()
                    || !ids.insert(&item.instruction_id)
            })
            || batch
                .windows(2)
                .any(|pair| pair[0].sequence.checked_add(1) != Some(pair[1].sequence))
            || (through > 0 && !batch.iter().any(|item| item.sequence == through))
        {
            return Err(malformed_reply("inconsistent actor instructions"));
        }
        batch.retain(|item| item.sequence > through);
        self.read_through = Some(batch.last().map_or(through, |item| item.sequence));
        Ok(batch)
    }

    pub(super) fn acknowledge(&self, request: &mut Json) {
        if let Some(sequence) = self.read_through {
            request["ackSteeringThrough"] = json!(sequence);
        }
    }
}
