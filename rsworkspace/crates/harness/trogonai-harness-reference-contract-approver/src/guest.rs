#[allow(unsafe_code, reason = "wit-bindgen generates the export and import glue")]
mod bindings;

use bindings::exports::trogonstack::trogonai_contract::approver::{Decision, Guest};
use bindings::trogonstack::trogonai_contract::types::Contract;

use crate::policy::{Draft, review};

struct Component;

impl Guest for Component {
    async fn review(draft: Contract) -> Decision {
        let programs: Vec<&str> = draft.checks.iter().map(|check| check.program.as_str()).collect();
        match review(&Draft {
            programs: &programs,
            protected: draft.protected.len(),
            max_attempts: draft.max_attempts,
        }) {
            Ok(()) => Decision::Approve,
            Err(reason) => Decision::Deny(reason),
        }
    }
}
