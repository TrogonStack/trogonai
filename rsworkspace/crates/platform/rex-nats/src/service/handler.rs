use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trogon_identity_types::SubjectPrincipal;
use trogonai_proto::rex::v1::ProjectionState as ProjectionStateProto;
use trogonai_proto::rex::v1::*;

use crate::authorizer::{AuthorizationRequest, Authorizer, Decision};
use crate::constants::{DEFAULT_SCREEN_PAGE_BYTES, MAX_INPUT_BYTES};
use crate::projection::{Projection, ProjectionError, ProjectionState, SnapshotRequest};
use crate::rex_client::{RexClient, RexMethod, RexRequest};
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

trait RequestContextField {
    fn context(&self) -> &MessageField<RequestContext, buffa::Inline<RequestContext>>;
}

macro_rules! impl_request_context_field {
    ($($request:ty),* $(,)?) => {
        $(
            impl RequestContextField for $request {
                fn context(&self) -> &MessageField<RequestContext, buffa::Inline<RequestContext>> {
                    &self.context
                }
            }
        )*
    };
}

impl_request_context_field!(
    ListSessionsRequest,
    OpenSessionRequest,
    GetHostStatusRequest,
    GetStateSnapshotRequest,
    ListWindowsRequest,
    ListBlocksRequest,
    OpenWindowRequest,
    OpenPaneRequest,
    CloseSessionRequest,
    RenameSessionRequest,
    CloseWindowRequest,
    RenameWindowRequest,
    CloseBlockRequest,
    ReadScreenRequest,
    SendInputRequest,
    SendKeysRequest,
    RenameBlockRequest,
    GetProgramStatusRequest,
);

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

            macro_rules! dispatch {
                ($request:ty, $operation:ident) => {{
                    let request: $request = content_type
                        .decode(request_bytes)
                        .map_err(|_| request_malformed())?;
                    self.validate_context(request.context())?;
                    let response = self.$operation(request, request_bytes).await?;
                    content_type.encode(&response).map_err(|_| {
                        fault::fault(
                            trogonai_proto::google::rpc::Code::INTERNAL,
                            "HOST_INTERNAL",
                            "The adapter could not encode the response.",
                            [],
                        )
                    })
                }};
            }

            match self.method {
                AdapterMethod::ListSessions => dispatch!(ListSessionsRequest, list_sessions),
                AdapterMethod::OpenSession => dispatch!(OpenSessionRequest, open_session),
                AdapterMethod::GetHostStatus => dispatch!(GetHostStatusRequest, get_host_status),
                AdapterMethod::GetStateSnapshot => {
                    dispatch!(GetStateSnapshotRequest, get_state_snapshot)
                }
                AdapterMethod::ListWindows => dispatch!(ListWindowsRequest, list_windows),
                AdapterMethod::ListBlocks => dispatch!(ListBlocksRequest, list_blocks),
                AdapterMethod::OpenWindow => dispatch!(OpenWindowRequest, open_window),
                AdapterMethod::OpenPane => dispatch!(OpenPaneRequest, open_pane),
                AdapterMethod::CloseSession => dispatch!(CloseSessionRequest, close_session),
                AdapterMethod::RenameSession => dispatch!(RenameSessionRequest, rename_session),
                AdapterMethod::CloseWindow => dispatch!(CloseWindowRequest, close_window),
                AdapterMethod::RenameWindow => dispatch!(RenameWindowRequest, rename_window),
                AdapterMethod::CloseBlock => dispatch!(CloseBlockRequest, close_block),
                AdapterMethod::ReadScreen => dispatch!(ReadScreenRequest, read_screen),
                AdapterMethod::SendInput => dispatch!(SendInputRequest, send_input),
                AdapterMethod::SendKeys => dispatch!(SendKeysRequest, send_keys),
                AdapterMethod::RenameBlock => dispatch!(RenameBlockRequest, rename_block),
                AdapterMethod::GetProgramStatus => {
                    dispatch!(GetProgramStatusRequest, get_program_status)
                }
            }
        })
    }
}

