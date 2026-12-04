//! Slash commands the terminal guest can carry out.
//!
//! Model choice, permission mode, session resume, and MCP read the host.
//! Every other command is refused in the transcript, so a typed command
//! cannot look like it succeeded.

use crate::constants::{HELP, REFUSED};
use trogonai_harness_commands::{ParsedCommand, SLASH_REGISTRY, parse};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_core::app::AppRuntimeComposition;

use crate::ResumeRequest;
use crate::Runtime;
use crate::mcp::{self, HostCatalog};

pub(crate) fn reply(runtime: &Runtime, command: &str) -> Result<(), String> {
    let text = match effect(command) {
        Effect::Quit => None,
        Effect::Clear => {
            runtime.rendering.borrow_mut().clear();
            None
        }
        Effect::NewSession | Effect::ResetSession => {
            runtime.install_fresh_session()?;
            Some("started a fresh session".to_owned())
        }
        Effect::ResumeLast => match runtime.apply_resume_request(ResumeRequest::Last) {
            Ok(()) => Some("resumed the last session".to_owned()),
            Err(error) => Some(error),
        },
        Effect::ShowModel => Some(format!("model: {}", runtime.turns.model())),
        Effect::SelectModel(query) => Some(select_model(runtime, &query)?),
        Effect::ShowModels => Some(list_models(runtime)),
        Effect::ShowPermission => Some(format!("permissions: {}", permission_label(runtime.turns.permission()))),
        Effect::SetPermission(mode) => {
            runtime.persist_accepted_permission_mode(mode)?;
            runtime.turns.set_permission(mode);
            Some(format!("permissions: {}", permission_label(mode)))
        }
        Effect::Mcp(rest) => Some(mcp_text(&rest)?),
        Effect::Image(path) => match attach_image(runtime, &path) {
            Ok(()) => None,
            Err(error) => Some(format!("image: {error}")),
        },
        Effect::Usage => {
            runtime.open_host_usage();
            None
        }
        Effect::Help => Some(HELP.to_owned()),
        Effect::Refused => Some(REFUSED.to_owned()),
    };
    if let Some(text) = text {
        runtime.write_transcript_block(&text)?;
    }
    Ok(())
}

fn attach_image(runtime: &Runtime, path: &str) -> Result<(), String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("usage: /image <path>".to_owned());
    }
    let mut ids = runtime.image_id.get();
    let id = ids.allocate().ok_or_else(|| "image ids are exhausted".to_owned())?;
    let mut attachment = trogonai_harness_types::ImageAttachment {
        id,
        path: path.to_owned(),
        media_type: String::new(),
        snapshot_path: None,
        snapshot_sha256: None,
    };
    wit_bindgen::rt::async_support::block_on(crate::images::capture(&runtime.workspace_root, &mut attachment))?;
    if attachment.snapshot_path.is_none() {
        return Err("the image could not be captured".to_owned());
    }
    runtime.image_id.set(ids);
    *runtime.command_attachment.borrow_mut() = trogonai_harness_core::app::CommandAttachment {
        composer_text: trogonai_harness_images::image_placeholder(id),
        images: vec![attachment],
    };
    Ok(())
}

fn select_model(runtime: &Runtime, query: &str) -> Result<String, String> {
    let Some(model) = runtime.turns.catalog_model(query.trim()) else {
        return Ok(format!("that model is not offered: {query}"));
    };
    runtime.persist_accepted_model(&model)?;
    runtime.turns.set_model(model.clone());
    let _ = wit_bindgen::rt::async_support::block_on(crate::bindings::trogonstack::trogonai::terminal_host::set_title(
        model.to_string(),
    ));
    Ok(format!("model: {model}"))
}

fn list_models(runtime: &Runtime) -> String {
    let models = runtime.turns.completions("", 32);
    if models.is_empty() {
        return "no models offered".to_owned();
    }
    let mut text = String::from("models:");
    for model in models {
        text.push('\n');
        text.push_str(model.as_str());
    }
    text
}

