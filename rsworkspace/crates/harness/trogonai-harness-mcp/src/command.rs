//! The `/mcp` command itself.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::Profile;

use crate::auth::IssuerMismatch;
use crate::command_provider::{
    ADD_USAGE, AddIntent, AddIntentError, AuthenticationStart, Display, Outcome, Provider, ProviderError, Request,
    parse_add_request,
};
use crate::config_file::profile_config_failure_name;
use crate::config_store::{
    add_profile_server_at_path, load_profile_document_from_path, remove_profile_server_from_path,
};
use crate::contract::{ProfileConfigDiagnostic, ProfileConfigError, ProfileConfigInspector, ProfileConfigWarning};

mod constants;
use constants::ISSUER_ECHO_LIMIT;

/// Answers `/mcp` against a profile on disk.
pub struct McpCommands {
    files: Arc<dyn FileSystem>,
    profile: Option<Profile>,
}

impl std::fmt::Debug for McpCommands {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpCommands").finish_non_exhaustive()
    }
}

impl McpCommands {
    /// Answers against the profile reachable through `files`.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>) -> Self {
        Self { files, profile: None }
    }

    /// Supplies storage selection independently from the request's actual home.
    #[must_use]
    pub fn with_profile(mut self, profile: Profile) -> Self {
        self.profile = Some(profile);
        self
    }

    fn selected_profile(&self, home: Option<&str>) -> Option<Profile> {
        self.profile.clone().or_else(|| home.map(Profile::in_home))
    }
}

#[async_trait(?Send)]
impl Provider for McpCommands {
    async fn handle(&self, rest: &str, request: &Request<'_>) -> Result<Outcome, ProviderError> {
        let trimmed = rest.trim_matches([' ', '\t']);
        if trimmed.is_empty() {
            let summary = match request.catalog.summarize_servers()? {
                Some(summary) => summary,
                None => request.catalog.list_servers_and_tools()?,
            };
            let summary = append_selected_profile_warning(
                self.files.as_ref(),
                self.selected_profile(request.home).as_ref(),
                summary,
            )
            .await;
            return Ok(Outcome::shown(Display::Block(summary)));
        }
        if trimmed == "list" {
            let listing = request.catalog.list_servers_and_tools()?;
            let listing = append_selected_profile_warning(
                self.files.as_ref(),
                self.selected_profile(request.home).as_ref(),
                listing,
            )
            .await;
            return Ok(Outcome::shown(Display::Block(listing)));
        }
        if let Some(rest) = trimmed.strip_prefix("resource ") {
            return Ok(handle_resource_command(rest.trim_start_matches([' ', '\t']), request));
        }
        if let Some(rest) = trimmed.strip_prefix("prompt ") {
            return Ok(handle_prompt_command(rest.trim_start_matches([' ', '\t']), request));
        }

        let Some(profile) = self.selected_profile(request.home) else {
            return Ok(line("HOME is not available."));
        };
        let config_path = profile.mcp_config();

        if trimmed == "path" {
            return Ok(line(config_path.display().to_string()));
        }
        if trimmed == "reload" {
            let mut line = "Evaluating trusted profile MCP configuration.".to_owned();
            if let Ok(document) = load_profile_document_from_path(self.files.as_ref(), &config_path).await
                && let Some(warning) = document.diagnostic
            {
                line = format!("{}\n{line}", render_profile_warning(warning));
            }
            return Ok(Outcome {
                display: Display::Line(line),
                reload: true,
                report_reload: true,
                authenticate_added: None,
            });
        }
        if let Some(rest) = trimmed.strip_prefix("auth ") {
            return Ok(handle_auth_command(rest, request).await);
        }
        if let Some(rest) = trimmed.strip_prefix("logout ") {
            return Ok(handle_logout_command(rest, request));
        }
        if let Some(rest) = trimmed.strip_prefix("remove ") {
            let name = rest.trim_matches([' ', '\t']);
            if name.is_empty() {
                return Ok(line("usage: /mcp remove <name>"));
            }
            let result = remove_profile_server_from_path(self.files.as_ref(), &config_path, name).await;
            let Ok(result) = result else {
                return Ok(line("Failed to remove MCP server config."));
            };
            if result.removed {
                if let Some(warning) = result.warning {
                    return Ok(reloading(format!(
                        "{}\nRemoved MCP server '{name}'.",
                        render_profile_warning(warning)
                    )));
                }
                return Ok(reloading(format!("Removed MCP server '{name}'.")));
            }
            return Ok(line(format!("MCP server '{name}' not found.")));
        }
        if let Some(rest) = trimmed.strip_prefix("add ") {
            let tokens: Vec<&str> = rest.split([' ', '\t']).filter(|token| !token.is_empty()).collect();
            let add = match parse_add_request(&tokens) {
                Ok(intent) => intent,
                Err(AddIntentError::Usage) => return Ok(line(ADD_USAGE)),
                Err(_) => return Ok(line("Failed to save MCP server config.")),
            };
            let authenticate_added = match &add.intent {
                AddIntent::Http { name, url } if add.login_after => Some(crate::command_provider::AddedHttpServer {
                    name: name.clone(),
                    url: url.clone(),
                }),
                _ => None,
            };
            let intent = add.intent;
            let name = match &intent {
                AddIntent::Local { name, .. } | AddIntent::Http { name, .. } => name.clone(),
                AddIntent::Slack { .. } => "slack".to_owned(),
            };
            let is_slack = matches!(&intent, AddIntent::Slack { .. });
            let warning = match add_profile_server_at_path(self.files.as_ref(), &config_path, intent).await {
                Ok(warning) => warning,
                Err(_) => return Ok(line("Failed to save MCP server config.")),
            };
            let mut outcome = reloading(if let Some(warning) = warning {
                format!("{}\nSaved MCP server '{name}'.", render_profile_warning(warning))
            } else {
                format!("Saved MCP server '{name}'.")
            });
            if is_slack {
                outcome.display = Display::Line(format!(
                    "{} Run `/mcp auth slack --open` to authenticate the Slack app.",
                    outcome.display.text()
                ));
            }
            outcome.authenticate_added = authenticate_added;
            return Ok(outcome);
        }

        Ok(line(
            "usage: /mcp [list|resource|prompt|add|remove|path|reload|auth|logout]",
        ))
    }
}

