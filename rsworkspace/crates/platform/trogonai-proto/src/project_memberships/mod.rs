//! Project membership contracts (ADR#0066, ADR#0120): the policy plane's
//! per-project membership events, state and service requests, with event and
//! snapshot codecs for the decider runtime.

mod codec;

pub use crate::r#gen::trogonai::policy::project_memberships::service::v1alpha1 as service_v1alpha1;
pub use crate::r#gen::trogonai::policy::project_memberships::state::v1alpha1 as state_v1alpha1;
pub use crate::r#gen::trogonai::policy::project_memberships::v1alpha1;
pub use trogonai_identity_proto::trogonai::projects::projects::v1alpha1 as projects_v1alpha1;

pub use codec::{ProjectMembershipEventPayloadError, ProjectMembershipStateSnapshotPayloadError};
pub use service_v1alpha1::__buffa::oneof::project_membership_request::Command as ProjectMembershipRequestCase;
pub use v1alpha1::__buffa::oneof::project_membership_event::Event as ProjectMembershipEventCase;
