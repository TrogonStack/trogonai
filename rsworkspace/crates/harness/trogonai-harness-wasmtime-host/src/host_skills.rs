//! Host adapter serving explicit, bounded, immutable host-supplied skills to
//! the opt-in `skills-embed` world.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::future::{Future, ready};

use trogonai_harness_skills::{HostSkillReadError, HostSkillReadRequest, SkillCatalog};
use trogonai_harness_tool_roles::{Capability, ComponentProfile};
use wasmtime::component::{Accessor, HasSelf, Linker};

use crate::HostState;
use crate::skills_embed::trogonstack::trogonai::host_skills as wit;

type HostData = HasSelf<HostState>;

impl wit::Host for HostState {}

impl HostState {
    fn admitted_skill_catalog(&self) -> Result<&SkillCatalog, wit::SkillError> {
        let snapshot = self.authority.snapshot();
        if snapshot.profile() != ComponentProfile::SkillsEmbed {
            return Err(wit::SkillError::Denied);
        }
        if !snapshot.granted(Capability::SkillService) {
            return Err(wit::SkillError::Denied);
        }
        if !snapshot.available(Capability::SkillService) {
            return Err(wit::SkillError::Unavailable);
        }
        self.skills.as_ref().ok_or(wit::SkillError::Unavailable)
    }

    /// Returns the host-admitted skill catalog view, failing closed without a
    /// live [`Capability::SkillService`] grant on [`ComponentProfile::SkillsEmbed`].
    pub fn host_skills_catalog(&self) -> Result<wit::SkillCatalog, wit::SkillError> {
        let catalog = self.admitted_skill_catalog()?;
        Ok(wit::SkillCatalog {
            prompt_section: catalog.prompt_section(),
        })
    }

    /// Reads one bounded chunk of an admitted skill or resource, re-checking
    /// the current [`Capability::SkillService`] grant on every call.
    pub fn host_skills_read(&self, request: wit::SkillReadRequest) -> Result<wit::SkillChunk, wit::SkillError> {
        let catalog = self.admitted_skill_catalog()?;
        let offset = usize::try_from(request.offset).map_err(|_| wit::SkillError::InvalidRequest)?;
        let read = catalog
            .read(HostSkillReadRequest {
                name: request.name.as_deref(),
                location: request.location.as_deref(),
                resource: request.resource.as_deref(),
                offset,
            })
            .map_err(map_read_error)?;
        Ok(wit::SkillChunk {
            skill_name: read.skill_name,
            resource: read.resource,
            content: read.content,
            complete: read.complete,
        })
    }
}

fn map_read_error(error: HostSkillReadError) -> wit::SkillError {
    match error {
        HostSkillReadError::NotFound(_) => wit::SkillError::NotFound,
        HostSkillReadError::InvalidResourcePath
        | HostSkillReadError::InvalidRequest(_)
        | HostSkillReadError::InvalidOffset => wit::SkillError::InvalidRequest,
        HostSkillReadError::LimitExceeded(_) => wit::SkillError::LimitExceeded,
    }
}

impl wit::HostWithStore<HostState> for HostData {
    fn catalog(
        accessor: &Accessor<HostState, Self>,
    ) -> impl Future<Output = Result<wit::SkillCatalog, wit::SkillError>> + Send {
        ready(accessor.with(|mut access| access.get().host_skills_catalog()))
    }

    fn read(
        accessor: &Accessor<HostState, Self>,
        request: wit::SkillReadRequest,
    ) -> impl Future<Output = Result<wit::SkillChunk, wit::SkillError>> + Send {
        ready(accessor.with(|mut access| access.get().host_skills_read(request)))
    }
}

pub(crate) fn add_to_linker(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    wit::add_to_linker::<_, HostData>(linker, |state| state)
}

#[cfg(test)]
mod tests;
