//! `trogonai-agent lsp`: which language servers a workspace configures, and the
//! person's decision about each.
//!
//! A project's `.trogonai-agent.json` may name language servers, but each is a
//! command the runtime would start, so none runs until the person approves it
//! here, in their own settings. Approving records the fingerprint of the
//! command as it is written now; a repository that later changes it is asked
//! about again.

use trogonai_harness_commands::{TopLevelKind, render_top_level_command_help};

use super::parse::{Config, LanguageServerTrustRequest, RunDeps, RunResult};
use super::run::{write_stderr, write_stdout};
use super::support::write_top_level_usage;

/// Runs `trogonai-agent lsp REST...` for the workspace the process runs in.
pub(crate) fn run_top_level_lsp<T>(rest: &[String], cfg: &Config<'_, T>, deps: &RunDeps) -> RunResult {
    let usage = || {
        let _ = write_top_level_usage(&deps.write_stderr, cfg.command_catalog, TopLevelKind::Lsp);
        RunResult::HandledFailure
    };
    let request = match rest {
        [] => {
            if let Some(help) = render_top_level_command_help(cfg.command_catalog, TopLevelKind::Lsp) {
                let _ = write_stdout(deps, &help);
            }
            return RunResult::HandledSuccess;
        }
        [verb] if verb == "list" => LanguageServerTrustRequest::List,
        [verb, name] => match verb.as_str() {
            "approve" => LanguageServerTrustRequest::Approve(name.clone()),
            "reject" => LanguageServerTrustRequest::Reject(name.clone()),
            "forget" => LanguageServerTrustRequest::Forget(name.clone()),
            _ => return usage(),
        },
        _ => return usage(),
    };
    let answer = std::env::current_dir()
        .map_err(|error| error.to_string())
        .and_then(|workspace_root| (cfg.language_server_trust)(&workspace_root, request));
    match answer {
        Ok(text) => {
            let _ = write_stdout(deps, &text);
            RunResult::HandledSuccess
        }
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent lsp: {error}\n"));
            RunResult::HandledFailure
        }
    }
}

#[cfg(test)]
mod tests;
