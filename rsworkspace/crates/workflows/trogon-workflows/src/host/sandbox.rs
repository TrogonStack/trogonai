use anyhow::{Context, Result, ensure};
use cap_std::{ambient_authority, fs::Dir};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;
use trogon_std::env::{ReadEnv, SystemEnv};

use crate::constants::MAX_BYTES;

#[derive(Default, Deserialize, Serialize)]
#[serde(try_from = "Vec<String>")]
pub(super) struct FileTools(BTreeSet<String>);

impl TryFrom<Vec<String>> for FileTools {
    type Error = anyhow::Error;

    fn try_from(names: Vec<String>) -> Result<Self> {
        let mut tools = BTreeSet::new();
        for name in names {
            ensure!(
                matches!(
                    name.as_str(),
                    "read_file"
                        | "list_files"
                        | "grep_files"
                        | "glob_files"
                        | "write_file"
                        | "edit_file"
                        | "create_folder"
                        | "delete_file"
                        | "rename_file"
                        | "copy_file"
                ),
                "workflow tools must be sandboxed file tools"
            );
            ensure!(tools.insert(name), "duplicate workflow tool");
        }
        Ok(Self(tools))
    }
}

impl FileTools {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn validate_files(&self, files: &BTreeMap<String, String>) -> Result<()> {
        ensure!(
            files.is_empty() || !self.is_empty(),
            "workspace_files requires file tools"
        );
        let mut remaining = MAX_BYTES;
        for (name, body) in files {
            ensure!(
                name.split('/').all(|part| {
                    !part.is_empty()
                        && !part.starts_with('.')
                        && part.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                }),
                "invalid workflow workspace file path"
            );
            remaining = remaining
                .checked_sub(name.len())
                .and_then(|n| n.checked_sub(body.len()))
                .context("workflow workspace files exceed 1 MiB")?;
        }
        Ok(())
    }

    pub(super) fn configure(&self, cmd: &mut Command, files: &BTreeMap<String, String>) -> Result<Option<TempDir>> {
        if self.is_empty() {
            // Web fetch uses exact domain rules and bypasses wildcard permission matching.
            cmd.arg("--tools=-shell,-web_fetch");
            return Ok(None);
        }
        let dir = private_workspace()?;
        let canonical = dir.path().canonicalize()?;
        let root = Dir::open_ambient_dir(&canonical, ambient_authority())?;
        for (name, body) in files {
            if let Some((parent, _)) = name.rsplit_once('/') {
                root.create_dir_all(parent)?;
            }
            root.open_with(name, cap_std::fs::OpenOptions::new().write(true).create_new(true))?
                .write_all(body.as_bytes())?;
        }
        cmd.arg(format!(
            "--tools=only:{}",
            self.0.iter().map(String::as_str).collect::<Vec<_>>().join(",")
        ));
        for name in &self.0 {
            cmd.arg(format!("--allow={name}"));
        }
        // The harness matches resolved in-workspace paths as relative names (or ".").
        // External paths stay absolute. Deny them last, including borrowed Wasm reads.
        cmd.arg("--deny=*:/**");
        Ok(Some(dir))
    }
}

#[cfg(unix)]
fn private_workspace() -> Result<TempDir> {
    Ok(tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?)
}

#[cfg(not(unix))]
fn private_workspace() -> Result<TempDir> {
    anyhow::bail!("file tools require a POSIX workspace")
}

pub(super) fn separate(workspace: &TempDir, home: &Path) -> Result<()> {
    let root = workspace.path().canonicalize()?;
    let private = home.canonicalize()?;
    ensure!(
        !root.starts_with(&private) && !private.starts_with(&root),
        "workspace and agent home must be separate"
    );
    Ok(())
}

pub(super) fn standalone(cmd: &mut Command, workspace: &TempDir) -> Result<()> {
    let home = PathBuf::from(SystemEnv.var_os("HOME").context("missing home for workflow agent")?).canonicalize()?;
    let profile = SystemEnv
        .var_os("TROGONAI_AGENT_HOME")
        .map_or_else(|| home.join(".trogonai-agent"), PathBuf::from);
    separate(workspace, &home)?;
    let profile = profile
        .canonicalize()
        .context("configure a private agent profile for file tools")?;
    separate(workspace, &profile)?;
    cmd.env_clear()
        .env("HOME", home)
        .env("PATH", SystemEnv.var_os("PATH").context("missing agent search path")?)
        .env("TROGONAI_AGENT_HOME", profile)
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(workspace.path());
    Ok(())
}
