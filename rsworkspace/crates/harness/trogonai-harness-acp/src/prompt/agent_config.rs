//! Building the runtime configuration one ACP turn hands its agent.

use std::sync::Arc;

use trogonai_harness_agent::runtime_config::{GatewayTarget, RootAuthority, RuntimeConfig, StepBudget, SystemPreamble};
use trogonai_harness_contracts::provider::{ResponsesCacheFormat, ResponsesCacheKey};
use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_session::writable::{ExternalPrompt, ExternalPromptOrigin};

use crate::prompt::client_system_prompt::ClientSystemPrompt;
use crate::prompt_seam::PromptHandles;

/// The pieces of a turn's system preamble and tool advertisement that come
/// from outside `buildAgentConfig`'s own reach: skills, gateway tools, and
/// whatever the person's own configuration says about the tools.
#[derive(Debug, Clone, Default)]
pub struct AgentConfigSections {
    /// Instructions the embedding host sent beside its tools.
    pub host_instructions: String,
    /// The validated system prompt an ACP client sent for this session, if
    /// any. Composed after `host_instructions`, never a source of tool or
    /// filesystem permission authority.
    pub client_system_prompt: Option<ClientSystemPrompt>,
    /// The skills the agent may reach for, described once.
    pub skills_prompt_section: String,
    /// Whether `skills_prompt_section` left skills out for size.
    pub skills_omitted: bool,
    /// The skills the person named by hand, re-sent every step.
    pub explicit_skills_prompt_section: String,
    /// What the person's own configuration says about the tools.
    pub custom_tool_guidance: String,
}

pub(super) fn configured_responses<Transport>(handles: &PromptHandles<Transport>) -> bool {
    let provider = handles.session.settings().provider;
    let connection = handles.connection.borrow();
    matches!(provider, trogonai_harness_types::ProviderId::Configured(_))
        && connection
            .configured_providers
            .get(provider.label())
            .is_some_and(|definition| {
                matches!(
                    definition.protocol,
                    trogonai_harness_config::Protocol::OpenaiResponses { .. }
                )
            })
}

/// The same session can reopen without disclosing its storage identifier.
pub(super) fn cache_partition(format: Option<ResponsesCacheFormat>, session: &str) -> Option<ResponsesCacheKey> {
    let format = format?;
    let hash = trogonai_harness_types::ContentHash::of(format!("responses-cache-v1\0{session}").as_bytes());
    let mut key = hash.to_string();
    key.truncate(32);
    if format == ResponsesCacheFormat::Hyphenated {
        for index in [20, 16, 12, 8] {
            key.insert(index, '-');
        }
    }
    ResponsesCacheKey::new(&key)
}

/// Assembles the runtime configuration one turn's agent runs under.
#[must_use]
pub fn build_agent_config<Transport>(
    handles: &PromptHandles<Transport>,
    sections: AgentConfigSections,
    external: Option<&ExternalPrompt>,
) -> RuntimeConfig {
    let settings = handles.session.settings();
    let access_scope = handles
        .workspace_root
        .clone()
        .map(|root| handles.workspace_access.scope(root));
    let current_prompt_is_root_authority = matches!(
        external.map(|prompt| prompt.origin),
        Some(ExternalPromptOrigin::PersistentChild)
    );

    let mut config = RuntimeConfig::new(
        GatewayTarget::new(handles.cfg.gateway_chat_url.clone(), handles.cfg.gateway_retry_count),
        handles.session.cancel_token.clone(),
    );
    let session_policy = handles.session.prompt_policy.borrow().clone();
    let prompt_policy = session_policy
        .as_ref()
        .unwrap_or(&handles.cfg.prompt_policy)
        .for_route(&settings.provider, &settings.model);
    let mut system_prompt = prompt_policy.system_prompt().to_owned();
    if !sections.host_instructions.is_empty() {
        if system_prompt.is_empty() {
            system_prompt = sections.host_instructions.clone();
        } else {
            system_prompt.push_str("\n\n");
            system_prompt.push_str(&sections.host_instructions);
        }
    }
    system_prompt = ClientSystemPrompt::compose(&system_prompt, sections.client_system_prompt.as_ref());
    config.preamble = SystemPreamble {
        system_prompt,
        custom_tool_guidance: sections.custom_tool_guidance,
        skills_section: sections.skills_prompt_section,
        skills_omitted: sections.skills_omitted,
        explicit_skills_section: sections.explicit_skills_prompt_section,
        turn_guidance: prompt_policy.turn_guidance().to_owned(),
        definition: Some(prompt_policy.digest()),
    };
    config.steps = StepBudget::of(settings.agent_step_limit).paced(handles.cfg.step_pacing);
    handles.cfg.turn_policy.apply(&mut config);
    if configured_responses(handles) {
        config.prompt_cache_key = cache_partition(config.responses.session_cache, handles.session.session_id.as_str());
    } else {
        config.responses = Default::default();
    }
    if handles.connection.borrow().hosted.is_some() {
        config.tool_descriptions = trogonai_harness_contracts::provider::ToolDescriptions::Complete;
    }
    config.request_policy = handles.cfg.request_policy;
    config.history = handles.cfg.history_strategy;
    config.turn_tokens = settings.turn_tokens;
    config.session_tokens = handles.connection.borrow().session_tokens;
    config.settings.result_limit = settings.max_tool_result_bytes;
    config.settings.fast_mode = settings.fast_mode;
    config.settings.service_tier = settings.service_tier.effective();
    config.settings.routing = settings.provider_routing.clone();
    config.settings.effort = settings.effort.clone();
    config.settings.first_call_tool_choice = settings.first_call_tool_choice.clone();
    config.workspace_root = handles.workspace_root.clone();
    config.access_scope = access_scope;
    config.authority = RootAuthority {
        origin: if current_prompt_is_root_authority {
            ReviewOrigin::Subagent
        } else {
            ReviewOrigin::Root
        },
        context: None,
        messages: external
            .map(|prompt| prompt.root_user_messages.clone())
            .unwrap_or_default(),
        evidence_complete: external.is_some_and(|prompt| prompt.evidence_complete),
        current_prompt_is_root_authority,
    };
    config.context_limits = handles.context_limits;
    config.project_notes = handles
        .workspace_root
        .as_ref()
        .filter(|_| handles.connection.borrow().project_notes)
        .map(|root| {
            trogonai_harness_agent::project_notes::ProjectNotes::under(Arc::clone(&handles.host.files), root.as_path())
        });
    config.session_history_note = crate::prompt::session_history::note(handles);
    config.notes_review = crate::prompt::session_history::reviewed(handles);
    config
}

#[cfg(test)]
mod tests;
