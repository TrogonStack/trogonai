//! Durable submissions and pull workers. Each claim starts the handler at entry,
//! including after a crash. The last checkpoint supplies state and progress.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use serde_json::{json, Value as Json};
use tokio::time::{sleep, sleep_until, timeout_at, Instant};

use super::{decode, encode, identifier, invalid, validate_transport, ObjectDefinition};
use crate::error::{malformed_reply, ClientError, Result};
use crate::network::{worker_subject, Transport};
use crate::promises::{CreateOptions, Handle, PromiseClient};
use crate::wire::Value;

mod coordination;
pub use coordination::{
    ActorAddress, ActorInspection, ActorInspectionEntry, ActorInstruction,
    OBJECT_COORDINATION_CAPABILITY,
};

pub const OBJECT_INVOKE_CAPABILITY: &str = "object.invoke.v1";
const KIND: &str = "object.invoke";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorStatus {
    Queued,
    Running,
    Suspended,
    Succeeded,
    Failed,
    Cancelled,
}

impl ActorStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// Snapshot of an accepted invocation. JSON null is distinct from an absent result.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ActorInvocation {
    pub name: String,
    pub key: String,
    pub invocation_id: String,
    pub method: String,
    pub status: ActorStatus,
    pub sequence: u32,
    pub attempt: u32,
    pub max_attempts: u32,
    pub checkpoint_index: u32,
    #[serde(deserialize_with = "payload")]
    pub input: Json,
    #[serde(default, deserialize_with = "optional_payload")]
    pub progress: Option<Json>,
    #[serde(default, deserialize_with = "optional_payload")]
    pub result: Option<Json>,
    #[serde(default)]
    pub wait_id: Option<String>,
    #[serde(default)]
    pub child: Option<ActorAddress>,
    #[serde(default, deserialize_with = "optional_payload")]
    pub steering: Option<Json>,
    #[serde(default, deserialize_with = "optional_payload")]
    pub resume_value: Option<Json>,
}

/// An outgoing actor message intent that can be committed with a checkpoint.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActorMessage {
    pub message_id: String,
    pub target_name: String,
    pub target_key: String,
    pub payload: Value,
}

impl ActorMessage {
    pub fn new<T: Serialize>(
        message_id: impl Into<String>,
        target_name: impl Into<String>,
        target_key: impl Into<String>,
        payload: T,
    ) -> Result<Self> {
        let message_id = message_id.into();
        let target_name = target_name.into();
        let target_key = target_key.into();
        identifier(&message_id, "messageId")?;
        identifier(&target_name, "targetName")?;
        identifier(&target_key, "targetKey")?;
        Ok(Self {
            message_id,
            target_name,
            target_key,
            payload: encode(&serde_json::to_value(payload)?)?,
        })
    }
}

fn payload<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Json, D::Error> {
    decode(&Value::deserialize(d)?).map_err(serde::de::Error::custom)
}

fn optional_payload<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Json>, D::Error> {
    payload(d).map(Some)
}

impl ActorInvocation {
    fn parse(data: Json) -> Result<Self> {
        let record: Self = serde_json::from_value(data).map_err(ClientError::MalformedReply)?;
        if [
            &record.name,
            &record.key,
            &record.invocation_id,
            &record.method,
        ]
        .iter()
        .any(|s| s.is_empty() || s.contains('\0'))
            || !coordination::valid_wait(record.status, record.wait_id.as_deref(), record.child.as_ref())
            || record.sequence == 0
            || !(1..=100).contains(&record.max_attempts)
            // A resumed invocation queues again within its current attempt,
            // which may already be the last allowed attempt.
            || record.attempt > record.max_attempts
            || (record.attempt == 0
                && !matches!(
                    record.status,
                    ActorStatus::Queued | ActorStatus::Suspended | ActorStatus::Cancelled
                ))
            || (record.status == ActorStatus::Succeeded) != record.result.is_some()
            || (record.checkpoint_index > 0) != record.progress.is_some()
        {
            return Err(malformed_reply("inconsistent actor invocation"));
        }
        Ok(record)
    }
}

/// A key-bound actor client. Submission returns after acceptance, independently of a worker.
#[derive(Clone)]
pub struct ActorClient {
    transport: Arc<Transport>,
    name: String,
    key: String,
}

impl ActorClient {
    pub(crate) fn new(transport: Arc<Transport>, name: String, key: String) -> Result<Self> {
        validate_transport(&transport)?;
        identifier(&name, "name")?;
        identifier(&key, "key")?;
        Ok(Self {
            transport,
            name,
            key,
        })
    }

