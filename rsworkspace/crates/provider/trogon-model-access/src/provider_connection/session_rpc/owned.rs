//! In-process Session turn for one Ready owner already admitted on the
//! installed endpoint. The handle cannot choose a different person, model,
//! project or connection: those come from the authorized slot.

use futures_util::future::BoxFuture;

use grpc_nats_micro::{ContentType, ServiceFault};
use tokio_util::sync::CancellationToken;
use trogon_decider_runtime::StreamPosition;
use uuid::Uuid;

use super::super::settings_rpc::{self, unavailable};
use super::{Caller, Request, Response, denied, matches, valid_request};

/// Sealed answer from the owner's exact installed Ready Session.
#[derive(PartialEq, Eq)]
pub struct OwnedSessionReply {
    pub model: String,
    pub text: String,
}

impl std::fmt::Debug for OwnedSessionReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnedSessionReply").finish_non_exhaustive()
    }
}

type Dispatch = Box<dyn FnOnce(Vec<u8>) -> BoxFuture<'static, Result<Vec<u8>, ServiceFault>> + Send + Sync>;

/// One non-cloneable owner handle bound to the installed `Arc<Turns>`.
///
/// The supervised callback may spend this handle once. Leaving the callback
/// retires even a handle moved into a separate task.
pub struct OwnedSessionTurn {
    dispatch: Dispatch,
    live: CancellationToken,
    project: String,
    connection: String,
}

impl OwnedSessionTurn {
    pub(super) fn bind(
        turns: impl settings_rpc::Operation,
        project: String,
        connection: String,
        caller: Caller,
    ) -> Self {
        Self {
            dispatch: Box::new(move |bytes| Box::pin(settings_rpc::invoke_owned(turns, caller, bytes))),
            live: CancellationToken::new(),
            project,
            connection,
        }
    }

    /// Cancel admission when the guard drops. Keep the handle value only inside
    /// the supervised callback that owns this guard.
    #[must_use = "dropping the guard retires the owned Session turn"]
    pub(super) fn retire_on_drop(&self) -> tokio_util::sync::DropGuard {
        self.live.clone().drop_guard()
    }

    /// Run one text turn on the bound Session. Only the connection revision,
    /// turn id and prompt are taken from the owner.
    pub async fn run(
        self,
        revision: StreamPosition,
        turn_id: Uuid,
        prompt: impl Into<String>,
    ) -> Result<OwnedSessionReply, ServiceFault> {
        if self.live.is_cancelled() {
            return Err(denied());
        }
        let request = Request {
            parent_node_id: self.project,
            connection_id: self.connection,
            expected_revision: revision.as_u64(),
            turn_id: turn_id.to_string(),
            prompt: prompt.into(),
        };
        if !valid_request(&request) {
            return Err(ServiceFault::invalid_argument("invalid Session turn"));
        }
        let encoding = ContentType::Protobuf;
        let bytes = encoding.encode(&request).map_err(|_| unavailable())?;
        let reply = tokio::select! {
            biased;
            () = self.live.cancelled() => return Err(denied()),
            result = (self.dispatch)(bytes) => result?,
        };
        if self.live.is_cancelled() {
            return Err(denied());
        }
        let response: Response = encoding.decode(&reply).map_err(|_| unavailable())?;
        if !matches(&request, &response) {
            return Err(unavailable());
        }
        Ok(OwnedSessionReply {
            model: response.model,
            text: response.text,
        })
    }
}

#[cfg(test)]
mod tests;
