use crate::bindings;
use crate::bindings::exports::trogonstack::trogonai_tool::tool::Guest;
use crate::bindings::trogonstack::trogonai_invocation::invocation_context::{Invocation, ToolAuthority};
use crate::bindings::trogonstack::trogonai_tool::types::{CallError, CallRequest, Definition, Outcome};

use crate::tool::{self, NAME};

pub struct Component;

impl Guest for Component {
    fn describe() -> Definition {
        tool::definition()
    }

    async fn call(context: Invocation, authority: ToolAuthority, request: CallRequest) -> Result<Outcome, CallError> {
        if !authority.valid() {
            return Err(CallError::Denied("tool authority was already consumed".to_owned()));
        }
        if authority.tool().value != NAME || request.name != NAME {
            return Err(CallError::Unsupported(format!(
                "this component only implements `{NAME}`"
            )));
        }
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }
        tool::call(context, request).await
    }
}

bindings::export!(Component with_types_in crate::bindings);