#[async_trait]
impl ProfileConfigInspector for McpCommands {
    async fn inspect(&self, home: Option<&str>) -> ProfileConfigDiagnostic {
        let Some(profile) = self.selected_profile(home) else {
            return ProfileConfigDiagnostic::Clear;
        };
        let path = profile.mcp_config();
        match load_profile_document_from_path(self.files.as_ref(), &path).await {
            Ok(document) => {
                if let Some(warning) = document.diagnostic {
                    ProfileConfigDiagnostic::Warning(warning)
                } else {
                    ProfileConfigDiagnostic::Clear
                }
            }
            Err(crate::config_store::StoreError::Config(error)) => {
                ProfileConfigDiagnostic::Failed(ProfileConfigError::new(profile_config_failure_name(error)))
            }
            Err(_) => ProfileConfigDiagnostic::Clear,
        }
    }
}

/// Renders one profile warning the way `/mcp` shows it.
#[must_use]
pub fn render_profile_warning(warning: ProfileConfigWarning) -> String {
    let mut line = format!("MCP config warning: {}", warning.cause.label());
    if let Some(key) = warning.key() {
        let encoded = TerminalSafe::encode(key.as_bytes(), 128).into_string();
        line.push_str(&format!(" key={encoded}"));
    }
    line.push_str(&format!(" additional_matches={}", warning.additional_matches));
    append_profile_entry_warnings(&mut line, &warning);
    line
}

/// Appends bounded, terminal-safe skipped-entry reasons to a warning line.
pub fn append_profile_entry_warnings(line: &mut String, warning: &ProfileConfigWarning) {
    for entry in warning.entries() {
        let name = serde_json::to_string(entry.name()).expect("a server name is JSON text");
        line.push_str(&format!("; skipped {name}: {}", entry.reason()));
    }
    if warning.omitted_entries() > 0 {
        line.push_str(&format!("; additional skipped entries={}", warning.omitted_entries()));
    }
}

async fn append_selected_profile_warning(
    files: &dyn FileSystem,
    profile: Option<&Profile>,
    mut body: String,
) -> String {
    let Some(profile) = profile else {
        return body;
    };
    let path = profile.mcp_config();
    let Ok(document) = load_profile_document_from_path(files, &path).await else {
        return body;
    };
    let Some(warning) = document.diagnostic else {
        return body;
    };
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    body.push_str(&render_profile_warning(warning));
    body.push('\n');
    body
}

