use std::future::Future;
use std::ops::AsyncFnOnce;
use std::sync::Arc;
use std::time::Duration;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::json;
use tokio::time::{sleep, sleep_until, timeout, timeout_at, Instant};

use super::{invalid, ClientError, ObjectContext, ObjectHandle, Outcome, Result};
use crate::error::malformed_reply;
use crate::network::Transport;

pub const OBJECT_TURN_CAPABILITY: &str = "object.turn.v1";
pub const OBJECT_TURN_FIFO_CAPABILITY: &str = "object.turn.fifo.v1";

/// Lease renewal and acquisition limits for exclusive calls on one handle.
#[derive(Clone, Copy, Debug)]
pub struct ObjectTurnOptions {
    /// A whole number of milliseconds between one second and five minutes.
    pub lease: Duration,
    /// Bounds the wait for admission, independently of the handler duration.
    pub wait_timeout: Duration,
}

impl Default for ObjectTurnOptions {
    fn default() -> Self {
        Self {
            lease: Duration::from_secs(30),
            wait_timeout: Duration::from_secs(60),
        }
    }
}

impl<S> ObjectHandle<S> {
    /// Set the bounds for future exclusive calls. Optimistic calls are unaffected.
    pub fn with_turn_options(mut self, options: ObjectTurnOptions) -> Result<Self> {
        if !(1_000..=300_000).contains(&options.lease.as_millis())
            || !options.lease.subsec_nanos().is_multiple_of(1_000_000)
        {
            return Err(invalid("lease must be 1000 to 300000 whole milliseconds"));
        }
        if options.wait_timeout.is_zero()
            || Instant::now().checked_add(options.wait_timeout).is_none()
        {
            return Err(invalid("invalid turn wait timeout"));
        }
        self.turn_options = options;
        Ok(self)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TurnResponse {
    granted: bool,
    turn_token: Option<String>,
    position: Option<u32>,
}

// Cancellation can happen while waiting for admission or while holding the lease.
// Change the cleanup request synchronously with the grant to cover both cases.
struct TurnGuard {
    transport: Arc<Transport>,
    cleanup: Option<serde_json::Value>,
}

impl TurnGuard {
    async fn send(transport: &Transport, request: &serde_json::Value) {
        let _ = timeout(
            Duration::from_secs(2),
            transport.send("object.turn", request),
        )
        .await;
    }

    async fn release(&mut self) {
        if let Some(request) = &self.cleanup {
            Self::send(&self.transport, request).await;
            self.cleanup = None;
        }
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        if let (Some(request), Ok(runtime)) =
            (self.cleanup.take(), tokio::runtime::Handle::try_current())
        {
            let transport = self.transport.clone();
            runtime.spawn(async move { Self::send(&transport, &request).await });
        }
    }
}

struct Lease<'a> {
    guard: TurnGuard,
    name: &'a str,
    key: &'a str,
    token: String,
    duration: Duration,
    acquired: Instant,
}

impl<'a> Lease<'a> {
    async fn acquire<S>(object: &'a ObjectHandle<S>) -> Result<Self> {
        let duration = object.turn_options.lease;
        let name = object.name.as_str();
        let key = object.key.as_str();
        let waiter_id = crate::wire::new_corr_id();
        let mut guard = TurnGuard {
            transport: object.transport.clone(),
            cleanup: Some(json!({"name":name,"key":key,"action":"withdraw","waiterId":waiter_id})),
        };
        let mut request = json!({"name":name,"key":key,"action":"enqueue",
            "leaseMs":duration.as_millis(),"waiterId":waiter_id});
        timeout(object.turn_options.wait_timeout, async move {
            loop {
                // Using the start of the request bounds the clock budget conservatively.
                let acquired = Instant::now();
                let reply = guard.transport.send("object.turn", &request).await?;
                let response: TurnResponse =
                    serde_json::from_value(reply.data).map_err(ClientError::MalformedReply)?;
                match (response.granted, response.turn_token, response.position) {
                    (true, Some(token), None) if !token.is_empty() && !token.contains('\0') => {
                        guard.cleanup = Some(
                            json!({"name":name,"key":key,"action":"release","turnToken":token}),
                        );
                        return Ok(Self {
                            guard,
                            name,
                            key,
                            token,
                            duration,
                            acquired,
                        });
                    }
                    (false, None, Some(1..)) => {
                        request["action"] = json!("poll");
                        sleep(Duration::from_millis(50)).await;
                    }
                    (false, None, None) if request["action"] == "poll" => {
                        return Err(ClientError::ObjectTurnLost);
                    }
                    _ => return Err(malformed_reply("invalid turn acquisition")),
                }
            }
        })
        .await
        .map_err(|_| ClientError::ObjectTurnTimeout)?
    }