    /// Submit a command with up to three attempts. Reuse its ID after an ambiguous reply.
    pub async fn submit<I: Serialize>(
        &self,
        method: &str,
        invocation_id: &str,
        input: I,
    ) -> Result<ActorInvocation> {
        self.submit_with_max_attempts(method, invocation_id, input, 3)
            .await
    }

    pub async fn submit_with_max_attempts<I: Serialize>(
        &self,
        method: &str,
        invocation_id: &str,
        input: I,
        max_attempts: u32,
    ) -> Result<ActorInvocation> {
        identifier(method, "method")?;
        if !(1..=100).contains(&max_attempts) {
            return Err(invalid("maxAttempts must be between 1 and 100"));
        }
        let mut input = serde_json::to_value(input)?;
        input.sort_all_objects();
        let record = self
            .request(
                invocation_id,
                json!({"action":"submit", "method":method,
            "maxAttempts":max_attempts, "input":encode(&input)?}),
            )
            .await?;
        if record.method != method || record.input != input || record.max_attempts != max_attempts {
            return Err(malformed_reply("inconsistent actor submission"));
        }
        Ok(record)
    }

    pub async fn get(&self, invocation_id: &str) -> Result<ActorInvocation> {
        self.request(invocation_id, json!({"action":"get"})).await
    }

    /// Cancel any unfinished invocation. The most recent committed checkpoint survives.
    pub async fn cancel(&self, invocation_id: &str) -> Result<ActorInvocation> {
        let record = self
            .request(invocation_id, json!({"action":"cancel"}))
            .await?;
        if !record.status.is_terminal() {
            return Err(malformed_reply("actor cancellation still pending"));
        }
        Ok(record)
    }

    /// Park a queued invocation until a matching resume or cancellation.
    /// A running handler must use [`ActorContext::suspend`] to release its lease.
    pub async fn suspend(&self, invocation_id: &str, wait_id: &str) -> Result<ActorInvocation> {
        identifier(wait_id, "waitId")?;
        self.request(invocation_id, json!({"action":"suspend", "waitId":wait_id}))
            .await
    }

    /// Resume the matching wait. The next claim receives the value, including
    /// after a lease loss before the worker checkpoints it.
    pub async fn resume<T: Serialize>(
        &self,
        invocation_id: &str,
        wait_id: &str,
        value: T,
    ) -> Result<ActorInvocation> {
        identifier(wait_id, "waitId")?;
        self.request(
            invocation_id,
            json!({"action":"resume", "waitId":wait_id, "value":encode(&serde_json::to_value(value)?)?}),
        )
        .await
    }

    /// Persist an instruction for the next handler entry. A running handler
    /// can use `ActorContext::steer` when it owns the invocation.
    pub async fn steer<T: Serialize>(
        &self,
        invocation_id: &str,
        instruction: T,
    ) -> Result<ActorInvocation> {
        self.request(
            invocation_id,
            json!({"action":"steer", "instruction":encode(&serde_json::to_value(instruction)?)?}),
        )
        .await
    }

    /// Submit a stable child call to another actor. Use a child ID derived
    /// from the parent invocation so retries do not create another call.
    pub async fn call_actor<I: Serialize>(
        &self,
        target_name: &str,
        target_key: &str,
        method: &str,
        child_invocation_id: &str,
        input: I,
    ) -> Result<ActorInvocation> {
        let child = ActorClient::new(
            self.transport.clone(),
            target_name.to_owned(),
            target_key.to_owned(),
        )?;
        child.submit(method, child_invocation_id, input).await
    }

    /// Start a workflow as a durable child of this actor. Reusing the workflow
    /// ID on a retry returns the original workflow handle.
    pub async fn start_workflow<T: Serialize>(
        &self,
        workflow_id: &str,
        function: &str,
        args: &T,
    ) -> Result<Handle> {
        identifier(workflow_id, "workflowId")?;
        identifier(function, "function")?;
        let target = format!("nats://{}", worker_subject(self.transport.origin()));
        let options = CreateOptions::new(workflow_id, i64::MAX)
            .tag("workflow:target", &target)
            .tag("workflow:fn", function)
            .param(crate::codec::encode(args)?);
        let (_, handle) = PromiseClient::new(self.transport.clone())
            .create(options)
            .await?;
        Ok(handle)
    }

    async fn request(&self, id: &str, fields: Json) -> Result<ActorInvocation> {
        Ok(self.request_data(id, fields).await?.0)
    }