async fn handle_auth_command(rest: &str, request: &Request<'_>) -> Outcome {
    const USAGE: &str = "usage: /mcp auth <name> [--open]";

    let mut tokens = rest.split([' ', '\t']).filter(|token| !token.is_empty());
    let Some(name) = tokens.next() else {
        return line(USAGE);
    };
    let confirmation = tokens.next();
    if tokens.next().is_some() || confirmation.is_some_and(|token| token != "--open") {
        return line(USAGE);
    }
    let Some(authentication) = request.authentication else {
        return line("Interactive MCP authentication is unavailable here.");
    };
    match authentication.validate_authentication_server(name) {
        Ok(()) => {}
        Err(ProviderError::Unsupported) => {
            return line("Interactive MCP authentication is unavailable here.");
        }
        Err(error) => {
            return line(format!("MCP authentication for '{name}' failed: {error}."));
        }
    }
    if confirmation.is_none() {
        return line(format!("Run /mcp auth {name} --open to confirm opening your browser."));
    }
    match authentication.authenticate_server(name).await {
        Ok(AuthenticationStart::Started) => line(format!(
            "Waiting for MCP authentication for '{name}'. You can continue working while the \
             browser flow completes."
        )),
        Ok(AuthenticationStart::Busy) => line(format!(
            "MCP authentication for '{name}' is already in progress or MCP configuration is \
             reloading."
        )),
        Err(ProviderError::Unsupported) => line("Interactive MCP authentication is unavailable here."),
        Err(error) => line(format!("MCP authentication for '{name}' failed: {error}.")),
    }
}

fn handle_logout_command(rest: &str, request: &Request<'_>) -> Outcome {
    let name = rest.trim_matches([' ', '\t']);
    if name.is_empty() || name.contains([' ', '\t']) {
        return line("usage: /mcp logout <name>");
    }
    let Some(authentication) = request.authentication else {
        return line("MCP logout is unavailable here.");
    };
    let result = match authentication.logout_server(name) {
        Ok(result) => result,
        Err(ProviderError::Unsupported) => return line("MCP logout is unavailable here."),
        Err(error) => return line(format!("MCP logout for '{name}' failed: {error}.")),
    };
    if !result.removed {
        return line(format!("No stored MCP credentials found for '{name}'."));
    }
    if result.revocation_failed {
        return reloading(format!(
            "Logged out of MCP server '{name}' locally; remote revocation failed."
        ));
    }
    reloading(format!("Logged out of MCP server '{name}'."))
}

fn handle_resource_command(rest: &str, request: &Request<'_>) -> Outcome {
    const USAGE: &str = "usage: /mcp resource [list|templates|read|complete] ...";
    const LIST_USAGE: &str = "usage: /mcp resource list <server> or /mcp resource templates <server>";
    const COMPLETE_USAGE: &str = "usage: /mcp resource complete <server> <uri-template> <variable> [value]";

    let mut input = rest;
    let Some(action) = take_token(&mut input) else {
        return line(USAGE);
    };
    let features = request.features;
    match action {
        "list" | "templates" => {
            let Some(server) = take_token(&mut input) else {
                return line(LIST_USAGE);
            };
            if take_token(&mut input).is_some() {
                return line(LIST_USAGE);
            }
            let Some(features) = features else {
                return line("MCP resources are unavailable here.");
            };
            delegated(
                features.list_resources(server, action == "templates"),
                "MCP resources are unavailable here.",
                "MCP resource listing failed",
            )
        }
        "read" => {
            let Some(server) = take_token(&mut input) else {
                return line("usage: /mcp resource read <server> <uri>");
            };
            let uri = input.trim_matches([' ', '\t']);
            if uri.is_empty() {
                return line("usage: /mcp resource read <server> <uri>");
            }
            let Some(features) = features else {
                return line("MCP resource reads are unavailable here.");
            };
            delegated(
                features.read_resource(server, uri),
                "MCP resource reads are unavailable here.",
                "MCP resource read failed",
            )
        }
        "complete" => {
            let (Some(server), Some(uri_template), Some(variable)) =
                (take_token(&mut input), take_token(&mut input), take_token(&mut input))
            else {
                return line(COMPLETE_USAGE);
            };
            let value = input.trim_matches([' ', '\t']);
            let Some(features) = features else {
                return line("MCP resource completion is unavailable here.");
            };
            delegated(
                features.complete_resource(server, uri_template, variable, value),
                "MCP resource completion is unavailable here.",
                "MCP resource completion failed",
            )
        }
        _ => line(USAGE),
    }
}

