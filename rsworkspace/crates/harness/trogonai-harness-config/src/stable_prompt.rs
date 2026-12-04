//! The stable system messages every provider request opens with.

use trogonai_harness_types::chat::Message;

/// Config-owned text that forms the stable prefix of every provider request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StablePromptSections<'a> {
    /// The instructions the agent runs under.
    pub system_prompt: &'a str,
    /// What the person's own configuration says about the tools.
    pub custom_tool_guidance: &'a str,
    /// The skills the agent may reach for, described once.
    pub skill_catalog_text: Option<&'a str>,
    /// Instructions the embedding host supplied for this session.
    pub host_instructions: &'a str,
    /// What this particular model needs said that the others do not.
    pub model_prompt_overlay: Option<&'a str>,
}

impl<'a> StablePromptSections<'a> {
    /// Appends each non-empty config-owned section in stable order.
    pub fn append_to(&self, messages: &mut Vec<Message>) {
        for content in [
            self.system_prompt,
            self.custom_tool_guidance,
            self.skill_catalog_text.unwrap_or(""),
            self.host_instructions,
        ] {
            if !content.is_empty() {
                messages.push(Message::system(content.to_owned()));
            }
        }
        if let Some(overlay) = self.model_prompt_overlay.filter(|text| !text.is_empty()) {
            messages.push(Message::system(overlay.to_owned()));
        }
    }
}

/// Appends the config-owned stable prefix, then optional project context.
pub fn append_stable_prompt_context(
    sections: &StablePromptSections<'_>,
    project_context: Option<&str>,
    messages: &mut Vec<Message>,
) {
    sections.append_to(messages);
    if let Some(content) = project_context.filter(|text| !text.is_empty()) {
        messages.push(Message::system(content.to_owned()));
    }
}

#[cfg(test)]
mod tests;
