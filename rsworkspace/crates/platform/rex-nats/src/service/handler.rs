mod command;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use buffa::{Message, MessageField};
use buffa_types::google::protobuf::Timestamp;
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use trogon_identity_types::SubjectPrincipal;
use trogonai_proto::rex::v1::ProjectionState as ProjectionStateProto;
use trogonai_proto::rex::v1::*;

use crate::authorizer::{AuthorizationRequest, Authorizer, Decision};
use crate::constants::{DEFAULT_SCREEN_PAGE_BYTES, MAX_INPUT_BYTES};
use crate::projection::{
    Projection, ProjectionError, ProjectionState, ProjectionStatus, SnapshotId, SnapshotPage, SnapshotRequest,
    StateEpoch,
};
use crate::rex_client::{RexClient, RexMethod, RexRequest, params};
use crate::subjects::{AdapterMethod, SessionKey, SubjectTarget};

use super::RexAdapterServiceConfig;
use super::fault::{self, permission_denied, projection_fault, request_malformed, target_mismatch};
use super::mapping;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthorizationState {
    Allowed,
    Denied,
    NeedsSession,
}

macro_rules! dispatch {
    ($handler:ident, $content_type:ident, $bytes:ident, $($method:ident => $request:ty, $operation:ident;)+) => {
        match $handler.method {
            $(
                AdapterMethod::$method => {
                    let request: $request = $content_type.decode($bytes).map_err(|_| request_malformed())?;
                    let invocation = Invocation {
                        endpoint: $handler,
                        status: $handler.projection.status(),
                    };
                    if let Some(context) = request.context.as_option() {
                        invocation.validate_context(context)?;
                    }
                    let response = invocation.$operation(request).await?;
                    $content_type.encode(&response).map_err(|_| {
                        fault::fault(
                            trogonai_proto::google::rpc::Code::INTERNAL,
                            "HOST_INTERNAL",
                            "The adapter could not encode the response.",
                            [],
                        )
                    })
                }
            )+
        }
    };
}

pub(crate) struct RexHandler {
    pub(crate) config: RexAdapterServiceConfig,
    pub(crate) rex_client: Arc<dyn RexClient>,
    pub(crate) projection: Arc<dyn Projection>,
    pub(crate) authorizer: Arc<dyn Authorizer>,
    pub(crate) principal: SubjectPrincipal,
    pub(crate) target: SubjectTarget,
    pub(crate) method: AdapterMethod,
    pub(crate) authorization: AuthorizationState,
}

impl EndpointHandler for RexHandler {
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            if self.authorization == AuthorizationState::Denied {
                return Err(permission_denied(self.method));
            }

            dispatch!(self, content_type, request_bytes,
                ListSessions => ListSessionsRequest, list_sessions;
                OpenSession => OpenSessionRequest, open_session;
                GetHostStatus => GetHostStatusRequest, get_host_status;
                GetStateSnapshot => GetStateSnapshotRequest, get_state_snapshot;
                ListWindows => ListWindowsRequest, list_windows;
                ListBlocks => ListBlocksRequest, list_blocks;
                OpenWindow => OpenWindowRequest, open_window;
                OpenPane => OpenPaneRequest, open_pane;
                CloseSession => CloseSessionRequest, close_session;
                RenameSession => RenameSessionRequest, rename_session;
                CloseWindow => CloseWindowRequest, close_window;
                RenameWindow => RenameWindowRequest, rename_window;
                CloseBlock => CloseBlockRequest, close_block;
                ReadScreen => ReadScreenRequest, read_screen;
                SendInput => SendInputRequest, send_input;
                SendKeys => SendKeysRequest, send_keys;
                RenameBlock => RenameBlockRequest, rename_block;
                GetProgramStatus => GetProgramStatusRequest, get_program_status;
            )
        })
    }
}

/// Keep the epoch check and every Rex dispatch in one request bound to the
/// same projection observation, even across asynchronous grant checks.
struct Invocation<'a> {
    endpoint: &'a RexHandler,
    status: ProjectionStatus,
}

