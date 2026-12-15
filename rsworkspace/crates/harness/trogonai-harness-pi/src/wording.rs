// SPDX-License-Identifier: MIT

use trogonai_harness_style::{DiscoveredInstruction, ListedSkill, Opening, OpeningDocs, OpeningModel};

pub(super) fn read() -> crate::ToolWording<'static> {
    crate::ToolWording {
        description: Some(
            "Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). Images are sent as attachments. For text files, output is truncated to 2000 lines or 50KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete.",
        ),
        parameters: &[
            ("/properties/path", "Path to the file to read (relative or absolute)"),
            ("/properties/offset", "Line number to start reading from (1-indexed)"),
            ("/properties/limit", "Maximum number of lines to read"),
        ],
    }
}

pub(super) fn bash() -> crate::ToolWording<'static> {
    crate::ToolWording {
        description: Some(
            "Execute a bash command in the current working directory. Returns stdout and stderr. Output is truncated to last 2000 lines or 50KB (whichever is hit first). If truncated, full output is saved to a temp file. Optionally provide a timeout in seconds.",
        ),
        parameters: &[
            ("/properties/command", "Shell command to execute"),
            (
                "/properties/timeout",
                "Timeout in seconds (optional, no default timeout)",
            ),
        ],
    }
}

pub(super) fn edit() -> crate::ToolWording<'static> {
    crate::ToolWording {
        description: Some(
            "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead of emitting overlapping edits. Do not include large unchanged regions just to connect distant changes.",
        ),
        parameters: &[
            ("/properties/path", "Path to the file to edit (relative or absolute)"),
            (
                "/properties/edits",
                "One or more targeted replacements. Each edit is matched against the original file, not incrementally. Do not include overlapping or nested edits. If two changes touch the same block or nearby lines, merge them into one edit instead.",
            ),
            (
                "/properties/edits/items/properties/oldText",
                "Exact text for one targeted replacement. It must be unique in the original file and must not overlap with any other edits[].oldText in the same call.",
            ),
            (
                "/properties/edits/items/properties/newText",
                "Replacement text for this targeted edit.",
            ),
        ],
    }
}

pub(super) fn write() -> crate::ToolWording<'static> {
    crate::ToolWording {
        description: Some(
            "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.",
        ),
        parameters: &[
            ("/properties/path", "Path to the file to write (relative or absolute)"),
            ("/properties/content", "Content to write to the file"),
        ],
    }
}

pub(super) const PREAMBLE: &str = "You are a coding assistant running inside pi, a coding agent harness. Help users inspect files, run commands, and modify code.";

