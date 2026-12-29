//! Selection ids refer to a slot in a single immutable catalog generation.
//! A refresh that changes a definition retires every previously granted slot.

use std::sync::atomic::AtomicBool;

use trogonai_harness_host::Tracer;
use trogonai_harness_mcp::McpTransport;
use trogonai_harness_mcp::protocol_negotiation::Protocol;
use trogonai_harness_mcp::selected_schema;
use trogonai_harness_mcp::server_runtime::catalog::McpTool;
use trogonai_harness_mcp::server_runtime::digest::digest_tool_binding_definition;
use trogonai_harness_mcp::server_runtime::published_tools::{
    NoReservedToolNames, ToolPublication, build_protocol_tools, tool_matches_query,
};
use trogonai_harness_mcp::server_runtime::requests::build_tools_list_request;
use trogonai_harness_mcp::server_runtime::tool_rendering::{ContextBound, tool_metadata_json};
use trogonai_harness_types::McpToolBinding;
use trogonai_harness_wasmtime_host::mcp_broker::{OwnerSearchResult, OwnerSelectedTool, SelectionId};
use trogonai_harness_wasmtime_host::mcp_conversion::{selected_tool_to_wit, tool_page_to_wit};

use super::{BrokerReply, BrokerRequest, DISCOVERY_BYTES, Error, Server, limits, tools, validate};

#[derive(Default)]
pub(super) struct Catalog {
    generation: u64,
    page: tools::Page,
    published: Vec<McpTool>,
}

impl Catalog {
    pub(super) async fn refresh(
        &mut self,
        server: &Server,
        force: bool,
        cancelled: Option<&AtomicBool>,
    ) -> Result<(), Error> {
        let generation = server.catalog_generation.get();
        if !force && generation == self.generation {
            return Ok(());
        }

        let limits = tools::Limits::default();
        let mut builder = tools::CatalogBuilder::new(tools::Protocol::Legacy);
        let mut remaining = DISCOVERY_BYTES;
        loop {
            let raw = server
                .request(DISCOVERY_BYTES, cancelled, |id| {
                    build_tools_list_request(
                        id,
                        Protocol::Legacy,
                        builder.next_cursor.as_deref(),
                        env!("CARGO_PKG_VERSION"),
                    )
                })
                .await?;
            remaining = remaining.checked_sub(raw.len()).ok_or(Error::Overflow)?;
            if builder
                .append_response(&raw, 0, &limits)
                .map_err(|_| Error::Unavailable)?
            {
                break;
            }
        }
        if server.catalog_generation.get() != generation {
            return Err(Error::Stale);
        }
        let tools = builder.finish().map_err(|_| Error::Unavailable)?.tools;
        if self.generation == generation && tools == self.page.tools {
            return Ok(());
        }
        if self.generation == generation {
            server.invalidate();
        }
        let current = server.catalog_generation.get();
        if current > u64::from(u32::MAX) {
            return Err(Error::Overflow);
        }
        self.published = build_protocol_tools(
            &ToolPublication {
                server_name: &server.name,
                server_instructions: None,
                transport: McpTransport::Stdio,
                protocol: Protocol::Legacy,
                reserved: &NoReservedToolNames,
                tracer: &Tracer::disabled(),
            },
            &tools,
            &mut Default::default(),
            &mut Default::default(),
        )
        .tools;
        self.generation = current;
        self.page = tools::Page {
            tools,
            ..tools::Page::default()
        };
        Ok(())
    }

    pub(super) fn resolve(&self, selection: SelectionId) -> Result<&McpTool, Error> {
        if selection.get() >> 32 != self.generation {
            return Err(Error::Stale);
        }
        self.published
            .get((selection.get() & u64::from(u32::MAX)) as usize)
            .ok_or(Error::Stale)
    }

    fn select(&self, server: &Server, index: usize, tool: &McpTool) -> OwnerSelectedTool {
        let binding = McpToolBinding {
            runtime_generation: server.generation,
            connection_generation: server.generation,
            catalog_generation: self.generation,
            auth_generation: server.generation,
            authority_id: server.generation,
            definition_digest: digest_tool_binding_definition(tool, None),
        };
        let projection = selected_tool_to_wit(
            tool,
            binding,
            selected_schema::Limits {
                server_instructions: bound(limits::MCP_SERVER_INSTRUCTION_SEARCH_BYTES),
                selected_schema: bound(limits::DEFAULT_MCP_SELECTED_SCHEMA_BYTES),
            },
        );
        OwnerSelectedTool {
            id: SelectionId::new((self.generation << 32) | index as u64),
            info: projection.info,
            advertisement: projection.advertisement,
        }
    }

    pub(super) async fn answer(&mut self, host: &Server, request: BrokerRequest) -> Result<BrokerReply, Error> {
        match request {
            BrokerRequest::ListTools { server, cursor: None } if server.value == host.name => {
                self.refresh(host, true, None).await?;
                Ok(BrokerReply::Tools(tool_page_to_wit(&self.page)))
            }
            BrokerRequest::SearchTools { query, limit } => {
                self.refresh(host, true, None).await?;
                let mut matches = self
                    .published
                    .iter()
                    .enumerate()
                    .filter(|(_, tool)| tool_matches_query(tool, "", &query));
                let mut selected_tools = Vec::new();
                let mut items = Vec::new();
                for (index, tool) in matches
                    .by_ref()
                    .take((limit as usize).min(limits::MAX_MCP_SEARCH_LIMIT))
                {
                    items.push(tool_metadata_json(
                        tool,
                        bound(limits::MCP_TOOL_DESCRIPTION_SEARCH_BYTES),
                    ));
                    selected_tools.push(self.select(host, index, tool));
                }
                Ok(BrokerReply::Search(OwnerSearchResult {
                    model_output: format!("[{}]", items.join(",")),
                    notice: matches.next().map(|_| "Additional tools matched the query.".into()),
                    selected_tools,
                }))
            }
            BrokerRequest::SelectTool { server, name } if server.value == host.name => {
                self.refresh(host, false, None).await?;
                let selection = self
                    .published
                    .iter()
                    .enumerate()
                    .find(|(_, tool)| tool.original_name == name)
                    .or_else(|| {
                        self.published
                            .iter()
                            .enumerate()
                            .find(|(_, tool)| tool.prefixed_name == name)
                    })
                    .map(|(index, tool)| self.select(host, index, tool));
                Ok(BrokerReply::Selected(Box::new(selection)))
            }
            BrokerRequest::Validate {
                selection,
                arguments_json,
            } => {
                self.refresh(host, false, None).await?;
                Ok(BrokerReply::Validation(validate(
                    self.resolve(selection)?,
                    &arguments_json,
                )))
            }
            _ => Err(Error::Denied),
        }
    }
}

fn bound(effective_bytes: usize) -> ContextBound<'static> {
    ContextBound {
        effective_bytes,
        source: "native MCP launcher",
    }
}
