//! The profile's MCP configuration as a file that is read, edited and written.
//!
//! A profile that has never configured a server has no file, and that is not a
//! failure: a missing file reads as no servers, so the first `mcp add` on a new
//! machine works the same as the hundredth on an old one. Every edit is a whole
//! rewrite of the document, because the file is small and a partial rewrite is
//! how a configuration ends up naming a server nobody can reach.

use std::path::Path;

use thiserror::Error;
use trogonai_harness_host::fs::{FileSystem, FsError};

use crate::command_provider::AddIntent;
use crate::config_file::{
    ConfigError, ProfileParseResult, config_from_command_parts, config_from_command_vector, is_valid_server_name,
    parse_profile_document, render_config_json,
};
use crate::contract::{AuthConfig, InvalidServerConfigError, McpTransport, ProfileConfigWarning, ServerConfig};
use crate::server_runtime::roster::AddServerError;

mod constants;
use constants::MAX_CONFIG_BYTES;
pub use constants::{PROFILE_LOCK_DEADLINE_MS, SLACK_ENDPOINT};

/// Why the configured servers could not be read or written.
#[derive(Debug, Error)]
pub enum StoreError {
    /// The document says something the runtime cannot act on.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// A configuration in hand names no target its transport could reach.
    #[error(transparent)]
    Invalid(#[from] InvalidServerConfigError),
    /// The host could not read or write the file.
    #[error(transparent)]
    File(#[from] FsError),
    /// A private replacement was refused or its durability is uncertain.
    #[error(transparent)]
    Durable(#[from] trogonai_harness_host::private_state::DurableError),
    /// The profile cannot be exclusively edited within the contention deadline.
    #[error("cannot exclusively edit MCP profile: {0}; retry after the other editor finishes")]
    Lock(#[from] trogonai_harness_host::private_state::LockError),
    /// A configuration is inconsistent with its source or scope.
    #[error(transparent)]
    Roster(#[from] AddServerError),
    /// The profile document names more than one server map and cannot be edited.
    #[error("the profile document names an ambiguous server key")]
    AmbiguousServerKey,
    /// Invalid entries must be corrected before a rewrite can preserve them.
    #[error("correct the skipped invalid MCP entries before editing this profile")]
    InvalidEntries,
    /// A Slack preset exists with a different OAuth identity or user configuration.
    #[error("a Slack MCP server is already configured; remove or edit it before adding the preset")]
    ExistingServerConflict,
}

/// What removing one server from a profile document did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileRemoveFromPathResult {
    /// Whether a server entry was actually removed.
    pub removed: bool,
    /// Something about the document that should be surfaced separately.
    pub warning: Option<ProfileConfigWarning>,
}

/// Reads the servers configured at `path`.
///
/// A path with no file there configures no servers.
///
/// # Errors
///
/// [`StoreError::File`] when the file exists but cannot be read, and
/// [`StoreError::Config`] when what it holds is not a configuration.
pub async fn load_config_from_path(files: &dyn FileSystem, path: &Path) -> Result<Vec<ServerConfig>, StoreError> {
    Ok(load_profile_document_from_path(files, path).await?.configs)
}

/// Reads a profile document, including warnings and mutation policy.
///
/// A path with no file there is an empty document rather than a failure.
///
/// # Errors
///
/// [`StoreError::File`] when the file exists but cannot be read, and
/// [`StoreError::Config`] when what it holds is not a configuration.
pub async fn load_profile_document_from_path(
    files: &dyn FileSystem,
    path: &Path,
) -> Result<ProfileParseResult, StoreError> {
    let bytes = match files.read_prefix(path, MAX_CONFIG_BYTES).await {
        Ok(bytes) => bytes,
        Err(FsError::NotFound(_)) => return Ok(ProfileParseResult::default()),
        Err(error) => return Err(error.into()),
    };
    let text = String::from_utf8(bytes).map_err(|_| ConfigError::InvalidJson)?;
    Ok(parse_profile_document(&text)?)
}

/// Writes `configs` to `path`, creating the directory it lives in.
///
/// # Errors
///
/// [`StoreError::Invalid`] when a configuration names no target, and
/// [`StoreError::File`] when the document cannot be written.
pub async fn save_configs_to_path(
    files: &dyn FileSystem,
    path: &Path,
    configs: &[ServerConfig],
) -> Result<(), StoreError> {
    let _lock = files
        .lock_private_file_mutation(path, std::time::Duration::from_millis(PROFILE_LOCK_DEADLINE_MS))
        .await?;
    publish_configs_to_path(files, path, configs).await
}

async fn publish_configs_to_path(
    files: &dyn FileSystem,
    path: &Path,
    configs: &[ServerConfig],
) -> Result<(), StoreError> {
    let document = render_config_json(configs)?;
    if let Some(parent) = path.parent() {
        drop(files.create_dir_all(parent).await);
    }
    files.replace_private_file(path, document.as_bytes()).await?;
    Ok(())
}

/// Configures a stdio server called `name` that runs `command`, replacing any
/// server already configured under that name.
///
/// # Errors
///
/// [`ConfigError::MissingCommand`] when there is no program to run, and
/// [`ConfigError::InvalidServerName`] when the name is not one a server may be
/// configured under. Both are checked before the file is opened, so a rejected
/// edit leaves the profile exactly as it was.
pub async fn add_or_replace_local_server(
    files: &dyn FileSystem,
    path: &Path,
    name: &str,
    command: &[String],
) -> Result<(), StoreError> {
    if command.is_empty() {
        return Err(ConfigError::MissingCommand.into());
    }
    if !is_valid_server_name(name) {
        return Err(ConfigError::InvalidServerName.into());
    }

    let next = config_from_command_vector(name, command)?;
    add_or_replace_server_at_path(files, path, next).await.map(|_| ())
}

/// Removes the server called `name`, reporting whether there was one.
///
/// # Errors
///
/// Whatever reading the existing document or writing the new one reports.
pub async fn remove_server_from_path(files: &dyn FileSystem, path: &Path, name: &str) -> Result<bool, StoreError> {
    Ok(remove_profile_server_from_path(files, path, name).await?.removed)
}

/// Adds or replaces one server in a profile document.
///
/// # Errors
///
/// [`StoreError::AmbiguousServerKey`] when the document cannot be edited safely,
/// and whatever reading or writing the file reports otherwise.
pub async fn add_or_replace_server_at_path(
    files: &dyn FileSystem,
    path: &Path,
    next: ServerConfig,
) -> Result<Option<ProfileConfigWarning>, StoreError> {
    files.validate_private_file_mutation(path).await?;
    let _lock = files
        .lock_private_file_mutation(path, std::time::Duration::from_millis(PROFILE_LOCK_DEADLINE_MS))
        .await?;
    files.validate_private_file_mutation(path).await?;
    let mut document = load_profile_document_from_path(files, path).await?;
    if !document.mutation_allowed {
        if document
            .diagnostic
            .as_ref()
            .is_some_and(|warning| !warning.entries().is_empty())
        {
            return Err(StoreError::InvalidEntries);
        }
        return Err(StoreError::AmbiguousServerKey);
    }
    let warning = document.diagnostic.clone();
    match document.configs.iter_mut().find(|config| config.name == next.name) {
        Some(existing) => *existing = next,
        None => document.configs.push(next),
    }
    publish_configs_to_path(files, path, &document.configs).await?;
    Ok(warning)
}

/// Registers one server from an `/mcp add` intent.
///
/// # Errors
///
/// Whatever validating the intent or writing the profile reports.
pub async fn add_profile_server_at_path(
    files: &dyn FileSystem,
    path: &Path,
    intent: AddIntent,
) -> Result<Option<ProfileConfigWarning>, StoreError> {
    let intent = match intent {
        AddIntent::Slack {
            client_id,
            client_secret_env,
            callback_port,
        } => {
            return add_slack_preset_at_path(files, path, client_id, client_secret_env, callback_port).await;
        }
        other => other,
    };
    let next = match intent {
        AddIntent::Local { name, command, args } => config_from_command_parts(&name, &command, &args)?,
        AddIntent::Http { name, url } => ServerConfig {
            name,
            transport: McpTransport::Http,
            url: Some(url),
            allow_stored_credentials: true,
            ..ServerConfig::default()
        },
        AddIntent::Slack { .. } => unreachable!("Slack preset handled before generic add"),
    };
    add_or_replace_server_at_path(files, path, next).await
}

async fn add_slack_preset_at_path(
    files: &dyn FileSystem,
    path: &Path,
    client_id: String,
    client_secret_env: String,
    callback_port: Option<u16>,
) -> Result<Option<ProfileConfigWarning>, StoreError> {
    if client_id.trim().is_empty()
        || client_id.len() > 1024
        || client_id.chars().any(char::is_control)
        || !crate::config_file::is_valid_env_name(&client_secret_env)
        || callback_port.is_some_and(|port| port == 0)
    {
        return Err(ConfigError::InvalidOAuth.into());
    }
    files.validate_private_file_mutation(path).await?;
    let _lock = files
        .lock_private_file_mutation(path, std::time::Duration::from_millis(PROFILE_LOCK_DEADLINE_MS))
        .await?;
    files.validate_private_file_mutation(path).await?;
    let mut document = load_profile_document_from_path(files, path).await?;
    if !document.mutation_allowed {
        if document
            .diagnostic
            .as_ref()
            .is_some_and(|warning| !warning.entries().is_empty())
        {
            return Err(StoreError::InvalidEntries);
        }
        return Err(StoreError::AmbiguousServerKey);
    }
    let next = slack_server_config(client_id, client_secret_env, callback_port);
    let warning = document.diagnostic.clone();
    match document.configs.iter().find(|config| config.name == "slack") {
        Some(existing) if existing == &next => return Ok(warning),
        Some(_) => return Err(StoreError::ExistingServerConflict),
        None => document.configs.push(next),
    }
    publish_configs_to_path(files, path, &document.configs).await?;
    Ok(warning)
}

fn slack_server_config(client_id: String, client_secret_env: String, callback_port: Option<u16>) -> ServerConfig {
    ServerConfig {
        name: "slack".to_owned(),
        transport: McpTransport::Http,
        url: Some(SLACK_ENDPOINT.to_owned()),
        auth: Some(AuthConfig {
            resource: Some(SLACK_ENDPOINT.to_owned()),
            client_id: Some(client_id),
            client_secret_env: Some(client_secret_env),
            scopes: Vec::new(),
            callback_port,
            ..AuthConfig::default()
        }),
        allow_stored_credentials: true,
        ..ServerConfig::default()
    }
}

/// Removes one server from a profile document.
///
/// # Errors
///
/// [`StoreError::AmbiguousServerKey`] when the document cannot be edited safely,
/// and whatever reading or writing the file reports otherwise.
pub async fn remove_profile_server_from_path(
    files: &dyn FileSystem,
    path: &Path,
    name: &str,
) -> Result<ProfileRemoveFromPathResult, StoreError> {
    files.validate_private_file_mutation(path).await?;
    let _lock = files
        .lock_private_file_mutation(path, std::time::Duration::from_millis(PROFILE_LOCK_DEADLINE_MS))
        .await?;
    files.validate_private_file_mutation(path).await?;
    let mut document = load_profile_document_from_path(files, path).await?;
    if !document.mutation_allowed {
        if document
            .diagnostic
            .as_ref()
            .is_some_and(|warning| !warning.entries().is_empty())
        {
            return Err(StoreError::InvalidEntries);
        }
        return Err(StoreError::AmbiguousServerKey);
    }
    let warning = document.diagnostic.clone();
    let Some(index) = document.configs.iter().position(|config| config.name == name) else {
        return Ok(ProfileRemoveFromPathResult {
            removed: false,
            warning,
        });
    };
    document.configs.remove(index);
    publish_configs_to_path(files, path, &document.configs).await?;
    Ok(ProfileRemoveFromPathResult { removed: true, warning })
}

#[cfg(test)]
mod tests;