    async fn request_data(&self, id: &str, mut fields: Json) -> Result<(ActorInvocation, Json)> {
        identifier(id, "invocationId")?;
        fields["name"] = json!(self.name);
        fields["key"] = json!(self.key);
        fields["invocationId"] = json!(id);
        let mut data = self.transport.send(KIND, fields).await?.data;
        let instructions = data
            .get_mut("instructions")
            .map(Json::take)
            .unwrap_or(Json::Null);
        if data.get("turnToken").is_some() || data.get("state").is_some() {
            return Err(malformed_reply("unexpected actor lease"));
        }
        let record = ActorInvocation::parse(data)?;
        if record.name != self.name || record.key != self.key || record.invocation_id != id {
            return Err(malformed_reply("wrong actor invocation"));
        }
        Ok((record, instructions))
    }
}

struct Lease {
    actor: ActorClient,
    token: String,
    id: String,
    attempt: u32,
}

impl Lease {
    async fn send(&self, fields: Json) -> Result<ActorInvocation> {
        Ok(self.request(fields).await?.0)
    }

    async fn request(&self, mut fields: Json) -> Result<(ActorInvocation, Json)> {
        fields["turnToken"] = json!(self.token);
        let (record, instructions) = self.actor.request_data(&self.id, fields).await?;
        if record.attempt != self.attempt {
            return Err(malformed_reply("wrong actor attempt"));
        }
        Ok((record, instructions))
    }

    async fn maintain<T>(
        &self,
        duration: Duration,
        mut started: Instant,
        work: impl std::future::Future<Output = T>,
    ) -> Result<T> {
        tokio::pin!(work);
        loop {
            let deadline = started + duration;
            let now = Instant::now();
            if now >= deadline {
                return Err(ClientError::ObjectTurnLost);
            }
            tokio::select! {
                biased;
                _ = sleep_until(now + (deadline - now) / 3) => {
                    if Instant::now() >= deadline {
                        return Err(ClientError::ObjectTurnLost);
                    }
                    started = Instant::now();
                    let renew = self.send(json!({"action":"renew", "leaseMs":duration.as_millis()}));
                    let record = timeout_at(deadline,renew).await.map_err(|_|ClientError::ObjectTurnLost)??;
                    if record.status != ActorStatus::Running {
                        return Err(ClientError::ObjectTurnLost);
                    }
                }
                result = &mut work => {
                    if Instant::now() >= deadline {
                        return Err(ClientError::ObjectTurnLost);
                    }
                    return Ok(result);
                }
            }
        }
    }
}

/// A mutable draft for a single attempt. Checkpoints and completion share the object's state.
pub struct ActorContext<S> {
    pub state: S,
    invocation: ActorInvocation,
    lease: Arc<Lease>,
    uncertain: bool,
    read_through: Option<u32>,
}

impl<S: Serialize + DeserializeOwned> ActorContext<S> {
    fn active(&self) -> Result<()> {
        if self.uncertain || self.invocation.status != ActorStatus::Running {
            return Err(ClientError::ObjectTurnLost);
        }
        Ok(())
    }

    /// The current attempt's invocation, including the last acknowledged progress.
    pub fn invocation(&self) -> &ActorInvocation {
        &self.invocation
    }

    /// Publish the current draft and progress together, retaining the key for this invocation.
    pub async fn checkpoint<P: Serialize>(&mut self, progress: P) -> Result<()> {
        self.checkpoint_with_messages(progress, &[]).await
    }

    /// Commit state, progress and outgoing message intents in one origin revision.
    pub async fn checkpoint_with_messages<P: Serialize>(
        &mut self,
        progress: P,
        messages: &[ActorMessage],
    ) -> Result<()> {
        self.active()?;
        let progress = serde_json::to_value(progress)?;
        let index = self.invocation.checkpoint_index;
        let mut request = json!({"action":"checkpoint","checkpointIndex":index,
            "state":encode(&self.state)?,"progress":encode(&progress)?,"messages":messages});
        self.acknowledge(&mut request);
        // Even dropping the checkpoint future can leave a committed update with no reply.
        self.uncertain = true;
        let record = self.lease.send(request).await?;
        if record.status != ActorStatus::Running
            || Some(record.checkpoint_index) != index.checked_add(1)
            || record.progress.as_ref() != Some(&progress)
        {
            return Err(malformed_reply("inconsistent actor checkpoint"));
        }
        self.invocation = record;
        self.read_through = self.read_through.map(|_| 0);
        self.uncertain = false;
        Ok(())
    }