    // Polling the work and heartbeat in the same future ties renewal to caller lifetime.
    async fn maintain<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let request = json!({"name":self.name,"key":self.key,"action":"renew",
            "turnToken":self.token,"leaseMs":self.duration.as_millis()});
        let mut start = self.acquired;
        tokio::pin!(work);
        loop {
            let expires = start + self.duration;
            let now = Instant::now();
            if now >= expires {
                return Err(ClientError::ObjectTurnLost);
            }
            // A slow renewal must leave the handler a chance to make progress.
            let renew_at = now + (expires - now) / 3;
            tokio::select! {
                biased;
                _ = sleep_until(renew_at) => {
                    start = Instant::now();
                    let response = timeout_at(expires, self.guard.transport.send("object.turn", &request))
                        .await.map_err(|_| ClientError::ObjectTurnLost)??;
                    let reply: TurnResponse = serde_json::from_value(response.data)
                        .map_err(ClientError::MalformedReply)?;
                    match (reply.granted, reply.turn_token.as_deref(), reply.position) {
                        (true, Some(token), None) if token == self.token => (),
                        (false, None, None) => return Err(ClientError::ObjectTurnLost),
                        _ => return Err(malformed_reply("invalid turn renewal")),
                    }
                }
                result = &mut work => return result,
            }
        }
    }
}

impl<S: Serialize + DeserializeOwned> ObjectHandle<S> {
    /// Wait for exclusive ownership in engine enqueue order, then run the handler at most once for this invocation.
    /// The handler may await work. External effects still need their own idempotency keys.
    pub async fn call_exclusive<I, R>(
        &self,
        method: &str,
        input: I,
        command_id: Option<&str>,
        handler: impl AsyncFnOnce(ObjectContext<'_, S>, I) -> Result<R>,
    ) -> Result<R>
    where
        I: Serialize + DeserializeOwned,
        R: Serialize + DeserializeOwned,
    {
        let input = serde_json::to_value(input)?;
        let hash = self.command_hash(method, Some(&input), command_id)?;
        let arg = serde_json::from_value(input)?;
        self.exclusive_update(command_id, hash, async move |ctx| handler(ctx, arg).await)
            .await
    }

    /// Like [Self::call_exclusive], with no input instead of a JSON null.
    pub async fn call_exclusive_no_input<R: Serialize + DeserializeOwned>(
        &self,
        method: &str,
        command_id: Option<&str>,
        handler: impl AsyncFnOnce(ObjectContext<'_, S>) -> Result<R>,
    ) -> Result<R> {
        let hash = self.command_hash(method, None, command_id)?;
        self.exclusive_update(command_id, hash, handler).await
    }

    async fn exclusive_update<R: Serialize + DeserializeOwned>(
        &self,
        command_id: Option<&str>,
        hash: Option<String>,
        handler: impl AsyncFnOnce(ObjectContext<'_, S>) -> Result<R>,
    ) -> Result<R> {
        let mut lease = Lease::acquire(self).await?;
        let preparation = lease
            .maintain(async {
                let snapshot = self.get(command_id).await?;
                if let Some(receipt) = snapshot.receipt.as_ref() {
                    return receipt
                        .recall(hash.as_deref(), snapshot.version)
                        .map(Prepared::Recalled);
                }
                let mut state = self.state(&snapshot)?;
                let result = handler(ObjectContext {
                    key: &self.key,
                    state: &mut state,
                })
                .await?;
                Ok(Prepared::Write {
                    version: snapshot.version,
                    state,
                    result,
                })
            })
            .await;

        let outcome = match preparation {
            Ok(Prepared::Recalled(value)) => Ok(Outcome::Duplicate(value)),
            Ok(Prepared::Write {
                version,
                state,
                result,
            }) => {
                self.commit(
                    version,
                    &state,
                    result,
                    command_id,
                    hash.as_deref(),
                    Some(&lease.token),
                )
                .await
            }
            Err(error) => Err(error),
        };
        if matches!(outcome, Ok(Outcome::Applied(_))) {
            lease.guard.cleanup = None;
        } else {
            lease.guard.release().await;
        }
        match outcome? {
            Outcome::Stale => Err(ClientError::ObjectTurnLost),
            Outcome::Duplicate(value) | Outcome::Applied(value) => Ok(value),
        }
    }
}

enum Prepared<S, R> {
    Recalled(R),
    Write { version: u64, state: S, result: R },
}
