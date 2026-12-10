use serde::Serialize;
use serde_json::{Value, json};
use trogonai_proto::rex::v1::KeyStroke;

use super::{RexClient, RexClientError, RexControlClient, RexMethod, RexReply, RexRequest, lower_block_event};
use crate::subjects::AdapterMethod;

/// The Rex methods used to satisfy one RexAdapter RPC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RexAdapterMethod {
    SessionList,
    SessionView,
    SessionListBlocks,
    SessionCreate,
    SessionAttach,
    SessionNewWindow,
    SessionNewSplit,
    SessionDestroy,
    SessionSetLabel,
    SessionCloseWindow,
    SessionSetWindowLabel,
    SessionSetBlockLabel,
    BlockClose,
    TerminalFormat,
    TerminalBlobRead,
    TerminalWrite,
    BlockEvent,
    TerminalProgramStatus,
    ServerStatus,
    ServerVersion,
}

impl RexAdapterMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SessionList => "session.list",
            Self::SessionView => "session.view",
            Self::SessionListBlocks => "session.list_blocks",
            Self::SessionCreate => "session.create",
            Self::SessionAttach => "session.attach",
            Self::SessionNewWindow => "session.new_window",
            Self::SessionNewSplit => "session.new_split",
            Self::SessionDestroy => "session.destroy",
            Self::SessionSetLabel => "session.set_label",
            Self::SessionCloseWindow => "session.close_window",
            Self::SessionSetWindowLabel => "session.set_window_label",
            Self::SessionSetBlockLabel => "session.set_block_label",
            Self::BlockClose => "block.close",
            Self::TerminalFormat => "com.superlogical.terminal.format",
            Self::TerminalBlobRead => "com.superlogical.terminal.blob_read",
            Self::TerminalWrite => "com.superlogical.terminal.write",
            Self::BlockEvent => "block.event",
            Self::TerminalProgramStatus => "com.superlogical.terminal.program_status",
            Self::ServerStatus => "server.status",
            Self::ServerVersion => "server.version",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterRexMapping {
    pub adapter_method: AdapterMethod,
    pub rex_methods: &'static [RexAdapterMethod],
}

pub const ADAPTER_REX_MAPPINGS: &[AdapterRexMapping] = &[
    AdapterRexMapping {
        adapter_method: AdapterMethod::ListSessions,
        rex_methods: &[RexAdapterMethod::SessionList],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::OpenSession,
        rex_methods: &[RexAdapterMethod::SessionCreate, RexAdapterMethod::SessionAttach],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::GetHostStatus,
        rex_methods: &[RexAdapterMethod::ServerStatus, RexAdapterMethod::ServerVersion],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::GetStateSnapshot,
        rex_methods: &[
            RexAdapterMethod::SessionList,
            RexAdapterMethod::SessionView,
            RexAdapterMethod::SessionListBlocks,
            RexAdapterMethod::TerminalProgramStatus,
        ],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::ListWindows,
        rex_methods: &[RexAdapterMethod::SessionView],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::ListBlocks,
        rex_methods: &[RexAdapterMethod::SessionListBlocks],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::OpenWindow,
        rex_methods: &[RexAdapterMethod::SessionNewWindow],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::OpenPane,
        rex_methods: &[RexAdapterMethod::SessionNewSplit],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::CloseSession,
        rex_methods: &[RexAdapterMethod::SessionDestroy],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::RenameSession,
        rex_methods: &[RexAdapterMethod::SessionSetLabel],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::CloseWindow,
        rex_methods: &[RexAdapterMethod::SessionCloseWindow],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::RenameWindow,
        rex_methods: &[RexAdapterMethod::SessionSetWindowLabel],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::CloseBlock,
        rex_methods: &[RexAdapterMethod::BlockClose],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::ReadScreen,
        rex_methods: &[RexAdapterMethod::TerminalFormat, RexAdapterMethod::TerminalBlobRead],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::SendInput,
        rex_methods: &[RexAdapterMethod::TerminalWrite],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::SendKeys,
        rex_methods: &[RexAdapterMethod::BlockEvent],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::RenameBlock,
        rex_methods: &[RexAdapterMethod::SessionSetBlockLabel],
    },
    AdapterRexMapping {
        adapter_method: AdapterMethod::GetProgramStatus,
        rex_methods: &[RexAdapterMethod::TerminalProgramStatus],
    },
];

