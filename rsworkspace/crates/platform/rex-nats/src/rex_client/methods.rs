use serde::Serialize;
use serde_json::Value;
use trogonai_proto::rex::v1::KeyStroke;

use super::keys::block_event_request;
use super::{RexClient, RexClientError, RexControlClient, RexMethod, RexReply, RexRequest, params};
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

pub fn adapter_method_mappings() -> &'static [AdapterRexMapping] {
    &[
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
    ]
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
        self.call_rex(RexAdapterMethod::ServerStatus, params::Empty {}).await
    }

    pub async fn server_version(&self) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::ServerVersion, params::Empty {}).await
    }

    pub async fn session_list(&self) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionList, params::Empty {}).await
    }

    pub async fn session_attach(&self, session_id: &str) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionAttach, params::Session { session_id })
            .await
    }

    pub async fn session_view(&self, session_id: &str) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionView, params::Session { session_id })
            .await
    }

    pub async fn session_list_blocks(&self, session_id: &str) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionListBlocks, params::Session { session_id })
            .await
    }

    pub async fn session_create(&self, request: SessionCreateRequest) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionCreate, request).await
    }

    pub async fn session_new_window(&self, request: SessionNewWindowRequest) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionNewWindow, request).await
    }

    pub async fn session_new_split(&self, request: SessionNewSplitRequest) -> Result<RexReply, RexClientError> {
        self.call_rex(RexAdapterMethod::SessionNewSplit, request).await
    }

    pub async fn session_destroy(&self, session_id: &str, undoable: bool) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::SessionDestroy,
            params::SessionDestroy { session_id, undoable },
        )
        .await
    }

    pub async fn session_set_label(&self, session_id: &str, label: &str) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::SessionSetLabel,
            params::SessionSetLabel { session_id, label },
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
            params::SessionCloseWindow {
                session_id,
                window_id,
                undoable,
            },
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
            params::SessionSetWindowLabel {
                session_id,
                window_id,
                label,
            },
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
            params::SessionSetBlockLabel {
                session_id,
                block_id,
                label,
            },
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
            params::BlockClose {
                session_id,
                block_id,
                keep_last,
                undoable,
            },
        )
        .await
    }

    pub async fn terminal_format(&self, request: TerminalFormatRequest) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::TerminalFormat,
            params::Terminal {
                session_id: &request.session_id,
                block_id: &request.block_id,
                args: params::Format {
                    format: &request.format,
                    trim: request.trim,
                    unwrap: request.unwrap,
                    max_bytes: request.max_bytes,
                },
            },
        )
        .await
    }

    pub async fn terminal_blob_read(&self, request: TerminalBlobReadRequest) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::TerminalBlobRead,
            params::Terminal {
                session_id: &request.session_id,
                block_id: &request.block_id,
                args: params::BlobRead {
                    id: request.id,
                    offset: request.offset,
                    max_bytes: request.max_bytes,
                },
            },
        )
        .await
    }

    pub async fn terminal_write(&self, request: TerminalWriteRequest) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::TerminalWrite,
            params::Terminal {
                session_id: &request.session_id,
                block_id: &request.block_id,
                args: params::Write { data: &request.data },
            },
        )
        .await
    }

    pub async fn terminal_program_status(&self, session_id: &str, block_id: &str) -> Result<RexReply, RexClientError> {
        self.call_rex(
            RexAdapterMethod::TerminalProgramStatus,
            params::Terminal {
                session_id,
                block_id,
                args: params::Empty {},
            },
        )
        .await
    }

    pub async fn block_event_key(
        &self,
        session_id: &str,
        block_id: &str,
        key: &KeyStroke,
    ) -> Result<RexReply, RexClientError> {
        let payload = block_event_request(session_id, block_id, key)?;
        self.call_rex(RexAdapterMethod::BlockEvent, payload).await
    }

    pub async fn send_keys(
        &self,
        session_id: &str,
        block_id: &str,
        keys: &[KeyStroke],
    ) -> Result<usize, RexClientError> {
        let generation = self.connection_generation().ok_or(RexClientError::NotConnected)?;
        send_keys_on_generation(self, generation, session_id, block_id, keys).await
    }

    async fn call_rex(&self, method: RexAdapterMethod, params: impl Serialize) -> Result<RexReply, RexClientError> {
        let payload = params::to_json(params)?;
        let method = RexMethod::new(method.as_str())
            .map_err(|error| RexClientError::Protocol(format!("invalid Rex method: {error}")))?;
        self.call(RexRequest { method, payload }).await
    }
}

pub(crate) async fn send_keys_on_generation(
    client: &dyn RexClient,
    generation: u64,
    session_id: &str,
    block_id: &str,
    keys: &[KeyStroke],
) -> Result<usize, RexClientError> {
    // Validate the entire sequence before the first write.
    let events = keys
        .iter()
        .enumerate()
        .map(|(index, key)| {
            super::lower_block_event(session_id, block_id, key).map_err(|source| super::KeyLoweringError::AtIndex {
                index,
                source: Box::new(source),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let method = RexMethod::new(RexAdapterMethod::BlockEvent.as_str())
        .map_err(|error| RexClientError::Protocol(format!("invalid Rex method: {error}")))?;
    for (index, payload) in events.into_iter().enumerate() {
        client
            .call_on_generation(
                generation,
                RexRequest {
                    method: method.clone(),
                    payload,
                },
            )
            .await
            .map_err(|source| RexClientError::KeyDelivery {
                index,
                source: Box::new(source),
            })?;
    }
    Ok(keys.len())
}