    /// Suspend the invocation and release its lease. The returned error is a
    /// control signal for the worker and must be propagated by the handler.
    pub async fn suspend(&mut self, wait_id: &str) -> Result<()> {
        self.active()?;
        identifier(wait_id, "waitId")?;
        self.uncertain = true;
        let record = self
            .lease
            .send(json!({"action":"suspend", "waitId":wait_id}))
            .await?;
        if record.status != ActorStatus::Suspended || record.wait_id.as_deref() != Some(wait_id) {
            return Err(malformed_reply("inconsistent actor suspension"));
        }
        self.invocation = record;
        self.uncertain = false;
        Err(ClientError::ActorSuspended)
    }

    /// Add an in-turn steering instruction while retaining ownership.
    pub async fn steer<T: Serialize>(&mut self, instruction: T) -> Result<()> {
        self.active()?;
        let record = self
            .lease
            .send(json!({
                "action":"steer",
                "instruction":encode(&serde_json::to_value(instruction)?)?
            }))
            .await?;
        self.invocation = record;
        Ok(())
    }

    /// Atomically record an outgoing message intent with the current actor
    /// revision. The engine currently retains and deduplicates this intent.
    /// Recipient delivery and redelivery require the future actor dispatcher.
    pub async fn send<T: Serialize>(
        &mut self,
        message_id: &str,
        target_name: &str,
        target_key: &str,
        payload: T,
    ) -> Result<()> {
        self.active()?;
        identifier(message_id, "messageId")?;
        identifier(target_name, "targetName")?;
        identifier(target_key, "targetKey")?;
        let record = self
            .lease
            .send(json!({
                "action":"send", "messageId":message_id, "targetName":target_name,
                "targetKey":target_key, "payload":encode(&serde_json::to_value(payload)?)?
            }))
            .await?;
        self.invocation = record;
        Ok(())
    }

    /// Submit a stable child invocation from the current actor attempt.
    pub async fn call_actor<I: Serialize>(
        &self,
        target_name: &str,
        target_key: &str,
        method: &str,
        child_invocation_id: &str,
        input: I,
    ) -> Result<ActorInvocation> {
        self.active()?;
        self.lease
            .actor
            .call_actor(target_name, target_key, method, child_invocation_id, input)
            .await
    }

    /// Start a durable workflow with a stable ID from the actor attempt.
    pub async fn start_workflow<T: Serialize>(
        &self,
        workflow_id: &str,
        function: &str,
        args: &T,
    ) -> Result<Handle> {
        self.active()?;
        self.lease
            .actor
            .start_workflow(workflow_id, function, args)
            .await
    }
}

type Handler<S> = Box<
    dyn for<'a> Fn(&'a mut ActorContext<S>, Json) -> BoxFuture<'a, Result<Value>> + Send + Sync,
>;

/// Pulls only registered actor methods. A dropped attempt is retried after lease expiry.
pub struct ActorWorker<S> {
    transport: Arc<Transport>,
    name: String,
    initial: Value,
    lease: Duration,
    handlers: Vec<(String, Handler<S>)>,
    cursor: AtomicUsize,
}