fn handle_prompt_command(rest: &str, request: &Request<'_>) -> Outcome {
    const USAGE: &str = "usage: /mcp prompt [list|get|complete] ...";
    const GET_USAGE: &str = "usage: /mcp prompt get <server> <name> [arguments-json]";
    const COMPLETE_USAGE: &str = "usage: /mcp prompt complete <server> <name> <argument> [value]";

    let mut input = rest;
    let Some(action) = take_token(&mut input) else {
        return line(USAGE);
    };
    let features = request.features;
    match action {
        "list" => {
            let Some(server) = take_token(&mut input) else {
                return line("usage: /mcp prompt list <server>");
            };
            if take_token(&mut input).is_some() {
                return line("usage: /mcp prompt list <server>");
            }
            let Some(features) = features else {
                return line("MCP prompts are unavailable here.");
            };
            delegated(
                features.list_prompts(server),
                "MCP prompts are unavailable here.",
                "MCP prompt listing failed",
            )
        }
        "get" => {
            let (Some(server), Some(prompt)) = (take_token(&mut input), take_token(&mut input)) else {
                return line(GET_USAGE);
            };
            let arguments = match input.trim_matches([' ', '\t']) {
                "" => "{}",
                arguments => arguments,
            };
            let Some(features) = features else {
                return line("MCP prompt invocation is unavailable here.");
            };
            delegated(
                features.get_prompt(server, prompt, arguments),
                "MCP prompt invocation is unavailable here.",
                "MCP prompt invocation failed",
            )
        }
        "complete" => {
            let (Some(server), Some(prompt), Some(argument)) =
                (take_token(&mut input), take_token(&mut input), take_token(&mut input))
            else {
                return line(COMPLETE_USAGE);
            };
            let value = input.trim_matches([' ', '\t']);
            let Some(features) = features else {
                return line("MCP prompt completion is unavailable here.");
            };
            delegated(
                features.complete_prompt(server, prompt, argument, value),
                "MCP prompt completion is unavailable here.",
                "MCP prompt completion failed",
            )
        }
        _ => line(USAGE),
    }
}

/// Shows what a delegated call produced, or says why it produced nothing.
fn delegated(result: Result<String, ProviderError>, unavailable: &str, failure_prefix: &str) -> Outcome {
    match result {
        Ok(text) => Outcome::shown(Display::Block(text)),
        Err(ProviderError::Unsupported) => line(unavailable),
        Err(error) => line(format!("{failure_prefix}: {error}.")),
    }
}

/// Takes the next whitespace-delimited token, advancing past it.
fn take_token<'input>(input: &mut &'input str) -> Option<&'input str> {
    *input = input.trim_start_matches([' ', '\t']);
    if input.is_empty() {
        return None;
    }
    let end = input.find([' ', '\t']).unwrap_or(input.len());
    let (token, rest) = input.split_at(end);
    *input = rest;
    Some(token)
}

/// One line, changing nothing.
///
/// `format!` splices without that cost, so both arrive here.
fn line(text: impl Into<String>) -> Outcome {
    Outcome::shown(Display::Line(text.into()))
}

/// One line, after which the session should reload its configuration.
fn reloading(text: impl Into<String>) -> Outcome {
    Outcome {
        display: Display::Line(text.into()),
        reload: true,
        report_reload: false,
        authenticate_added: None,
    }
}

/// The plain-text message for an issuer mismatch, shared with callers outside
/// this crate that surface the terminal result of a background
/// authentication (see `trogonai_harness_core::app`).
pub fn issuer_mismatch_message(server_name: &str, mismatch: &IssuerMismatch) -> String {
    let expected = quoted(&mismatch.expected);
    let returned = quoted(&mismatch.returned);
    format!(
        "MCP authentication for '{server_name}' was rejected: expected issuer {expected} but \
         metadata returned {returned}. Add \"oauth\":{{\"issuer\":{returned}}} to this server's \
         entry in ~/.trogonai-agent/mcp.json and retry."
    )
}

/// An issuer, made safe to print and then quoted the way JSON quotes it.
fn quoted(issuer: &str) -> String {
    let safe = TerminalSafe::encode(issuer.as_bytes(), ISSUER_ECHO_LIMIT);
    serde_json::to_string(safe.as_str()).expect("encoding a string as JSON cannot fail")
}

#[cfg(test)]
mod tests;
