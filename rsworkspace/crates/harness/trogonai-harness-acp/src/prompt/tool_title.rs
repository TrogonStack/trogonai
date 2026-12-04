//! What a client shows as the name of a tool call.

use std::borrow::Cow;

use trogonai_harness_tooling::label::ActionInput;
use trogonai_harness_tooling::registry::Registry;
use trogonai_harness_types::ToolCall;

/// The title a client is given for `call`.
///
/// A registered tool is titled with the line a surface shows while it runs,
/// which names what the call is acting on. The tool's action word alone reads
/// the same for every call to it, and a client has nothing else to tell two
/// pending calls apart by.
#[must_use]
pub fn describe_tool_title<'call>(registry: &Registry, call: &'call ToolCall) -> Cow<'call, str> {
    registry.get(&call.name).map_or_else(
        || Cow::Borrowed(call.name.as_str()),
        |tool| match ActionInput::new(registry, call).plain_label() {
            // A call that names nothing leaves the action word followed by a
            // space, which is the action word.
            Ok(mut title) => {
                title.truncate(title.trim_end().len());
                Cow::Owned(title)
            }
            Err(_) => tool.presentation().action_label,
        },
    )
}

#[cfg(test)]
mod tests;
