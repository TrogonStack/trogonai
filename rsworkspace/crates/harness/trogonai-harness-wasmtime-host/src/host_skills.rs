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
mod tests {
    use trogonai_harness_skills::{HostSkill, SkillCatalog};
    use trogonai_harness_tool_roles::{Capability, ComponentProfile};

    use crate::HostState;
    use crate::core::trogonstack::trogonai_invocation::{capability_discovery, types as invocation_types};
    use crate::skills_embed::trogonstack::trogonai::host_skills::{SkillError, SkillReadRequest};

    fn sample_catalog() -> SkillCatalog {
        let skill =
            HostSkill::new("review", "Review changes carefully", "Step 1: inspect diffs.").expect("valid skill");
        SkillCatalog::new([skill]).expect("valid catalog")
    }

    fn discovery_entry(state: &mut HostState) -> (u64, invocation_types::CapabilityState) {
        let catalog = capability_discovery::Host::catalog(state);
        let entry = catalog
            .operations
            .into_iter()
            .find(|entry| entry.operation == invocation_types::Capability::SkillService)
            .expect("SkillService present in capability catalog");
        (catalog.generation, entry)
    }

    #[test]
    fn non_skills_embed_profiles_always_reject_host_skills_even_with_catalog() {
        for profile in [
            ComponentProfile::Core,
            ComponentProfile::Embed,
            ComponentProfile::Terminal,
            ComponentProfile::Tool,
            ComponentProfile::Provider,
        ] {
            let mut state = HostState::in_memory().with_skills(sample_catalog());
            state.activate_profile(profile);

            let snapshot = state.capability_catalog();
            assert!(!snapshot.declared(Capability::SkillService));
            assert!(!snapshot.granted(Capability::SkillService));
            assert!(!snapshot.available(Capability::SkillService));

            let (_, entry) = discovery_entry(&mut state);
            assert!(!entry.declared && !entry.granted && !entry.available);
            assert!(matches!(state.host_skills_catalog(), Err(SkillError::Denied)));
            assert!(matches!(
                state.host_skills_read(SkillReadRequest {
                    name: Some("review".to_owned()),
                    location: None,
                    resource: None,
                    offset: 0,
                }),
                Err(SkillError::Denied)
            ));
        }
    }

    #[test]
    fn skills_embed_profile_uses_real_authority_epoch_for_availability_and_revocation() {
        let mut default_denied = HostState::in_memory();
        default_denied.activate_skills_embed();
        let (_, denied_entry) = discovery_entry(&mut default_denied);
        assert!(denied_entry.declared && !denied_entry.granted && !denied_entry.available);
        assert!(matches!(default_denied.host_skills_catalog(), Err(SkillError::Denied)));

        let mut granted = HostState::in_memory().with_skills(sample_catalog());
        granted.activate_skills_embed();
        let initial_snapshot = granted.capability_catalog();
        assert!(initial_snapshot.declared(Capability::SkillService));
        assert!(initial_snapshot.granted(Capability::SkillService));
        assert!(initial_snapshot.available(Capability::SkillService));
        let (gen_initial, entry_initial) = discovery_entry(&mut granted);
        assert_eq!(gen_initial, initial_snapshot.epoch().get());
        assert!(entry_initial.declared && entry_initial.granted && entry_initial.available);
        assert!(granted.host_skills_catalog().is_ok());

        let paused_epoch = granted
            .set_capability_availability(Capability::SkillService, false)
            .expect("toggle availability");
        assert!(paused_epoch > initial_snapshot.epoch());
        assert!(!initial_snapshot.is_current(&granted.authority));
        let paused_snapshot = granted.capability_catalog();
        let (gen_paused, entry_paused) = discovery_entry(&mut granted);
        assert_eq!(gen_paused, paused_epoch.get());
        assert!(entry_paused.declared && entry_paused.granted && !entry_paused.available);
        assert!(matches!(granted.host_skills_catalog(), Err(SkillError::Unavailable)));

        let restored_epoch = granted
            .set_capability_availability(Capability::SkillService, true)
            .expect("restore availability");
        assert!(restored_epoch > paused_epoch);
        assert!(!paused_snapshot.is_current(&granted.authority));
        let restored_snapshot = granted.capability_catalog();
        assert!(granted.host_skills_catalog().is_ok());

        let revoked_epoch = granted
            .revoke_capability(Capability::SkillService)
            .expect("revoke capability");
        assert!(revoked_epoch > restored_epoch);
        assert!(!restored_snapshot.is_current(&granted.authority));
        let (gen_revoked, entry_revoked) = discovery_entry(&mut granted);
        assert_eq!(gen_revoked, revoked_epoch.get());
        assert!(entry_revoked.declared && !entry_revoked.granted && !entry_revoked.available);
        assert!(matches!(granted.host_skills_catalog(), Err(SkillError::Denied)));
        assert!(matches!(
            granted.host_skills_read(SkillReadRequest {
                name: Some("review".to_owned()),
                location: None,
                resource: None,
                offset: 0,
            }),
            Err(SkillError::Denied)
        ));
    }
}
