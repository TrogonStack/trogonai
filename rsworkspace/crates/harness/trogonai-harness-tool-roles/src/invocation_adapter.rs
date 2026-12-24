//! Wasmtime adapter for host-minted invocation and tool-authority resources.
//!
//! The guest receives handles the host pushed into the resource table. The WIT
//! interface has no constructor, so a guest cannot mint a session, a workspace
//! scope, a budget, or a grant. Active embed worlds do not import this
//! interface; tool and provider roles stay contract-only.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::time::Duration;

use trogonai_harness_host::CancelToken;
use trogonai_harness_types::ToolName;
use wasmtime::component::{HasSelf, Linker, Resource, ResourceTable};

use crate::{
    Capability, CapabilityAuthority, CapabilityCatalog, CapabilityState, ComponentProfile, Invocation, InvocationError,
    InvocationInput, InvocationRegistry,
};

/// Generated contract for the role-facing invocation world.
#[allow(missing_docs)]
pub mod bindings;

use bindings::trogonstack::trogonai_invocation::{invocation_context, types as wit_types};

type InvocationData = HasSelf<InvocationAdapter>;

/// Marker for a host-minted invocation resource.
pub enum CallResource {}

/// Marker for a host-minted tool-authority resource.
pub enum AuthorityResource {}

struct MintedCall {
    invocation: Invocation,
}

struct MintedAuthority {
    call: String,
    tool: String,
    generation: u64,
    valid: bool,
}

/// Host table that mints invocation resources and answers their WIT methods.
pub struct InvocationAdapter {
    table: ResourceTable,
    registry: InvocationRegistry,
    authority: CapabilityAuthority,
    cancellation: CancelToken,
}

impl InvocationAdapter {
    /// Creates an adapter for one component profile. Grants start empty.
    #[must_use]
    pub fn new(profile: ComponentProfile) -> Self {
        Self {
            table: ResourceTable::new(),
            registry: InvocationRegistry::default(),
            authority: CapabilityAuthority::new(profile),
            cancellation: CancelToken::new(),
        }
    }

    /// Makes `cancellation` a request every invocation reads as its own, so a
    /// guest hears of it as soon as it is made.
    pub(crate) fn set_cancellation(&mut self, cancellation: CancelToken) {
        self.cancellation = cancellation;
    }

    /// The authority this adapter revalidates before an effect.
    #[must_use]
    pub const fn authority(&self) -> &CapabilityAuthority {
        &self.authority
    }

    #[cfg(test)]
    pub(crate) fn resource_count(&mut self) -> usize {
        self.table.iter_mut().count()
    }

    /// Validates untrusted values and pushes one invocation the guest cannot forge.
    pub fn begin(
        &mut self,
        input: InvocationInput,
        required: Capability,
    ) -> Result<Resource<CallResource>, InvocationError> {
        let invocation = self.registry.begin(input, &self.authority, required)?;
        self.table
            .push(MintedCall { invocation })
            .map(|resource| Resource::new_own(resource.rep()))
            .map_err(|_| InvocationError::InvalidBudget)
    }

    /// Mints single-use authority for the call already bound to `invocation`.
    ///
    /// The call id comes from the invocation. A tool name the host has not
    /// accepted never becomes a resource.
    pub fn prove_tool(
        &mut self,
        invocation: &Resource<CallResource>,
        tool: &str,
    ) -> Result<Resource<AuthorityResource>, InvocationError> {
        let minted = self.minted(invocation)?;
        minted.invocation.ensure_live(&self.authority)?;
        let call = minted
            .invocation
            .info()
            .call
            .as_ref()
            .ok_or(InvocationError::InvalidIdentity)?
            .as_str()
            .to_owned();
        if ToolName::new(tool).is_err() {
            return Err(InvocationError::InvalidIdentity);
        }
        let generation = minted.invocation.catalog().epoch().get();
        self.table
            .push(MintedAuthority {
                call,
                tool: tool.to_owned(),
                generation,
                valid: true,
            })
            .map(|resource| Resource::new_own(resource.rep()))
            .map_err(|_| InvocationError::InvalidBudget)
    }

    /// Consumes authority once. A second consume performs no effect.
    pub fn consume(&mut self, authority: &Resource<AuthorityResource>) -> Result<(), InvocationError> {
        let proof = self
            .table
            .get_mut(&Resource::<MintedAuthority>::new_borrow(authority.rep()))
            .map_err(|_| InvocationError::Revoked)?;
        if !proof.valid {
            return Err(InvocationError::Duplicate);
        }
        proof.valid = false;
        Ok(())
    }