impl RexHandler {
    async fn list_sessions(
        &self,
        _request: ListSessionsRequest,
        _raw: &[u8],
    ) -> Result<ListSessionsResponse, ServiceFault> {
        let page = self.snapshot(None, None, 0).await?;
        let snapshot = mapping::host_snapshot_from_page(&page)?;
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
            freshness: MessageField::some(self.freshness()),
        })
    }

    async fn open_session(&self, request: OpenSessionRequest, raw: &[u8]) -> Result<OpenSessionResponse, ServiceFault> {
        let idempotency_key = self.idempotency_key(request.idempotency_key.as_deref(), raw);
        let reply = self
            .call_rex(
                "session.create",
                json!({
                    "label": request.display_name,
                    "initial_windows": mapping::initial_windows_json(&request.initial_windows),
                    "idempotency_key": idempotency_key,
                }),
            )
            .await?;
        let initial_windows = reply
            .get("initial_windows")
            .and_then(Value::as_array)
            .cloned()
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
            freshness: MessageField::some(self.freshness()),
        })
    }

    async fn get_host_status(
        &self,
        _request: GetHostStatusRequest,
        _raw: &[u8],
    ) -> Result<GetHostStatusResponse, ServiceFault> {
        Ok(GetHostStatusResponse {
            host_id: Some(self.config.rex_host_id.clone()),
            rex_instance_id: Some(self.config.rex_instance_id.clone()),
            rex_version: Some(self.config.rex_version.clone()),
            api_revision: Some(self.config.api_revision),
            api_min_revision: Some(self.config.api_min_revision),
            api_server_revision: Some(self.config.api_server_revision),
            adapter_version: Some(self.config.adapter_version.clone()),
            state_epoch: Some(self.projection.state_epoch().to_string()),
            projection_state: Some(projection_state(self.projection.state()).into()),
            host_revision: Some(self.projection.host_revision().get()),
            supported_methods: self.config.supported_methods.clone(),
            observed_at: MessageField::some(now()),
        })
    }

    async fn get_state_snapshot(
        &self,
        request: GetStateSnapshotRequest,
        _raw: &[u8],
    ) -> Result<GetStateSnapshotResponse, ServiceFault> {
        let session = match &self.target {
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
            .map(|value| crate::projection::SnapshotId::new(value).map_err(|_| request_malformed()))
            .transpose()?;
        let page = self.snapshot(session, snapshot_id, request.part.unwrap_or(0)).await?;
        Ok(GetStateSnapshotResponse {
            snapshot_id: Some(page.snapshot_id.to_string()),
            state_epoch: Some(page.state_epoch.to_string()),
            host_revision: Some(page.host_revision.get()),
            rex_instance_id: Some(page.rex_instance_id),
            part: Some(page.part),
            parts: Some(page.parts),
            sha256: Some(page.sha256),
            payload: Some(page.payload.to_vec()),
            freshness: MessageField::some(self.freshness()),
        })
    }

    async fn list_windows(
        &self,
        request: ListWindowsRequest,
        _raw: &[u8],
    ) -> Result<ListWindowsResponse, ServiceFault> {
        let expected = self.session_target()?;
        self.require_session_target(request.session_id.as_deref(), expected)?;
        let page = self.snapshot(Some(expected.clone()), None, 0).await?;
        let snapshot = mapping::session_snapshot_from_page(&page)?;
        Ok(ListWindowsResponse {
            session_id: request.session_id,
            session_revision: snapshot.session_revision,
            windows: mapping::window_summaries(&snapshot),
            freshness: MessageField::some(self.freshness()),
        })
    }

    async fn list_blocks(&self, request: ListBlocksRequest, _raw: &[u8]) -> Result<ListBlocksResponse, ServiceFault> {
        let expected = self.session_target()?;
        self.require_session_target(request.session_id.as_deref(), expected)?;
        let page = self.snapshot(Some(expected.clone()), None, 0).await?;
        let snapshot = mapping::session_snapshot_from_page(&page)?;
        Ok(ListBlocksResponse {
            session_id: request.session_id,
            blocks: mapping::block_summaries(&snapshot),
            freshness: MessageField::some(self.freshness()),
        })
    }

    async fn open_window(&self, request: OpenWindowRequest, raw: &[u8]) -> Result<OpenWindowResponse, ServiceFault> {
        let expected = self.session_target()?;
        self.require_session_target(request.session_id.as_deref(), expected)?;
        let idempotency_key = self.idempotency_key(request.idempotency_key.as_deref(), raw);
        let reply = self
            .call_rex(
                "session.new_window",
                json!({
                    "session_id": request.session_id,
                    "window_label": request.display_name,
                    "layout": request.layout.as_option().map(mapping::layout_json),
                    "focus": request.focus.unwrap_or(true),
                    "idempotency_key": idempotency_key,
                }),
            )
            .await?;
        Ok(OpenWindowResponse {
            window_id: mapping::json_string(&reply, "window_id"),
            block_ids: string_array(&reply, "block_ids"),
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn open_pane(&self, request: OpenPaneRequest, raw: &[u8]) -> Result<OpenPaneResponse, ServiceFault> {
        let expected = self.session_target()?;
        self.require_session_target(request.session_id.as_deref(), expected)?;
        let idempotency_key = self.idempotency_key(request.idempotency_key.as_deref(), raw);
        let reply = self
            .call_rex(
                "session.new_split",
                json!({
                    "session_id": request.session_id,
                    "anchor_id": request.anchor_id,
                    "window_id": request.window_id,
                    "direction": request.direction.as_ref().and_then(|value| value.as_known()).map(split_direction),
                    "side": request.side.as_ref().and_then(|value| value.as_known()).map(split_side),
                    "layout": request.layout.as_option().map(mapping::layout_json),
                    "ratio": request.ratio,
                    "focus": request.focus.unwrap_or(false),
                    "idempotency_key": idempotency_key,
                }),
            )
            .await?;
        Ok(OpenPaneResponse {
            anchor_id: mapping::json_string(&reply, "anchor_id"),
            block_ids: string_array(&reply, "block_ids"),
            split_ids: string_array(&reply, "split_ids"),
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn close_session(
        &self,
        request: CloseSessionRequest,
        _raw: &[u8],
    ) -> Result<CloseSessionResponse, ServiceFault> {
        let expected = self.session_target()?;
        self.require_session_target(request.session_id.as_deref(), expected)?;
        self.call_rex(
            "session.destroy",
            json!({ "session_id": request.session_id, "undoable": false }),
        )
        .await?;
        Ok(CloseSessionResponse::default())
    }

    async fn rename_session(
        &self,
        request: RenameSessionRequest,
        _raw: &[u8],
    ) -> Result<RenameSessionResponse, ServiceFault> {
        let expected = self.session_target()?;
        self.require_session_target(request.session_id.as_deref(), expected)?;
        let reply = self
            .call_rex(
                "session.set_label",
                json!({
                    "session_id": request.session_id,
                    "label": request.display_name,
                    "expected_revision": request.expected_revision,
                }),
            )
            .await?;
        Ok(RenameSessionResponse {
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn close_window(
        &self,
        request: CloseWindowRequest,
        _raw: &[u8],
    ) -> Result<CloseWindowResponse, ServiceFault> {
        self.require_session_id(request.session_id.as_deref())?;
        let expected = self.window_target()?;
        self.require_window_target(request.window_id.as_deref(), expected)?;
        let reply = self
            .call_rex(
                "session.close_window",
                json!({
                    "session_id": request.session_id,
                    "window_id": request.window_id,
                    "undoable": false,
                }),
            )
            .await?;
        Ok(CloseWindowResponse {
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn rename_window(
        &self,
        request: RenameWindowRequest,
        _raw: &[u8],
    ) -> Result<RenameWindowResponse, ServiceFault> {
        self.require_session_id(request.session_id.as_deref())?;
        let expected = self.window_target()?;
        self.require_window_target(request.window_id.as_deref(), expected)?;
        let reply = self
            .call_rex(
                "session.set_window_label",
                json!({
                    "session_id": request.session_id,
                    "window_id": request.window_id,
                    "label": request.display_name,
                    "expected_revision": request.expected_revision,
                }),
            )
            .await?;
        Ok(RenameWindowResponse {
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn close_block(&self, request: CloseBlockRequest, _raw: &[u8]) -> Result<CloseBlockResponse, ServiceFault> {
        self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        self.require_block_target(request.block_id.as_deref(), expected)?;
        self.call_rex(
            "block.close",
            json!({
                "session_id": request.session_id,
                "block_id": request.block_id,
                "keep_last": request.keep_last.unwrap_or(false),
                "undoable": false,
            }),
        )
        .await?;
        Ok(CloseBlockResponse::default())
    }

    async fn read_screen(&self, request: ReadScreenRequest, _raw: &[u8]) -> Result<ReadScreenResponse, ServiceFault> {
        self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        self.require_block_target(request.block_id.as_deref(), expected)?;
        self.authorize_session(request.session_id.as_deref()).await?;
        let max_bytes = request
            .max_bytes
            .unwrap_or(DEFAULT_SCREEN_PAGE_BYTES)
            .clamp(1, 960 * 1024);
        let (method, payload) = if request.blob_id.unwrap_or(0) == 0 {
            (
                "com.superlogical.terminal.format",
                json!({
                    "session_id": request.session_id,
                    "block_id": request.block_id,
                    "args": {
                        "format": screen_format(request.format.as_ref()),
                        "trim": request.trim.unwrap_or(true),
                        "unwrap": request.unwrap.unwrap_or(true),
                        "max_bytes": max_bytes,
                    }
                }),
            )
        } else {
            (
                "com.superlogical.terminal.blob_read",
                json!({
                    "session_id": request.session_id,
                    "block_id": request.block_id,
                    "args": {
                        "id": request.blob_id,
                        "offset": request.offset.unwrap_or(0),
                        "max_bytes": max_bytes,
                    }
                }),
            )
        };
        let reply = self.call_rex(method, payload).await?;
        Ok(ReadScreenResponse {
            content: mapping::json_string(&reply, "content").or_else(|| mapping::json_string(&reply, "data")),
            format: request.format,
            blob_id: mapping::json_u64(&reply, "id"),
            total_bytes: mapping::json_u64(&reply, "total"),
            eof: mapping::json_bool(&reply, "eof"),
        })
    }

    async fn send_input(&self, request: SendInputRequest, _raw: &[u8]) -> Result<SendInputResponse, ServiceFault> {
        self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        self.require_block_target(request.block_id.as_deref(), expected)?;
        self.authorize_session(request.session_id.as_deref()).await?;
        let text = request.text.as_deref().unwrap_or("");
        validate_input(text)?;
        let reply = self
            .call_rex(
                "com.superlogical.terminal.write",
                json!({
                    "session_id": request.session_id,
                    "block_id": request.block_id,
                    "args": { "data": text },
                }),
            )
            .await?;
        Ok(SendInputResponse {
            bytes_written: mapping::json_u64(&reply, "bytes_written"),
        })
    }

    async fn send_keys(&self, request: SendKeysRequest, _raw: &[u8]) -> Result<SendKeysResponse, ServiceFault> {
        self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        self.require_block_target(request.block_id.as_deref(), expected)?;
        self.authorize_session(request.session_id.as_deref()).await?;
        let session_id = request.session_id.as_deref().unwrap_or_default();
        let block_id = request.block_id.as_deref().unwrap_or_default();
        // Lower every key before sending any so one malformed key never leaves a partial delivery.
        let events = request
            .keys
            .iter()
            .map(|key| crate::rex_client::lower_block_event(session_id, block_id, key))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| request_malformed())?;
        let mut accepted = 0u32;
        for (index, event) in events.into_iter().enumerate() {
            let method = RexMethod::new("block.event").map_err(|_| fault::host_internal(Vec::new()))?;
            self.rex_client
                .call(RexRequest { method, payload: event })
                .await
                .map_err(|source| {
                    fault::rex_fault(crate::rex_client::RexClientError::KeyDelivery {
                        index,
                        source: Box::new(source),
                    })
                })?;
            accepted = accepted.saturating_add(1);
        }
        Ok(SendKeysResponse {
            accepted_keys: Some(accepted),
        })
    }

    async fn rename_block(
        &self,
        request: RenameBlockRequest,
        _raw: &[u8],
    ) -> Result<RenameBlockResponse, ServiceFault> {
        self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        self.require_block_target(request.block_id.as_deref(), expected)?;
        let reply = self
            .call_rex(
                "session.set_block_label",
                json!({
                    "session_id": request.session_id,
                    "block_id": request.block_id,
                    "label": request.display_name,
                    "expected_revision": request.expected_revision,
                }),
            )
            .await?;
        Ok(RenameBlockResponse {
            session_revision: mapping::json_u64(&reply, "revision"),
        })
    }

    async fn get_program_status(
        &self,
        request: GetProgramStatusRequest,
        _raw: &[u8],
    ) -> Result<GetProgramStatusResponse, ServiceFault> {
        self.require_session_id(request.session_id.as_deref())?;
        let expected = self.block_target()?;
        self.require_block_target(request.block_id.as_deref(), expected)?;
        let reply = self
            .call_rex(
                "com.superlogical.terminal.program_status",
                json!({
                    "session_id": request.session_id,
                    "block_id": request.block_id,
                    "args": {},
                }),
            )
            .await?;
        Ok(GetProgramStatusResponse {
            session_id: request.session_id,
            block_id: request.block_id,
            records: mapping::program_status_records(&reply),
            freshness: MessageField::some(self.freshness()),
        })
    }

    async fn snapshot(
        &self,
        session: Option<SessionKey>,
        snapshot_id: Option<crate::projection::SnapshotId>,
        part: u32,
    ) -> Result<crate::projection::SnapshotPage, ServiceFault> {
        self.projection
            .snapshot(SnapshotRequest {
                session,
                snapshot_id,
                part,
            })
            .await
            .map_err(projection_fault)
    }

    async fn call_rex(&self, method: &'static str, payload: Value) -> Result<Value, ServiceFault> {
        let method = RexMethod::new(method).map_err(|_| {
            fault::fault(
                trogonai_proto::google::rpc::Code::INTERNAL,
                "HOST_INTERNAL",
                "The adapter built an invalid Rex method name.",
                [],
            )
        })?;
        self.rex_client
            .call(RexRequest { method, payload })
            .await
            .map(|reply| reply.payload)
            .map_err(fault::rex_fault)
    }

    fn session_target(&self) -> Result<&SessionKey, ServiceFault> {
        match &self.target {
            SubjectTarget::Session(session) => Ok(session),
            _ => Err(target_mismatch()),
        }
    }

    fn window_target(&self) -> Result<&crate::subjects::WindowKey, ServiceFault> {
        match &self.target {
            SubjectTarget::Window(window) => Ok(window),
            _ => Err(target_mismatch()),
        }
    }

    fn block_target(&self) -> Result<&crate::subjects::BlockKey, ServiceFault> {
        match &self.target {
            SubjectTarget::Block(block) => Ok(block),
            _ => Err(target_mismatch()),
        }
    }

    fn require_session_target(&self, actual: Option<&str>, expected: &SessionKey) -> Result<(), ServiceFault> {
        match actual {
            Some(value) if value == format!("session:{expected}") => Ok(()),
            _ => Err(target_mismatch()),
        }
    }

    fn require_window_target(
        &self,
        actual: Option<&str>,
        expected: &crate::subjects::WindowKey,
    ) -> Result<(), ServiceFault> {
        match actual {
            Some(value) if value == format!("window:{expected}") => Ok(()),
            _ => Err(target_mismatch()),
        }
    }

    fn require_block_target(
        &self,
        actual: Option<&str>,
        expected: &crate::subjects::BlockKey,
    ) -> Result<(), ServiceFault> {
        match actual {
            Some(value) if value == format!("block:{expected}") => Ok(()),
            _ => Err(target_mismatch()),
        }
    }

    fn require_session_id(&self, value: Option<&str>) -> Result<(), ServiceFault> {
        let value = value.ok_or_else(target_mismatch)?;
        let key = value.strip_prefix("session:").ok_or_else(target_mismatch)?;
        SessionKey::new(key).map(|_| ()).map_err(|_| target_mismatch())
    }

    async fn authorize_session(&self, session_id: Option<&str>) -> Result<(), ServiceFault> {
        if self.authorization != AuthorizationState::NeedsSession {
            return Ok(());
        }
        let session_id = session_id.ok_or_else(|| permission_denied(self.method))?;
        let session = session_id
            .strip_prefix("session:")
            .and_then(|key| SessionKey::new(key).ok())
            .ok_or_else(|| permission_denied(self.method))?;
        let request = AuthorizationRequest {
            principal: &self.principal,
            method: self.method,
            target: &self.target,
        };
        if self.authorizer.decide_with_session(request, &session) == Decision::Allow {
            self.verify_session_contains_target_block(session_id, &session).await
        } else {
            Err(permission_denied(self.method))
        }
    }

    async fn verify_session_contains_target_block(
        &self,
        session_id: &str,
        session: &SessionKey,
    ) -> Result<(), ServiceFault> {
        let SubjectTarget::Block(block) = &self.target else {
            return Err(permission_denied(self.method));
        };
        let page = self
            .snapshot(Some(session.clone()), None, 0)
            .await
            .map_err(|_| permission_denied(self.method))?;
        let snapshot = mapping::session_snapshot_from_page(&page).map_err(|_| permission_denied(self.method))?;
        let expected_block = format!("block:{block}");
        let block_is_in_session = snapshot.blocks.iter().any(|state| {
            state.block.as_option().and_then(|block| block.block_id.as_deref()) == Some(expected_block.as_str())
        });
        if snapshot.session_id.as_deref() == Some(session_id) && block_is_in_session {
            Ok(())
        } else {
            Err(permission_denied(self.method))
        }
    }

    fn idempotency_key(&self, caller_key: Option<&str>, canonical_request: &[u8]) -> Option<String> {
        let caller_key = caller_key.filter(|value| !value.is_empty())?;
        let mut digest = Sha256::new();
        digest.update(self.principal.kind().as_str().as_bytes());
        digest.update([0]);
        digest.update(self.principal.id().as_str().as_bytes());
        digest.update([0]);
        digest.update(self.method.as_str().as_bytes());
        digest.update([0]);
        digest.update(caller_key.as_bytes());
        digest.update([0]);
        digest.update(canonical_request);
        Some(format!("rex-nats:{}", hex::encode(digest.finalize())))
    }

    fn freshness(&self) -> ProjectionFreshness {
        ProjectionFreshness {
            state_epoch: Some(self.projection.state_epoch().to_string()),
            host_revision: Some(self.projection.host_revision().get()),
            observed_at: MessageField::some(now()),
            resyncing: Some(self.projection.state() != ProjectionState::Live),
        }
    }

    fn validate_context(
        &self,
        context: &MessageField<RequestContext, buffa::Inline<RequestContext>>,
    ) -> Result<(), ServiceFault> {
        let Some(context) = context.as_option() else {
            return Ok(());
        };
        if let Some(host_id) = context.host_id.as_deref().filter(|value| !value.is_empty())
            && host_id != self.config.rex_host_id
            && host_id != self.config.host_alias.as_str()
        {
            return Err(fault::fault(
                trogonai_proto::google::rpc::Code::NOT_FOUND,
                "HOST_NOT_FOUND",
                "This adapter does not serve the addressed host.",
                [],
            ));
        }
        if let Some(state_epoch) = context.state_epoch.as_deref().filter(|value| !value.is_empty())
            && state_epoch != self.projection.state_epoch().as_str()
        {
            return Err(projection_fault(ProjectionError::StateEpochMismatch));
        }
        Ok(())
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

fn split_direction(value: SplitDirection) -> &'static str {
    match value {
        SplitDirection::HORIZONTAL => "horizontal",
        SplitDirection::VERTICAL => "vertical",
        SplitDirection::SPLIT_DIRECTION_UNSPECIFIED => "",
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