fn contribution(tool: &str) -> Option<(&'static str, &'static [&'static str])> {
    match tool {
        "read" => Some((
            "Read file contents",
            &["Use read to examine files instead of cat or sed."],
        )),
        "bash" => Some((
            "Execute bash commands (ls, grep, find, etc.)",
            &["You can inspect PI_* environment variables for current model and session details."],
        )),
        "edit" => Some((
            "Make precise file edits with exact text replacement, including multiple disjoint edits in one call",
            &[
                "Use edit for targeted changes. Batch changes to one file in a single call.",
                "Each edits[].oldText must exactly and uniquely match the original file. Keep matches short and non-overlapping; merge nearby changes without including large unchanged regions.",
            ],
        )),
        "write" => Some((
            "Create or overwrite files",
            &["Use write only for new files or complete rewrites."],
        )),
        _ => None,
    }
}

fn tool_sections(tools: &[&str]) -> [String; 2] {
    let mut snippets = Vec::new();
    let mut rules = Vec::new();
    if tools.contains(&"bash") && !tools.iter().any(|name| matches!(*name, "grep" | "find" | "ls")) {
        rules.push("Use bash for file operations like ls, rg, find");
    }
    for name in tools {
        if let Some((snippet, guidelines)) = contribution(name) {
            snippets.push(format!("- {name}: {snippet}"));
            for &rule in guidelines {
                if !rules.contains(&rule) {
                    rules.push(rule);
                }
            }
        }
    }
    if snippets.is_empty() {
        snippets.push("(none)".to_owned());
    }
    rules.extend([
        "Be concise in your responses",
        "Show file paths clearly when working with files",
    ]);
    [
        format!(
            "<tools>\n{}\n\nAdditional tools may be available.\n</tools>",
            snippets.join("\n")
        ),
        format!("<rules>\n- {}\n</rules>", rules.join("\n- ")),
    ]
}

fn documentation(paths: OpeningDocs<'_>) -> String {
    format!(
        "<docs>\nPi documentation (read only when the user asks about the harness itself, its SDK, extensions, themes, skills, or TUI):
- Main documentation: {}
- Additional docs: {}
- Examples: {} (extensions, custom tools, SDK)
- When reading pi docs or examples, resolve docs/... under Additional docs and examples/... under Examples, not the current working directory
- When asked about: extensions (docs/extensions.md, examples/extensions/), themes (docs/themes.md), skills (docs/skills.md), prompt templates (docs/prompt-templates.md), TUI components (docs/tui.md), keybindings (docs/keybindings.md), SDK integrations (docs/sdk.md), custom providers (docs/custom-provider.md), adding models (docs/models.md), packages (docs/packages.md), environment variables (docs/environment-variables.md), MCP servers (docs/mcp.md), codemode scripts and non-LLM models such as classifiers and image models (docs/codemode.md)
- Before implementing harness changes, read the relevant docs and examples in full, following related cross-references.\n</docs>",
        paths.readme.display(), paths.docs.display(), paths.examples.display()
    )
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn skill_section(skills: &[ListedSkill], tools: &[&str]) -> Option<String> {
    let hint = if tools.contains(&"read") {
        "Use the read tool to load a skill's file when the task matches its description."
    } else if tools.contains(&"bash") {
        "Use bash to load a skill's file when the task matches its description."
    } else {
        return None;
    };
    let mut body = format!(
        "<skills>\nThe following skills provide specialized instructions for specific tasks.\n{hint}\nResolve relative paths against the skill's directory (parent of SKILL.md). Use absolute paths in tool calls.\n\n<available_skills>"
    );
    for skill in skills {
        body.push_str(&format!(
            "\n  <skill>\n    <name>{}</name>\n    <description>{}</description>\n    <location>{}</location>\n  </skill>",
            xml(&skill.name), xml(&skill.description), xml(&skill.path.to_string_lossy())
        ));
    }
    body.push_str("\n</available_skills>\n</skills>");
    Some(body)
}

fn model_section(model: OpeningModel<'_>) -> String {
    let details = if model.id == model.name {
        format!("provider: {}", model.provider)
    } else {
        format!("id: {}, provider: {}", model.id, model.provider)
    };
    format!(
        "<model>\nYou are powered by the model {} ({details}).\n</model>",
        model.name
    )
}

fn prompt_file(text: &str) -> Option<&str> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    (!body.is_empty()).then_some(body)
}

pub(super) fn system_prompt(
    opening: &Opening<'_>,
    instructions: &[DiscoveredInstruction],
    skills: &[ListedSkill],
    replacement: Option<&str>,
    append: Option<&str>,
) -> String {
    let facts = opening.facts;
    let mut sections = Vec::new();
    if let Some(text) = replacement.and_then(prompt_file) {
        sections.push(text.to_owned());
    } else {
        sections.push(PREAMBLE.to_owned());
        sections.extend(tool_sections(facts.tools));
        if let Some(paths) = facts.docs {
            sections.push(documentation(paths));
        }
    }
    if let Some(text) = append.and_then(prompt_file) {
        sections.push(format!("<addendum>\n{text}\n</addendum>"));
    }
    if !instructions.is_empty() {
        let mut context = String::from("<project_context>\nProject-specific instructions and guidelines:");
        for file in instructions {
            context.push_str(&format!(
                "\n\n<project_instructions path=\"{}\">\n{}\n</project_instructions>",
                file.path().display(),
                file.content()
            ));
        }
        context.push_str("\n</project_context>");
        sections.push(context);
    }
    if !skills.is_empty()
        && let Some(section) = skill_section(skills, facts.tools)
    {
        sections.push(section);
    }
    if let Some(model) = facts.model {
        sections.push(model_section(model));
    }
    let cwd = facts.cwd.to_string_lossy().replace('\\', "/");
    sections.push(format!("<cwd>\n{cwd}\n</cwd>"));
    sections.join("\n\n")
}

pub(super) const SUMMARY: trogonai_harness_agent::runtime_config::SummaryPrompt =
    trogonai_harness_agent::runtime_config::SummaryPrompt {
        split: None,
        system: "You are a context summarization assistant. Your task is to read a conversation between a user and an AI assistant, then produce a structured summary following the exact format specified.

Do NOT continue the conversation. Do NOT respond to any questions in the conversation. ONLY output the structured summary.",
        framing: trogonai_harness_agent::runtime_config::SummaryFraming::Conversation,
        task: r#"The messages above are a conversation to summarize. Create a structured context checkpoint summary that another LLM will use to continue the work.

Use this EXACT format:

## Goal
[What is the user trying to accomplish? Can be multiple items if the session covers different tasks.]

## Constraints & Preferences
- [Any constraints, preferences, or requirements mentioned by user]
- [Or "(none)" if none were mentioned]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Current work]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [Ordered list of what should happen next]

## Critical Context
- [Any data, examples, or references needed to continue]
- [Or "(none)" if not applicable]

Keep each section concise. Preserve exact file paths, function names, and error messages."#,
    };

pub(super) const ACTIVE_SUMMARY: trogonai_harness_agent::runtime_config::SummaryPrompt =
    trogonai_harness_agent::runtime_config::SummaryPrompt {
        split: Some(trogonai_harness_agent::runtime_config::SplitSummary {
            transcript: trogonai_harness_agent::runtime_config::SummaryTranscript::NamedArguments,
            prefix: "The conversation history before this point was compacted into the following summary:\n\n<summary>\nNo prior history.\n\n---\n\n**Turn Context (split turn):**\n\n",
            suffix: "\n</summary>",
        }),
        framing: trogonai_harness_agent::runtime_config::SummaryFraming::Headings,
        task: "The messages above are earlier context from an ongoing conversation. Later messages are stored separately and do not need to be reconstructed.

Create a concise checkpoint of the user's request and the progress shown above. This checkpoint will be placed before the later messages so the conversation can continue with the necessary context.

## Original Request
[What did the user ask for?]

## Progress So Far
- [Key decisions and work completed in these messages]

## Context Needed to Continue
- [Information from these messages needed to understand the later work]

Only summarize information explicitly present above. Do not infer or recreate later messages.",
        ..SUMMARY
    };
