use trogonai_harness_acp::hosted::{HostedPolicy, RecoveryAdvice};

use crate::bindings::trogonstack::trogonai::hosted_policy as wit;

pub(super) struct LauncherPolicy;

impl HostedPolicy for LauncherPolicy {
    fn history_budget(&self, available_tokens: u64, removable_messages: u32) -> Option<u64> {
        wit::history_budget(available_tokens, removable_messages)
    }

    fn recover_overflow(&self, status: u16, removable_messages: u32) -> RecoveryAdvice {
        match wit::recover_overflow(status, removable_messages) {
            wit::RecoveryAdvice::RetryShorter => RecoveryAdvice::RetryShorter,
            wit::RecoveryAdvice::Stop => RecoveryAdvice::Stop,
        }
    }
}