    /// Values the guest is allowed to read back.
    pub fn read_info(&self, invocation: &Resource<CallResource>) -> Result<wit_types::InvocationInfo, InvocationError> {
        let minted = self.minted(invocation)?;
        let info = minted.invocation.info();
        let deadline = minted
            .invocation
            .remaining_deadline(&self.authority)
            .ok()
            .flatten()
            .map(duration_nanos);
        Ok(wit_types::InvocationInfo {
            id: wit_types::InvocationId {
                value: minted.invocation.id(),
            },
            session: wit_types::SessionId {
                value: info.session.as_str().to_owned(),
            },
            turn: wit_types::TurnId { value: info.turn.get() },
            call: info.call.as_ref().map(|call| wit_types::ToolCallId {
                value: call.as_str().to_owned(),
            }),
            workspaces: info
                .workspaces
                .iter()
                .map(|workspace| wit_types::WorkspaceId {
                    value: workspace.as_str().to_owned(),
                })
                .collect(),
            limits: wit_types::InvocationLimits {
                max_input_bytes: info.max_input_bytes.get(),
                max_result_bytes: info.max_result_bytes.get(),
                deadline_monotonic_nanos: deadline,
            },
        })
    }

    /// The catalog frozen at mint time, not a later grant.
    pub fn read_capabilities(
        &self,
        invocation: &Resource<CallResource>,
    ) -> Result<wit_types::CapabilityCatalog, InvocationError> {
        let catalog = self.minted(invocation)?.invocation.catalog().clone();
        Ok(catalog_to_wit(&catalog))
    }

    /// Whether this invocation has been cancelled.
    pub fn is_cancelled(&self, invocation: &Resource<CallResource>) -> Result<bool, InvocationError> {
        let minted = self.minted(invocation)?;
        Ok(self.cancellation.is_cancelled() || minted.invocation.cancel_token().is_cancelled())
    }

    /// The cancellation token shared with this invocation's async work.
    pub fn cancel_token(&self, invocation: &Resource<CallResource>) -> Result<CancelToken, InvocationError> {
        Ok(self.minted(invocation)?.invocation.cancel_token())
    }

    /// Asks the host to cancel work still bound to this invocation.
    pub fn cancel_call(&self, invocation: &Resource<CallResource>) -> Result<(), InvocationError> {
        self.minted(invocation)?.invocation.cancel();
        Ok(())
    }

    pub(crate) fn release_tool_call(
        &mut self,
        invocation: Resource<CallResource>,
        authority: Resource<AuthorityResource>,
    ) {
        let _ = self.table.delete(Resource::<MintedAuthority>::new_own(authority.rep()));
        let _ = self.drop_call(invocation);
    }

    /// Drops the invocation resource and cancels its token.
    pub fn drop_call(&mut self, invocation: Resource<CallResource>) -> Result<(), InvocationError> {
        self.table
            .delete(Resource::<MintedCall>::new_own(invocation.rep()))
            .map(|_| ())
            .map_err(|_| InvocationError::Revoked)
    }

    fn minted(&self, invocation: &Resource<CallResource>) -> Result<&MintedCall, InvocationError> {
        self.table
            .get(&Resource::<MintedCall>::new_borrow(invocation.rep()))
            .map_err(|_| InvocationError::Revoked)
    }

    fn authority_proof(&self, authority: &Resource<AuthorityResource>) -> Result<&MintedAuthority, InvocationError> {
        self.table
            .get(&Resource::<MintedAuthority>::new_borrow(authority.rep()))
            .map_err(|_| InvocationError::Revoked)
    }
}

/// Links invocation resources. Interaction stays unlinked until a role needs it.
pub fn add_to_linker(linker: &mut Linker<InvocationAdapter>) -> wasmtime::Result<()> {
    invocation_context::add_to_linker::<_, InvocationData>(linker, |state| state)
}

/// Traps the guest call that named an invocation or authority the host no
/// longer holds, instead of panicking the host.
fn trap(error: InvocationError) -> wasmtime::Error {
    wasmtime::Error::msg(format!("invocation resource is not live: {error:?}"))
}

fn duration_nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn catalog_to_wit(catalog: &CapabilityCatalog) -> wit_types::CapabilityCatalog {
    wit_types::CapabilityCatalog {
        generation: catalog.epoch().get(),
        operations: catalog.states().map(state_to_wit).collect(),
    }
}

