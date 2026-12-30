#[cfg(feature = "native")]
mod admission;
#[cfg(feature = "native")]
mod artifact;
#[cfg(feature = "native")]
mod composition;
mod constants;
mod decoder;
mod error;
#[cfg(feature = "native")]
mod lease;
#[cfg(feature = "native")]
mod owner;
mod registry;
#[cfg(feature = "native")]
mod revision_owner;
mod shape;
mod source;
mod variables;

#[cfg(feature = "native")]
pub use admission::{
    ManagedAssistantWriter, ManagedOutcomeWriter, ManagedPlanAdmission, ManagedPlanSourceLease,
    ManagedReadyPlanIdentity, ManagedUserMessageWriter, PlanAdmission, ReadyPlanIdentity,
};
#[cfg(feature = "native")]
pub use artifact::{
    AgentConfigurationArtifactReadError, AgentConfigurationArtifactReader, AgentConfigurationArtifactStoreConfig,
    AgentConfigurationArtifactStoreError, AgentConfigurationArtifactWriteError, AgentConfigurationArtifactWriteOutcome,
    AgentConfigurationArtifactWriter, provision_agent_configuration_artifact_stream,
};
#[cfg(feature = "native")]
pub use composition::{
    CombinedLease, DelegationAuthority, PlanOwnerConfigError, PlanOwnerSet, ReadyPlanOwners, ReadyPlanSource,
    SessionSourceAuthority, VerifiedPlanSourceLease,
};
pub use constants::{
    DEFAULT_MAX_AGENT_REVISION_EVENTS, MAX_AGENT_CONFIGURATION_BYTES, MAX_AGENT_EVENT_BYTES, MAX_AGENT_HISTORY_BYTES,
    MAX_AGENT_ID_BYTES, MAX_STORED_AGENT_CONFIGURATION_BYTES,
};
pub use decoder::{DecodedPlan, RegisteredPlanDecoder};
pub use error::PlanError;
#[cfg(feature = "native")]
pub use lease::PlanAdmissionLease;
#[cfg(feature = "native")]
pub use owner::{DelegationOwnerContext, DelegationSource, PlanOwnerContext, PlanOwners, PlanSourceLease};
#[cfg(feature = "native")]
pub use revision_owner::{
    AgentRegistrationStorage, AgentRevisionConfiguration, AgentRevisionHistory, AgentRevisionHistoryConfig,
    AgentRevisionHistoryError, AgentRevisionRead, AgentRevisionReadError, AgentRevisionReader, AgentRevisionStreamId,
    AgentRevisionSubjects, RegistrationHistory, RegistrationStorageError, provision_agent_revision_history_stream,
};

pub use registry::{AgentRegistryEvent, AgentRegistryState, AgentRevisionEvolveError};
pub use source::{RegisteredPlanInputs, RuntimePlanInterpreter};

pub mod wire;