impl Invocation<'_> {
    async fn list_sessions(&self, request: ListSessionsRequest) -> Result<ListSessionsResponse, ServiceFault> {
        let (snapshot, freshness) = self
            .read_snapshot::<HostSnapshot>(None, request.context.as_option())
            .await
            .map_err(projection_fault)?;
        let sessions = snapshot
            .sessions
            .iter()
            .map(|session| SessionSummary {
                session_id: session.session_id.clone(),
                display_name: session.display_name.clone(),
            })
            .collect();
        Ok(ListSessionsResponse {
            sessions,
            freshness: MessageField::some(freshness),
        })
    }

    async fn open_session(&self, request: OpenSessionRequest) -> Result<OpenSessionResponse, ServiceFault> {
        let mut command = command::CreateSession {
            label: request.display_name,
            initial_windows: mapping::initial_windows(&request.initial_windows),
            idempotency_key: None,
        };
        command.idempotency_key = self.idempotency_key(request.idempotency_key.as_deref(), &command)?;
        let reply = self.call_rex("session.create", command).await?;
        let initial_windows = reply
            .get("initial_windows")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        Ok(OpenSessionResponse {
            session_id: mapping::json_string(&reply, "session_id"),
            window_ids: initial_windows
                .iter()
                .filter_map(|window| mapping::json_string(window, "window_id"))
                .collect(),
            block_ids: initial_windows
                .iter()
                .flat_map(|window| string_array(window, "block_ids"))
                .collect(),
            session_revision: initial_windows
                .first()
                .and_then(|window| mapping::json_u64(window, "revision")),
            freshness: MessageField::none(),
        })
    }

    async fn get_host_status(&self, _request: GetHostStatusRequest) -> Result<GetHostStatusResponse, ServiceFault> {
        let status = &self.status;
        let identity = status.identity.as_ref();
        Ok(GetHostStatusResponse {
            host_id: Some(self.host_id().to_owned()),
            rex_instance_id: Some(
                identity
                    .map_or(&self.endpoint.config.rex_instance_id, |id| &id.rex_instance_id)
                    .clone(),
            ),
            rex_version: Some(
                identity
                    .map_or(&self.endpoint.config.rex_version, |id| &id.rex_version)
                    .clone(),
            ),
            api_revision: Some(identity.map_or(self.endpoint.config.api_revision, |id| id.api_revision)),
            api_min_revision: Some(self.endpoint.config.api_min_revision),
            api_server_revision: Some(
                identity.map_or(self.endpoint.config.api_server_revision, |id| id.api_server_revision),
            ),
            adapter_version: Some(self.endpoint.config.adapter_version.clone()),
            state_epoch: Some(status.state_epoch.to_string()),
            projection_state: Some(projection_state(status.state).into()),
            host_revision: Some(status.host_revision.get()),
            supported_methods: self.endpoint.config.supported_methods.clone(),
            observed_at: MessageField::some(now()),
        })
    }

    async fn get_state_snapshot(
        &self,
        request: GetStateSnapshotRequest,
    ) -> Result<GetStateSnapshotResponse, ServiceFault> {
        let session = match &self.endpoint.target {
            SubjectTarget::Host => match request.session_id.as_deref().filter(|value| !value.is_empty()) {
                Some(session_id) => {
                    let key = session_id
                        .strip_prefix("session:")
                        .and_then(|key| SessionKey::new(key).ok())
                        .ok_or_else(request_malformed)?;
                    Some(key)
                }
                None => None,
            },
            SubjectTarget::Session(expected) => {
                self.require_session_target(request.session_id.as_deref(), expected)?;
                Some(expected.clone())
            }
            _ => return Err(target_mismatch()),
        };
        let snapshot_id = request
            .snapshot_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|value| SnapshotId::new(value).map_err(|_| request_malformed()))
            .transpose()?;
        let page = self
            .snapshot(session, snapshot_id, request.part.unwrap_or(0))
            .await
            .map_err(projection_fault)?;
        check_epoch(request.context.as_option(), &page.state_epoch).map_err(projection_fault)?;
        Ok(GetStateSnapshotResponse {
            freshness: MessageField::some(snapshot_freshness(&page)),
            snapshot_id: Some(page.snapshot_id.to_string()),
            state_epoch: Some(page.state_epoch.to_string()),
            host_revision: Some(page.host_revision.get()),
            rex_instance_id: Some(page.rex_instance_id),
            part: Some(page.part),
            parts: Some(page.parts),
            sha256: Some(page.sha256),
            payload: Some(page.payload.to_vec()),
        })
    }

    async fn list_windows(&self, request: ListWindowsRequest) -> Result<ListWindowsResponse, ServiceFault> {
        let expected = self.session_target()?;
        self.require_session_target(request.session_id.as_deref(), expected)?;
        let (snapshot, freshness) = self
            .read_snapshot::<SessionSnapshot>(Some(expected.clone()), request.context.as_option())
            .await
            .map_err(projection_fault)?;
        Ok(ListWindowsResponse {
            session_id: request.session_id,
            session_revision: snapshot.session_revision,
            windows: mapping::window_summaries(&snapshot),
            freshness: MessageField::some(freshness),
        })
    }

    async fn list_blocks(&self, request: ListBlocksRequest) -> Result<ListBlocksResponse, ServiceFault> {
        let expected = self.session_target()?;
        self.require_session_target(request.session_id.as_deref(), expected)?;
        let (snapshot, freshness) = self
            .read_snapshot::<SessionSnapshot>(Some(expected.clone()), request.context.as_option())
            .await
            .map_err(projection_fault)?;
        Ok(ListBlocksResponse {
            blocks: mapping::block_summaries(&snapshot, &request)?,
            session_id: request.session_id,
            freshness: MessageField::some(freshness),
        })
    }

    async fn open_window(&self, request: OpenWindowRequest) -> Result<OpenWindowResponse, ServiceFault> {
        let expected = self.session_target()?;
        let session_id = self.require_session_target(request.session_id.as_deref(), expected)?;
        let mut command = command::NewWindow {
            session_id,
            window_label: request.display_name,
            layout: request.layout.as_option().and_then(mapping::layout),
            focus: request.focus.unwrap_or(true),
            idempotency_key: None,
        };
        command.idempotency_key = self.idempotency_key(request.idempotency_key.as_deref(), &command)?;
        let reply = self.call_rex("session.new_window", command).await?;
        Ok(OpenWindowResponse {
            window_id: mapping::json_string(&reply, "window_id"),
            block_ids: string_array(&reply, "block_ids"),
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn open_pane(&self, request: OpenPaneRequest) -> Result<OpenPaneResponse, ServiceFault> {
        let expected = self.session_target()?;
        let session_id = self.require_session_target(request.session_id.as_deref(), expected)?;
        let mut command = command::NewSplit {
            session_id,
            anchor_id: request.anchor_id,
            window_id: request.window_id,
            direction: request
                .direction
                .as_ref()
                .and_then(|value| value.as_known())
                .map(mapping::split_direction_name),
            side: request.side.as_ref().and_then(|value| value.as_known()).map(split_side),
            layout: request.layout.as_option().and_then(mapping::layout),
            ratio: request.ratio,
            focus: request.focus.unwrap_or(false),
            idempotency_key: None,
        };
        command.idempotency_key = self.idempotency_key(request.idempotency_key.as_deref(), &command)?;
        let reply = self.call_rex("session.new_split", command).await?;
        Ok(OpenPaneResponse {
            anchor_id: mapping::json_string(&reply, "anchor_id"),
            block_ids: string_array(&reply, "block_ids"),
            split_ids: string_array(&reply, "split_ids"),
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn close_session(&self, request: CloseSessionRequest) -> Result<CloseSessionResponse, ServiceFault> {
        let expected = self.session_target()?;
        let session_id = self.require_session_target(request.session_id.as_deref(), expected)?;
        self.call_rex(
            "session.destroy",
            params::SessionDestroy {
                session_id,
                undoable: request.undoable.unwrap_or(false),
            },
        )
        .await?;
        Ok(CloseSessionResponse::default())
    }

    async fn rename_session(&self, request: RenameSessionRequest) -> Result<RenameSessionResponse, ServiceFault> {
        let expected = self.session_target()?;
        let session_id = self.require_session_target(request.session_id.as_deref(), expected)?;
        let reply = self
            .call_rex(
                "session.set_label",
                command::SetLabel {
                    session_id,
                    label: request.display_name,
                    expected_revision: request.expected_revision,
                },
            )
            .await?;
        Ok(RenameSessionResponse {
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn close_window(&self, request: CloseWindowRequest) -> Result<CloseWindowResponse, ServiceFault> {
        let session_id = self.require_session_id(request.session_id.as_deref())?;
        let expected = self.window_target()?;
        let window_id = self.require_window_target(request.window_id.as_deref(), expected)?;
        let reply = self
            .call_rex(
                "session.close_window",
                params::SessionCloseWindow {
                    session_id,
                    window_id,
                    undoable: request.undoable.unwrap_or(false),
                },
            )
            .await?;
        Ok(CloseWindowResponse {
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn rename_window(&self, request: RenameWindowRequest) -> Result<RenameWindowResponse, ServiceFault> {
        let session_id = self.require_session_id(request.session_id.as_deref())?;
        let expected = self.window_target()?;
        let window_id = self.require_window_target(request.window_id.as_deref(), expected)?;
        let reply = self
            .call_rex(
                "session.set_window_label",
                command::SetWindowLabel {
                    session_id,
                    window_id,
                    label: request.display_name,
                    expected_revision: request.expected_revision,
                },
            )
            .await?;
        Ok(RenameWindowResponse {
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn close_block(&self, request: CloseBlockRequest) -> Result<CloseBlockResponse, ServiceFault> {
        let session_id = self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        let block_id = self.require_block_target(request.block_id.as_deref(), expected)?;
        // Rex chooses its own undo period. Reject a custom duration before closing the block.
        if request.undoable_for_secs.unwrap_or_default() > 0 {
            return Err(fault::fault(
                trogonai_proto::google::rpc::Code::UNIMPLEMENTED,
                "REX_METHOD_UNSUPPORTED",
                "Rex cannot honor a custom block undo duration.",
                [("field", "undoable_for_secs".to_owned())],
            ));
        }
        self.call_rex(
            "block.close",
            params::BlockClose {
                session_id,
                block_id,
                keep_last: request.keep_last.unwrap_or(false),
                undoable: false,
            },
        )
        .await?;
        Ok(CloseBlockResponse::default())
    }

    async fn read_screen(&self, request: ReadScreenRequest) -> Result<ReadScreenResponse, ServiceFault> {
        let session_id = self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        let block_id = self.require_block_target(request.block_id.as_deref(), expected)?;
        self.authorize_session(request.session_id.as_deref(), request.context.as_option())
            .await?;
        let max_bytes = request
            .max_bytes
            .unwrap_or(DEFAULT_SCREEN_PAGE_BYTES)
            .clamp(1, 960 * 1024);
        let reply = match request.blob_id.unwrap_or(0) {
            0 => {
                self.call_rex(
                    "com.superlogical.terminal.format",
                    params::Terminal {
                        session_id,
                        block_id,
                        args: params::Format {
                            format: screen_format(request.format.as_ref()),
                            trim: request.trim.unwrap_or(true),
                            unwrap: request.unwrap.unwrap_or(true),
                            max_bytes,
                        },
                    },
                )
                .await?
            }
            id => {
                self.call_rex(
                    "com.superlogical.terminal.blob_read",
                    params::Terminal {
                        session_id,
                        block_id,
                        args: params::BlobRead {
                            id,
                            offset: request.offset.unwrap_or(0),
                            max_bytes,
                        },
                    },
                )
                .await?
            }
        };
        Ok(ReadScreenResponse {
            content: mapping::json_string(&reply, "content").or_else(|| mapping::json_string(&reply, "data")),
            format: request.format,
            blob_id: mapping::json_u64(&reply, "id"),
            total_bytes: mapping::json_u64(&reply, "total"),
            eof: mapping::json_bool(&reply, "eof"),
        })
    }

    async fn send_input(&self, request: SendInputRequest) -> Result<SendInputResponse, ServiceFault> {
        let session_id = self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        let block_id = self.require_block_target(request.block_id.as_deref(), expected)?;
        self.authorize_session(request.session_id.as_deref(), request.context.as_option())
            .await?;
        let text = request.text.as_deref().unwrap_or("");
        validate_input(text)?;
        let reply = self
            .call_rex(
                "com.superlogical.terminal.write",
                params::Terminal {
                    session_id,
                    block_id,
                    args: params::Write { data: text },
                },
            )
            .await?;
        Ok(SendInputResponse {
            bytes_written: mapping::json_u64(&reply, "bytes_written"),
        })
    }

    async fn send_keys(&self, request: SendKeysRequest) -> Result<SendKeysResponse, ServiceFault> {
        let session_id = self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        let block_id = self.require_block_target(request.block_id.as_deref(), expected)?;
        self.authorize_session(request.session_id.as_deref(), request.context.as_option())
            .await?;
        let accepted = crate::rex_client::send_keys_on_generation(
            self.endpoint.rex_client.as_ref(),
            self.generation()?,
            session_id,
            block_id,
            &request.keys,
        )
        .await
        .map_err(fault::rex_fault)?;
        Ok(SendKeysResponse {
            accepted_keys: Some(u32::try_from(accepted).unwrap_or(u32::MAX)),
        })
    }

    async fn rename_block(&self, request: RenameBlockRequest) -> Result<RenameBlockResponse, ServiceFault> {
        let session_id = self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        let block_id = self.require_block_target(request.block_id.as_deref(), expected)?;
        let reply = self
            .call_rex(
                "session.set_block_label",
                command::SetBlockLabel {
                    session_id,
                    block_id,
                    label: request.display_name,
                    expected_revision: request.expected_revision,
                },
            )
            .await?;
        Ok(RenameBlockResponse {
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn get_program_status(
        &self,
        request: GetProgramStatusRequest,
    ) -> Result<GetProgramStatusResponse, ServiceFault> {
        let session_id = self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        let block_id = self.require_block_target(request.block_id.as_deref(), expected)?;
        let reply = self
            .call_rex(
                "com.superlogical.terminal.program_status",
                params::Terminal {
                    session_id,
                    block_id,
                    args: params::Empty {},
                },
            )
            .await?;
        Ok(GetProgramStatusResponse {
            session_id: request.session_id,
            block_id: request.block_id,
            records: mapping::program_status_records(&reply),
            freshness: MessageField::none(),
        })
    }

    async fn read_snapshot<M: Message>(
        &self,
        session: Option<SessionKey>,
        context: Option<&RequestContext>,
    ) -> Result<(M, ProjectionFreshness), ProjectionError> {
        let first = self.snapshot(session.clone(), None, 0).await?;
        check_epoch(context, &first.state_epoch)?;
        if first.part != 0 || first.parts == 0 {
            return Err(ProjectionError::Unavailable);
        }
        let freshness = snapshot_freshness(&first);
        let mut payload = first.payload;
        // Pages are slices of one protobuf message and may split a field.
        if first.parts > 1 {
            let mut joined = payload.to_vec();
            for part in 1..first.parts {
                let next = self
                    .snapshot(session.clone(), Some(first.snapshot_id.clone()), part)
                    .await?;
                if next.snapshot_id != first.snapshot_id
                    || next.part != part
                    || next.parts != first.parts
                    || next.state_epoch != first.state_epoch
                    || next.host_revision != first.host_revision
                    || next.rex_instance_id != first.rex_instance_id
                    || next.sha256 != first.sha256
                {
                    return Err(ProjectionError::Unavailable);
                }
                joined.extend_from_slice(&next.payload);
            }
            payload = joined.into();
        }
        let snapshot = M::decode(&mut payload).map_err(|_| ProjectionError::Unavailable)?;
        Ok((snapshot, freshness))
    }

    async fn snapshot(
        &self,
        session: Option<SessionKey>,
        snapshot_id: Option<SnapshotId>,
        part: u32,
    ) -> Result<SnapshotPage, ProjectionError> {
        self.endpoint
            .projection
            .snapshot(SnapshotRequest {
                principal: self.endpoint.principal.clone(),
                session,
                snapshot_id,
                part,
            })
            .await
    }

    fn generation(&self) -> Result<u64, ServiceFault> {
        self.status
            .connection_generation
            .ok_or_else(|| projection_fault(ProjectionError::Unavailable))
    }

    async fn call_rex(&self, method: &'static str, arguments: impl Serialize) -> Result<Value, ServiceFault> {
        let method = RexMethod::new(method).map_err(|_| {
            fault::fault(
                trogonai_proto::google::rpc::Code::INTERNAL,
                "HOST_INTERNAL",
                "The adapter built an invalid Rex method name.",
                [],
            )
        })?;
        let payload = params::to_json(arguments).map_err(fault::rex_fault)?;
        self.endpoint
            .rex_client
            .call_on_generation(self.generation()?, RexRequest { method, payload })
            .await
            .map(|reply| reply.payload)
            .map_err(fault::rex_fault)
    }

    fn session_target(&self) -> Result<&SessionKey, ServiceFault> {
        match &self.endpoint.target {
            SubjectTarget::Session(session) => Ok(session),
            _ => Err(target_mismatch()),
        }
    }

    fn window_target(&self) -> Result<&crate::subjects::WindowKey, ServiceFault> {
        match &self.endpoint.target {
            SubjectTarget::Window(window) => Ok(window),
            _ => Err(target_mismatch()),
        }
    }

    fn block_target(&self) -> Result<&crate::subjects::BlockKey, ServiceFault> {
        match &self.endpoint.target {
            SubjectTarget::Block(block) => Ok(block),
            _ => Err(target_mismatch()),
        }
    }

    fn require_session_target<'a>(
        &self,
        actual: Option<&'a str>,
        expected: &SessionKey,
    ) -> Result<&'a str, ServiceFault> {
        match actual {
            Some(value) if value == format!("session:{expected}") => Ok(value),
            _ => Err(target_mismatch()),
        }
    }

    fn require_window_target<'a>(
        &self,
        actual: Option<&'a str>,
        expected: &crate::subjects::WindowKey,
    ) -> Result<&'a str, ServiceFault> {
        match actual {
            Some(value) if value == format!("window:{expected}") => Ok(value),
            _ => Err(target_mismatch()),
        }
    }

    fn require_block_target<'a>(
        &self,
        actual: Option<&'a str>,
        expected: &crate::subjects::BlockKey,
    ) -> Result<&'a str, ServiceFault> {
        match actual {
            Some(value) if value == format!("block:{expected}") => Ok(value),
            _ => Err(target_mismatch()),
        }
    }

    fn require_session_id<'a>(&self, value: Option<&'a str>) -> Result<&'a str, ServiceFault> {
        let value = value.ok_or_else(target_mismatch)?;
        let key = value.strip_prefix("session:").ok_or_else(target_mismatch)?;
        SessionKey::new(key).map(|_| value).map_err(|_| target_mismatch())
    }

    async fn authorize_session(
        &self,
        session_id: Option<&str>,
        context: Option<&RequestContext>,
    ) -> Result<(), ServiceFault> {
        if self.endpoint.authorization != AuthorizationState::NeedsSession {
            return Ok(());
        }
        let session_id = session_id.ok_or_else(|| permission_denied(self.endpoint.method))?;
        let session = session_id
            .strip_prefix("session:")
            .and_then(|key| SessionKey::new(key).ok())
            .ok_or_else(|| permission_denied(self.endpoint.method))?;
        let request = AuthorizationRequest {
            principal: &self.endpoint.principal,
            method: self.endpoint.method,
            target: &self.endpoint.target,
        };
        if self.endpoint.authorizer.decide_with_session(request, &session) == Decision::Allow {
            self.verify_session_contains_target_block(session_id, &session, context)
                .await
        } else {
            Err(permission_denied(self.endpoint.method))
        }
    }

    async fn verify_session_contains_target_block(
        &self,
        session_id: &str,
        session: &SessionKey,
        context: Option<&RequestContext>,
    ) -> Result<(), ServiceFault> {
        let SubjectTarget::Block(block) = &self.endpoint.target else {
            return Err(permission_denied(self.endpoint.method));
        };
        let (snapshot, _) = self
            .read_snapshot::<SessionSnapshot>(Some(session.clone()), context)
            .await
            .map_err(|error| match error {
                ProjectionError::StateEpochMismatch => projection_fault(error),
                _ => permission_denied(self.endpoint.method),
            })?;
        let expected_block = format!("block:{block}");
        let block_is_in_session = snapshot.blocks.iter().any(|state| {
            state.block.as_option().and_then(|block| block.block_id.as_deref()) == Some(expected_block.as_str())
        });
        if snapshot.session_id.as_deref() == Some(session_id) && block_is_in_session {
            Ok(())
        } else {
            Err(permission_denied(self.endpoint.method))
        }
    }

    fn idempotency_key(
        &self,
        caller_key: Option<&str>,
        command: &impl Serialize,
    ) -> Result<Option<String>, ServiceFault> {
        let Some(caller_key) = caller_key.filter(|value| !value.is_empty()) else {
            return Ok(None);
        };
        // Hash the effective Rex operation, independent of protobuf field order and request context.
        let mut operation = params::to_json(command).map_err(fault::rex_fault)?;
        operation.sort_all_objects();
        let canonical = serde_json::to_vec(&(
            self.endpoint.principal.kind().as_str(),
            self.endpoint.principal.id().as_str(),
            self.endpoint.method.as_str(),
            caller_key,
            operation,
        ))
        .map_err(|_| fault::host_internal(Vec::new()))?;
        Ok(Some(format!("rex-nats:{}", hex::encode(Sha256::digest(canonical)))))
    }

    fn host_id(&self) -> &str {
        self.status
            .identity
            .as_ref()
            .map_or(self.endpoint.config.rex_host_id.as_str(), |identity| {
                identity.host_id.as_str()
            })
    }

    fn validate_context(&self, context: &RequestContext) -> Result<(), ServiceFault> {
        if let Some(host_id) = context.host_id.as_deref().filter(|value| !value.is_empty())
            && host_id != self.host_id()
            && host_id != self.endpoint.config.host_alias.as_str()
        {
            return Err(fault::fault(
                trogonai_proto::google::rpc::Code::NOT_FOUND,
                "HOST_NOT_FOUND",
                "This adapter does not serve the addressed host.",
                [],
            ));
        }
        check_epoch(Some(context), &self.status.state_epoch).map_err(projection_fault)
    }
}

fn check_epoch(context: Option<&RequestContext>, actual: &StateEpoch) -> Result<(), ProjectionError> {
    if let Some(state_epoch) = context
        .and_then(|value| value.state_epoch.as_deref())
        .filter(|value| !value.is_empty())
        && state_epoch != actual.as_str()
    {
        return Err(ProjectionError::StateEpochMismatch);
    }
    Ok(())
}

fn snapshot_freshness(page: &SnapshotPage) -> ProjectionFreshness {
    ProjectionFreshness {
        state_epoch: Some(page.state_epoch.to_string()),
        host_revision: Some(page.host_revision.get()),
        observed_at: MessageField::some(now()),
        resyncing: Some(false),
    }
}

fn validate_input(text: &str) -> Result<(), ServiceFault> {
    if text.len() > MAX_INPUT_BYTES {
        return Err(fault::fault(
            trogonai_proto::google::rpc::Code::RESOURCE_EXHAUSTED,
            "REX_LIMIT_REACHED",
            "The input request exceeds the adapter limit.",
            [],
        ));
    }
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n'))
    {
        return Err(request_malformed());
    }
    Ok(())
}

fn string_array(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn projection_state(value: ProjectionState) -> ProjectionStateProto {
    match value {
        ProjectionState::Rebuilding => ProjectionStateProto::REBUILDING,
        ProjectionState::Live => ProjectionStateProto::LIVE,
        ProjectionState::Resyncing => ProjectionStateProto::RESYNCING,
    }
}

fn screen_format(value: Option<&buffa::EnumValue<ScreenFormat>>) -> &'static str {
    match value.and_then(|value| value.as_known()) {
        Some(ScreenFormat::HTML) => "html",
        Some(ScreenFormat::VT) => "vt",
        _ => "text",
    }
}

fn split_side(value: SplitSide) -> &'static str {
    match value {
        SplitSide::BEFORE => "before",
        SplitSide::AFTER => "after",
        SplitSide::SPLIT_SIDE_UNSPECIFIED => "",
    }
}

fn now() -> Timestamp {
    let duration = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    Timestamp {
        seconds: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        nanos: i32::try_from(duration.subsec_nanos()).unwrap_or(i32::MAX),
        ..Default::default()
    }
}