fn state_to_wit(state: CapabilityState) -> wit_types::CapabilityState {
    wit_types::CapabilityState {
        operation: match state.operation {
            Capability::ConfigStore => wit_types::Capability::ConfigStore,
            Capability::PromptHistory => wit_types::Capability::PromptHistory,
            Capability::SessionStore => wit_types::Capability::SessionStore,
            Capability::OauthStore => wit_types::Capability::OauthStore,
            Capability::ResultStore => wit_types::Capability::ResultStore,
            Capability::ToolCatalog => wit_types::Capability::ToolCatalog,
            Capability::ToolCall => wit_types::Capability::ToolCall,
            Capability::WorkspaceInfo => wit_types::Capability::WorkspaceInfo,
            Capability::WorkspaceExecute => wit_types::Capability::WorkspaceExecute,
            Capability::ClipboardRead => wit_types::Capability::ClipboardRead,
            Capability::ClipboardWrite => wit_types::Capability::ClipboardWrite,
            Capability::UrlOpen => wit_types::Capability::UrlOpen,
            Capability::Terminal => wit_types::Capability::Terminal,
            Capability::OutboundHttp => wit_types::Capability::OutboundHttp,
            Capability::WorkspaceContext => wit_types::Capability::WorkspaceContext,
            Capability::Instructions => wit_types::Capability::Instructions,
            Capability::Interaction => wit_types::Capability::Interaction,
            Capability::SkillService => wit_types::Capability::SkillService,
            Capability::MemoryService => wit_types::Capability::MemoryService,
            Capability::WebSearch => wit_types::Capability::WebSearch,
            Capability::WebFetch => wit_types::Capability::WebFetch,
            Capability::McpClient => wit_types::Capability::McpClient,
            Capability::ProviderTurn => wit_types::Capability::ProviderTurn,
        },
        declared: state.declared,
        granted: state.granted,
        available: state.available,
    }
}

impl invocation_context::HostInvocation for InvocationAdapter {
    fn drop(&mut self, resource: Resource<invocation_context::Invocation>) -> wasmtime::Result<()> {
        let _ = self.drop_call(Resource::new_own(resource.rep()));
        Ok(())
    }

    fn info(
        &mut self,
        resource: Resource<invocation_context::Invocation>,
    ) -> wasmtime::Result<wit_types::InvocationInfo> {
        self.read_info(&Resource::new_borrow(resource.rep())).map_err(trap)
    }

    fn capabilities(
        &mut self,
        resource: Resource<invocation_context::Invocation>,
    ) -> wasmtime::Result<wit_types::CapabilityCatalog> {
        self.read_capabilities(&Resource::new_borrow(resource.rep()))
            .map_err(trap)
    }

    fn cancelled(&mut self, resource: Resource<invocation_context::Invocation>) -> wasmtime::Result<bool> {
        self.is_cancelled(&Resource::new_borrow(resource.rep())).map_err(trap)
    }

    fn request_cancel(&mut self, resource: Resource<invocation_context::Invocation>) -> wasmtime::Result<()> {
        self.cancel_call(&Resource::new_borrow(resource.rep())).map_err(trap)
    }
}

impl invocation_context::Host for InvocationAdapter {}

impl invocation_context::HostToolAuthority for InvocationAdapter {
    fn drop(&mut self, resource: Resource<invocation_context::ToolAuthority>) -> wasmtime::Result<()> {
        let _ = self.table.delete(Resource::<MintedAuthority>::new_own(resource.rep()));
        Ok(())
    }

    fn call(
        &mut self,
        resource: Resource<invocation_context::ToolAuthority>,
    ) -> wasmtime::Result<wit_types::ToolCallId> {
        let proof = self
            .authority_proof(&Resource::new_borrow(resource.rep()))
            .map_err(trap)?;
        Ok(wit_types::ToolCallId {
            value: proof.call.clone(),
        })
    }

    fn tool(&mut self, resource: Resource<invocation_context::ToolAuthority>) -> wasmtime::Result<wit_types::ToolName> {
        let proof = self
            .authority_proof(&Resource::new_borrow(resource.rep()))
            .map_err(trap)?;
        Ok(wit_types::ToolName {
            value: proof.tool.clone(),
        })
    }

    fn generation(&mut self, resource: Resource<invocation_context::ToolAuthority>) -> wasmtime::Result<u64> {
        Ok(self
            .authority_proof(&Resource::new_borrow(resource.rep()))
            .map_err(trap)?
            .generation)
    }

    fn valid(&mut self, resource: Resource<invocation_context::ToolAuthority>) -> wasmtime::Result<bool> {
        Ok(self
            .authority_proof(&Resource::new_borrow(resource.rep()))
            .map_err(trap)?
            .valid)
    }
}

#[cfg(test)]
mod tests;