fn mcp_text(rest: &str) -> Result<String, String> {
    let outcome = match wit_bindgen::rt::async_support::block_on(HostCatalog::load()) {
        Ok(catalog) => mcp::answer(rest, &trogonai_harness_mcp::command_provider::Request::new(&catalog)),
        Err(error) => Err(error),
    };
    match outcome {
        Ok(outcome) => Ok(trogonai_harness_core::command_effects::compose_mcp_outcome(outcome)
            .display
            .text()
            .to_owned()),
        Err(error) => {
            let notice = trogonai_harness_core::command_effects::mcp_failure_notice(&error);
            Ok(format!("{}: {}", notice.topic, notice.body))
        }
    }
}

fn permission_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "ask",
        PermissionMode::Auto => "auto",
        PermissionMode::Yolo => "full-access",
    }
}

enum Effect {
    Quit,
    Clear,
    NewSession,
    ResetSession,
    ResumeLast,
    ShowModel,
    SelectModel(String),
    ShowModels,
    ShowPermission,
    SetPermission(PermissionMode),
    Mcp(String),
    Image(String),
    Usage,
    Help,
    Refused,
}

fn effect(command: &str) -> Effect {
    match parse(SLASH_REGISTRY, command) {
        ParsedCommand::Quit => Effect::Quit,
        ParsedCommand::ClearScreen => Effect::Clear,
        ParsedCommand::NewSession => Effect::NewSession,
        ParsedCommand::ResetSession => Effect::ResetSession,
        ParsedCommand::ResumeSession => Effect::ResumeLast,
        ParsedCommand::Model(query) if query.trim().is_empty() => Effect::ShowModel,
        ParsedCommand::Model(query) => Effect::SelectModel(query.to_owned()),
        ParsedCommand::Models => Effect::ShowModels,
        ParsedCommand::Permissions(rest) => permission_effect(rest),
        ParsedCommand::Mcp(rest) => Effect::Mcp(rest.to_owned()),
        ParsedCommand::Image(path) => Effect::Image(path.to_owned()),
        ParsedCommand::Help => Effect::Help,
        ParsedCommand::Usage => Effect::Usage,
        ParsedCommand::Queue(_)
        | ParsedCommand::RenameSession(_)
        | ParsedCommand::ForkSession
        | ParsedCommand::Login
        | ParsedCommand::Logout
        | ParsedCommand::Setup
        | ParsedCommand::Status
        | ParsedCommand::Images(_)
        | ParsedCommand::Allowlist(_)
        | ParsedCommand::Stats
        | ParsedCommand::Undo
        | ParsedCommand::Skills(_)
        | ParsedCommand::Copy
        | ParsedCommand::Feedback
        | ParsedCommand::Trace
        | ParsedCommand::Compact
        | ParsedCommand::Settings(_)
        | ParsedCommand::Alias(_)
        | ParsedCommand::Credits
        | ParsedCommand::Paste
        | ParsedCommand::Fast
        | ParsedCommand::Effort(_)
        | ParsedCommand::Appearance(_)
        | ParsedCommand::Sandbox(_)
        | ParsedCommand::Statusline(_)
        | ParsedCommand::Notifications(_)
        | ParsedCommand::Shell(_)
        | ParsedCommand::Workspace(_)
        | ParsedCommand::Version
        | ParsedCommand::Unknown => Effect::Refused,
    }
}

fn permission_effect(rest: &str) -> Effect {
    match rest.trim() {
        "" => Effect::ShowPermission,
        "ask" => Effect::SetPermission(PermissionMode::Ask),
        "auto" => Effect::SetPermission(PermissionMode::Auto),
        "full-access" => Effect::SetPermission(PermissionMode::Yolo),
        _ => Effect::Refused,
    }
}

#[cfg(test)]
mod tests;
