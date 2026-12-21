use trogon_sandbox_contract::ProviderDispatchReply;
use trogon_sandbox_protocol::{NativeOptionsError, TargetedHost};

use super::AssignmentHost;
use crate::provider_error::ProviderError;

#[test]
fn native_refusal_keeps_its_type_across_targeted_dispatch() {
    let error = ProviderError::Native(NativeOptionsError::new("unknown option"));
    assert!(matches!(
        AssignmentHost::dispatch_failure(&error),
        ProviderDispatchReply::NativeRejected { native_error } if native_error == "unknown option"
    ));
    assert!(matches!(
        AssignmentHost::dispatch_failure(&ProviderError::Capacity),
        ProviderDispatchReply::LaunchFailed { .. }
    ));
}