pub fn adapter_method_mappings() -> &'static [AdapterRexMapping] {
    ADAPTER_REX_MAPPINGS
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SessionCreateRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub initial_windows: Vec<Value>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SessionNewWindowRequest {
    pub session_id: String,
    pub layout: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    pub focus: bool,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SessionNewSplitRequest {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    pub direction: String,
    pub side: String,
    pub layout: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    pub focus: bool,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TerminalFormatRequest {
    pub session_id: String,
    pub block_id: String,
    pub format: String,
    pub trim: bool,
    pub unwrap: bool,
    pub max_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TerminalBlobReadRequest {
    pub session_id: String,
    pub block_id: String,
    pub id: u64,
    pub offset: u64,
    pub max_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TerminalWriteRequest {
    pub session_id: String,
    pub block_id: String,
    pub data: String,
}

impl TerminalWriteRequest {
    pub fn new(session_id: impl Into<String>, block_id: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            block_id: block_id.into(),
            data: data.into(),
        }
    }
}

impl RexControlClient {
    pub async fn server_status(&self) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::ServerStatus, json!({})).await
    }

    pub async fn server_version(&self) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::ServerVersion, json!({})).await
    }

    pub async fn session_list(&self) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionList, json!({})).await
    }

    pub async fn session_attach(&self, session_id: &str) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionAttach, json!({"session_id": session_id}))
            .await
    }

    pub async fn session_view(&self, session_id: &str) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionView, json!({"session_id": session_id}))
            .await
    }

    pub async fn session_list_blocks(&self, session_id: &str) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionListBlocks, json!({"session_id": session_id}))
            .await
    }

    pub async fn session_create(&self, request: SessionCreateRequest) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionCreate, to_json(request)?).await
    }

    pub async fn session_new_window(&self, request: SessionNewWindowRequest) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionNewWindow, to_json(request)?)
            .await
    }

    pub async fn session_new_split(&self, request: SessionNewSplitRequest) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionNewSplit, to_json(request)?)
            .await
    }

    pub async fn session_destroy(&self, session_id: &str, undoable: bool) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::SessionDestroy,
            json!({"session_id": session_id, "undoable": undoable}),
        )
        .await
    }

    pub async fn session_set_label(&self, session_id: &str, label: &str) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::SessionSetLabel,
            json!({"session_id": session_id, "label": label}),
        )
        .await
    }

    pub async fn session_close_window(
        &self,
        session_id: &str,
        window_id: &str,
        undoable: bool,
    ) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::SessionCloseWindow,
            json!({"session_id": session_id, "window_id": window_id, "undoable": undoable}),
        )
        .await
    }

    pub async fn session_set_window_label(
        &self,
        session_id: &str,
        window_id: &str,
        label: &str,
    ) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::SessionSetWindowLabel,
            json!({"session_id": session_id, "window_id": window_id, "label": label}),
        )
        .await
    }

    pub async fn session_set_block_label(
        &self,
        session_id: &str,
        block_id: &str,
        label: &str,
    ) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::SessionSetBlockLabel,
            json!({"session_id": session_id, "block_id": block_id, "label": label}),
        )
        .await
    }

    pub async fn block_close(
        &self,
        session_id: &str,
        block_id: &str,
        keep_last: bool,
        undoable: bool,
    ) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::BlockClose,
            json!({
                "session_id": session_id,
                "block_id": block_id,
                "keep_last": keep_last,
                "undoable": undoable,
            }),
        )
        .await
    }

    pub async fn terminal_format(&self, request: TerminalFormatRequest) -> Result<RexReply, RexClientError> {
        let TerminalFormatRequest {
            session_id,
            block_id,
            format,
            trim,
            unwrap,
            max_bytes,
        } = request;
        self.call_rex(
            RexAdapterMethod::TerminalFormat,
            json!({
                "session_id": session_id,
                "block_id": block_id,
                "args": {
                    "format": format,
                    "trim": trim,
                    "unwrap": unwrap,
                    "max_bytes": max_bytes,
                }
            }),
        )
        .await
    }

    pub async fn terminal_blob_read(&self, request: TerminalBlobReadRequest) -> Result<RexReply, RexClientError> {
        let TerminalBlobReadRequest {
            session_id,
            block_id,
            id,
            offset,
            max_bytes,
        } = request;
        self.call_rex(
            RexAdapterMethod::TerminalBlobRead,
            json!({
                "session_id": session_id,
                "block_id": block_id,
                "args": {"id": id, "offset": offset, "max_bytes": max_bytes}
            }),
        )
        .await
    }

    pub async fn terminal_write(&self, request: TerminalWriteRequest) -> Result<RexReply, RexClientError> {
        let TerminalWriteRequest {
            session_id,
            block_id,
            data,
        } = request;
        self.call_rex(
            RexAdapterMethod::TerminalWrite,
            json!({"session_id": session_id, "block_id": block_id, "args": {"data": data}}),
        )
        .await
    }

    pub async fn terminal_program_status(&self, session_id: &str, block_id: &str) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::TerminalProgramStatus,
            json!({"session_id": session_id, "block_id": block_id, "args": {}}),
        )
        .await
    }

    pub async fn block_event_key(
        &self,
        session_id: &str,
        block_id: &str,
        key: &KeyStroke,
    ) -> Result<RexReply, RexClientError> {
        let payload = lower_block_event(session_id, block_id, key)?;
        self.call_rex(RexAdapterMethod::BlockEvent, payload).await
    }

    pub async fn send_keys(
        &self,
        session_id: &str,
        block_id: &str,
        keys: &[KeyStroke],
    ) -> Result<usize, RexClientError> {
        for (index, key) in keys.iter().enumerate() {
            let payload = lower_block_event(session_id, block_id, key).map_err(|source| {
                RexClientError::KeyLowering(super::KeyLoweringError::AtIndex {
                    index,
                    source: Box::new(source),
                })
            })?;
            self.call_rex(RexAdapterMethod::BlockEvent, payload)
                .await
                .map_err(|source| RexClientError::KeyDelivery {
                    index,
                    source: Box::new(source),
                })?;
        }
        Ok(keys.len())
    }

    async fn call_rex(&self, method: RexAdapterMethod, payload: Value) -> Result<RexReply, RexClientError> {
        let method = RexMethod::new(method.as_str())
            .map_err(|error| RexClientError::Protocol(format!("invalid Rex method: {error}")))?;
        self.call(RexRequest { method, payload }).await
    }
}

fn to_json(value: impl Serialize) -> Result<Value, RexClientError> {
    serde_json::to_value(value).map_err(|error| RexClientError::Protocol(format!("invalid Rex request: {error}")))
}