impl<S: Serialize + DeserializeOwned + Send + 'static> ActorWorker<S> {
    pub(crate) fn new(transport: Arc<Transport>, definition: &ObjectDefinition<S>) -> Result<Self> {
        validate_transport(&transport)?;
        Ok(Self {
            name: definition.name.clone(),
            transport,
            initial: encode(&definition.initial_state)?,
            lease: Duration::from_secs(30),
            handlers: Vec::new(),
            cursor: AtomicUsize::new(0),
        })
    }

    pub fn with_lease(mut self, duration: Duration) -> Result<Self> {
        if !(1_000..=300_000).contains(&duration.as_millis())
            || !duration.subsec_nanos().is_multiple_of(1_000_000)
        {
            return Err(invalid("lease must be 1000 to 300000 whole milliseconds"));
        }
        self.lease = duration;
        Ok(self)
    }

    /// Register a method on all keys. Return `ClientError::ActorTerminal` to end retries.
    pub fn register<I, R, F>(&mut self, method: impl Into<String>, handler: F) -> Result<()>
    where
        I: DeserializeOwned + 'static,
        R: Serialize + DeserializeOwned + 'static,
        F: for<'a> Fn(&'a mut ActorContext<S>, I) -> BoxFuture<'a, Result<R>>
            + Send
            + Sync
            + 'static,
    {
        let method = method.into();
        identifier(&method, "method")?;
        if self.handlers.iter().any(|(name, _)| *name == method) {
            return Err(invalid("duplicate actor method"));
        }
        self.handlers.push((
            method,
            Box::new(move |ctx, input| {
                let input = serde_json::from_value(input);
                let work = input.map(|value| handler(ctx, value));
                Box::pin(async move { encode(&work?.await?) })
            }),
        ));
        Ok(())
    }

    /// Execute one eligible invocation attempt, returning `None` when all methods are idle.
    pub async fn run_once(&self) -> Result<Option<ActorInvocation>> {
        if self.handlers.is_empty() {
            return Err(invalid("register at least one actor method"));
        }
        let offset = self.cursor.fetch_add(1, Ordering::Relaxed) % self.handlers.len();
        for (method, handler) in self.handlers[offset..]
            .iter()
            .chain(&self.handlers[..offset])
        {
            let started = Instant::now();
            let request = json!({"name": self.name,"action":"claim","method":method,"leaseMs":self.lease.as_millis()});
            let mut data = self.transport.send(KIND, request).await?.data;
            if data == json!({"status":"idle"}) {
                continue;
            }
            let token = data["turnToken"]
                .as_str()
                .filter(|s| !s.is_empty() && !s.contains('\0'))
                .ok_or_else(|| malformed_reply("missing actor token"))?
                .to_owned();
            let state = data
                .get_mut("state")
                .map(|value| serde_json::from_value(value.take()))
                .transpose()
                .map_err(ClientError::MalformedReply)?;
            let invocation = ActorInvocation::parse(data)?;
            if invocation.name != self.name
                || invocation.method != *method
                || invocation.status != ActorStatus::Running
            {
                return Err(malformed_reply("wrong actor claim"));
            }
            let lease = Arc::new(Lease {
                actor: ActorClient::new(
                    self.transport.clone(),
                    self.name.clone(),
                    invocation.key.clone(),
                )?,
                token,
                id: invocation.invocation_id.clone(),
                attempt: invocation.attempt,
            });
            let input = invocation.input.clone();
            let mut ctx = ActorContext {
                state: decode(state.as_ref().unwrap_or(&self.initial))?,
                invocation,
                lease: lease.clone(),
                uncertain: false,
                read_through: None,
            };
            let result = lease
                .maintain(self.lease, started, async {
                    handler(&mut ctx, input).await
                })
                .await?;
            if ctx.uncertain {
                return Err(result.err().unwrap_or(ClientError::ObjectTurnLost));
            }
            if ctx.invocation.status != ActorStatus::Running {
                return Ok(Some(ctx.invocation));
            }
            let index = ctx.invocation.checkpoint_index;
            let (mut request, expected) = match result {
                Err(ClientError::ActorSuspended) => return Err(ClientError::ActorSuspended),
                Ok(value) => (
                    json!({"action":"complete","checkpointIndex":index,
                    "state":encode(&ctx.state)?,"result":value}),
                    ActorStatus::Succeeded,
                ),
                Err(ClientError::ObjectTurnLost) => return Err(ClientError::ObjectTurnLost),
                Err(error) => {
                    let retry = !matches!(error, ClientError::ActorTerminal);
                    let expected = if retry && ctx.invocation.attempt < ctx.invocation.max_attempts
                    {
                        ActorStatus::Queued
                    } else {
                        ActorStatus::Failed
                    };
                    (json!({"action":"fail","retryable":retry}), expected)
                }
            };
            if expected == ActorStatus::Succeeded {
                ctx.acknowledge(&mut request);
            }
            let settled = lease.send(request).await?;
            let raced = expected == ActorStatus::Succeeded
                && ctx.read_through.is_some()
                && settled.status == ActorStatus::Queued;
            if (!raced && settled.status != expected) || settled.checkpoint_index != index {
                return Err(malformed_reply("inconsistent actor outcome"));
            }
            return Ok(Some(settled));
        }
        Ok(None)
    }

    /// Serve until dropped or a transport or protocol error occurs. Run multiple
    /// workers for concurrent keys. A lost attempt never releases a replacement.
    pub async fn run(&self) -> Result<()> {
        loop {
            match self.run_once().await {
                Ok(None) => sleep(Duration::from_millis(50)).await,
                Ok(Some(_)) | Err(ClientError::ObjectTurnLost) => (),
                Err(e) => return Err(e),
            }
        }
    }
}
