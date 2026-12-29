use std::future::Future;
use std::sync::{Arc, OnceLock};

use trogonai_harness_contracts::Tool;
use trogonai_harness_contracts::provider::{ProviderError, ProviderRequest};
use trogonai_harness_tooling::{GUIDANCE_SEPARATOR, ProviderToolDescriptor, ProviderToolName};

use super::{request_to_wit, web_search_supported_by, wit};

/// Follows the model of each request for the web search the provider executes.
///
/// Inert until a provider-executed descriptor is declared, so a host callback
/// that happens to be named `web_search` is never touched.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProviderWebSearch(Arc<OnceLock<Option<String>>>);

impl ProviderWebSearch {
    pub(crate) fn declare(&self, descriptor: &ProviderToolDescriptor, tool: &dyn Tool) {
        match descriptor.name() {
            ProviderToolName::WebSearch => {
                let _ = self.0.set(tool.guidance().map(str::to_owned));
            }
        }
    }

    pub(super) async fn wire<Catalog>(
        &self,
        request: ProviderRequest,
        catalog: impl FnOnce() -> Catalog,
    ) -> Result<wit::TurnRequest, ProviderError>
    where
        Catalog: Future<Output = Result<Vec<wit::ModelCapabilities>, wit::ProviderError>>,
    {
        let mut wire = request_to_wit(request)?;
        let Some(guidance) = self.0.get() else {
            return Ok(wire);
        };
        let guidance = guidance.as_deref();
        let advertised = wire.tools.advertised.iter().any(is_web_search);
        let guided = guidance.is_some_and(|guidance| guidance_at(&wire.instructions, guidance).is_some());
        if !advertised && !guided {
            return Ok(wire);
        }
        if supported(catalog().await, &wire.model)? {
            return Ok(wire);
        }
        if matches!(&wire.tool_choice, wit::ToolChoice::Named(name) if name == ProviderToolName::WebSearch.as_str()) {
            return Err(ProviderError::BadRequest(
                "the selected model does not offer provider-executed web search".into(),
            ));
        }
        wire.tools.advertised.retain(|tool| !is_web_search(tool));
        if advertised
            && matches!(wire.tool_choice, wit::ToolChoice::Required)
            && wire.tools.advertised.is_empty()
            && wire.tools.additional.is_empty()
            && wire.tools.selected_dynamic.is_empty()
        {
            return Err(ProviderError::BadRequest(
                "no tool remains for a required tool call on the selected model".into(),
            ));
        }
        if let Some(guidance) = guidance
            && let Some((index, rest)) = guidance_at(&wire.instructions, guidance)
        {
            if rest.is_empty() {
                wire.instructions.remove(index);
            } else {
                wire.instructions[index] = wit::Message::System(rest);
            }
        }
        Ok(wire)
    }
}

fn is_web_search(tool: &wit::ToolSpec) -> bool {
    tool.name == ProviderToolName::WebSearch.as_str()
}

fn supported(
    catalog: Result<Vec<wit::ModelCapabilities>, wit::ProviderError>,
    model: &str,
) -> Result<bool, ProviderError> {
    match catalog {
        Ok(entries) => Ok(web_search_supported_by(&entries, model)),
        Err(wit::ProviderError::Cancelled) => Err(ProviderError::Cancelled),
        Err(_) => Ok(false),
    }
}

/// The instruction carrying `guidance` as one whole entry, and what remains of it.
fn guidance_at(instructions: &[wit::Message], guidance: &str) -> Option<(usize, String)> {
    instructions.iter().enumerate().find_map(|(index, instruction)| {
        let wit::Message::System(text) = instruction else {
            return None;
        };
        without_guidance(text, guidance).map(|rest| (index, rest))
    })
}

fn without_guidance(text: &str, guidance: &str) -> Option<String> {
    if guidance.is_empty() {
        return None;
    }
    if text == guidance {
        return Some(String::new());
    }
    if let Some(after) = text
        .strip_prefix(guidance)
        .and_then(|after| after.strip_prefix(GUIDANCE_SEPARATOR))
    {
        return Some(after.to_owned());
    }
    if let Some(before) = text
        .strip_suffix(guidance)
        .and_then(|before| before.strip_suffix(GUIDANCE_SEPARATOR))
    {
        return Some(before.to_owned());
    }
    let middle = format!("{GUIDANCE_SEPARATOR}{guidance}{GUIDANCE_SEPARATOR}");
    text.find(&middle)
        .map(|at| format!("{}{GUIDANCE_SEPARATOR}{}", &text[..at], &text[at + middle.len()..]))
}
