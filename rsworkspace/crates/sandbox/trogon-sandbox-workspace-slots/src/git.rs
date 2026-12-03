use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use fs2::FileExt;
#[cfg(target_os = "macos")]
use trogon_sandbox_workspace_index::{MAX_INDEX_PREPARATION_BYTES, witness_checkout, witness_clone};
use trogon_std::env::{EnumerateEnv, SystemEnv};

use crate::{
    BranchName, Commit, RepositoryRemote, Revision, SHARED_OBJECTS_MOUNT_PATH, SlotError,
    directory::{PrivateDirectory, create_private, open_lock},
    slot_state::CheckoutMode,
    tree_copy,
};

pub(crate) struct Materialized {
    pub(crate) commit: Commit,
    pub(crate) shared_objects: Option<PathBuf>,
    pub(crate) index_witness: Option<trogon_sandbox_workspace_index::IndexWitness>,
}

pub(crate) fn materialize(
    templates: &Path,
    remote: &RepositoryRemote,
    revision: &Revision,
    branch: &BranchName,
    destination: &Path,
    checkout: CheckoutMode,
    prepare_git_index: bool,
) -> Result<Materialized, SlotError> {
    let template_name = remote.template_key();
    let lock = open_lock(&templates.join(format!("{template_name}.lock")))?;
    FileExt::lock_exclusive(&lock)?;

    let commit = resolve_revision(remote, revision)?;
    let shared = checkout == CheckoutMode::SharedClone;
    let path = if shared {
        templates.join(format!("{template_name}.bare-{}", commit.object_format()))
    } else {
        templates.join(&template_name)
    };
    ensure_template(&path, &commit, shared)?;
    fetch_commit(&path, remote, &commit, shared)?;

    let (shared_objects, index_witness) = if shared {
        let objects = path.join("objects");
        create_private(destination)?;
        initialize_repository(destination, &commit, false)?;
        let alternates = destination.join(".git/objects/info/alternates");
        write_alternate(&alternates, &objects)?;
        checkout_commit(destination, &commit)?;
        (Some(objects), None)
    } else {
        checkout_commit(&path, &commit)?;
        let index_witness = copy_checkout(&path, destination, prepare_git_index)?;
        (None, index_witness)
    };
    drop(lock);

    let reference = format!("refs/heads/{}", branch.as_str());
    checked(
        "create branch",
        local_command().arg("-C").arg(destination).args([
            "update-ref",
            "-m",
            "create workspace branch",
            &reference,
            commit.as_str(),
            "",
        ]),
    )?;
    match checkout {
        CheckoutMode::Workspace => checked(
            "attach branch",
            local_command().arg("-C").arg(destination).args([
                "symbolic-ref",
                "-m",
                "attach workspace branch",
                "HEAD",
                &reference,
            ]),
        )?,
        CheckoutMode::Clone | CheckoutMode::SharedClone => checked(
            "configure clone origin",
            local_command()
                .arg("-C")
                .arg(destination)
                .args(["remote", "add", "--", "origin", remote.as_str()]),
        )?,
    };
    if shared {
        write_alternate(
            &destination.join(".git/objects/info/alternates"),
            Path::new(SHARED_OBJECTS_MOUNT_PATH),
        )?;
    }
    Ok(Materialized {
        commit,
        shared_objects,
        index_witness,
    })
}

fn copy_checkout(
    template: &Path,
    destination: &Path,
    prepare_git_index: bool,
) -> Result<Option<trogon_sandbox_workspace_index::IndexWitness>, SlotError> {
    #[cfg(target_os = "macos")]
    {
        let before = prepare_git_index.then(|| witness_checkout(template).ok()).flatten();
        let native_clone = tree_copy::copy(template, destination)?;
        let witness = before
            .filter(|_| native_clone)
            .and_then(|before| witness_clone(template, destination, &before).ok());
        Ok(witness.filter(|witness| {
            // Leave room for the dispatch identity in the guest control request.
            serde_json::to_vec(witness).is_ok_and(|bytes| bytes.len() <= MAX_INDEX_PREPARATION_BYTES - 4096)
        }))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = prepare_git_index;
        tree_copy::copy(template, destination)?;
        Ok(None)
    }
}

fn checkout_commit(path: &Path, commit: &Commit) -> Result<(), SlotError> {
    checked(
        "checkout template",
        local_command().arg("-C").arg(path).args([
            "checkout",
            "--detach",
            "--force",
            "--no-recurse-submodules",
            commit.as_str(),
            "--",
        ]),
    )
}

fn write_alternate(file: &Path, objects: &Path) -> Result<(), SlotError> {
    let mut location = objects.as_os_str().as_encoded_bytes().to_vec();
    // Alternates are newline-delimited. The prepared checkout must reference one exact directory.
    if !objects.is_absolute() || location.contains(&b'\n') {
        return Err(SlotError::InvalidRoot);
    }
    location.push(b'\n');
    fs::write(file, location)?;
    Ok(())
}

fn fetch_commit(path: &Path, remote: &RepositoryRemote, commit: &Commit, pin_cached: bool) -> Result<(), SlotError> {
    let pin = format!("refs/trogonai/templates/{commit}");
    if !has_commit(path, commit)? {
        checked(
            "fetch",
            upstream_command(remote)
                .arg("-C")
                .arg(path)
                .args([
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--no-auto-maintenance",
                    "--",
                ])
                .arg(remote.as_str())
                .arg(format!("+{commit}:{pin}")),
        )?;
        if !has_commit(path, commit)? {
            return Err(SlotError::RevisionUnavailable);
        }
    } else if pin_cached {
        checked(
            "pin template commit",
            local_command()
                .arg("-C")
                .arg(path)
                .args(["update-ref", &pin, commit.as_str()]),
        )?;
    }
    Ok(())
}

fn ensure_template(path: &Path, commit: &Commit, bare: bool) -> Result<(), SlotError> {
    match PrivateDirectory::open(path) {
        Ok(_) => return Ok(()),
        Err(SlotError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let parent = path.parent().ok_or(SlotError::InvalidRoot)?;
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    initialize_repository(temp.path(), commit, bare)?;
    if bare {
        // Active checkouts use this mirror without a write mount, so its reachable objects and
        // previously fetched packs must survive ordinary host-side maintenance.
        for (key, value) in [
            ("gc.auto", "0"),
            ("gc.pruneExpire", "never"),
            ("maintenance.auto", "false"),
        ] {
            checked(
                "configure mirror retention",
                local_command().arg("-C").arg(temp.path()).args(["config", key, value]),
            )?;
        }
    }
    fs::rename(temp.path(), path)?;
    PrivateDirectory::open(parent)?.sync()
}

fn initialize_repository(path: &Path, commit: &Commit, bare: bool) -> Result<(), SlotError> {
    let mut git = local_command();
    git.arg("init");
    if bare {
        git.arg("--bare");
    }
    checked(
        "init",
        git.args(["--template=", "--object-format", commit.object_format(), "--"])
            .arg(path),
    )
}

fn has_commit(path: &Path, commit: &Commit) -> Result<bool, SlotError> {
    let requested = format!("{commit}^{{commit}}");
    let output = output(
        "rev-parse",
        local_command()
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--verify", "--end-of-options", &requested]),
    )?;
    if !output.status.success() {
        return Ok(false);
    }
    Ok(output.stdout.strip_suffix(b"\n") == Some(commit.as_str().as_bytes()))
}

fn resolve_revision(remote: &RepositoryRemote, revision: &Revision) -> Result<Commit, SlotError> {
    if let Some(commit) = revision.commit() {
        return Ok(commit.clone());
    }
    let reference = revision.as_str();
    let peeled = format!("{reference}^{{}}");
    let output = output(
        "ls-remote",
        upstream_command(remote).args(["ls-remote", "--exit-code", "--", remote.as_str(), reference, &peeled]),
    )?;
    if output.status.code() == Some(2) {
        return Err(SlotError::RevisionUnavailable);
    }
    let stdout = success("ls-remote", output)?.stdout;
    let listing = std::str::from_utf8(&stdout).map_err(|_| SlotError::InvalidUpstreamRevision)?;
    let mut exact = None;
    for (object_id, name) in listing.lines().filter_map(|line| line.split_once('\t')) {
        if name == peeled {
            return object_id.parse().map_err(|_| SlotError::InvalidUpstreamRevision);
        }
        if name == reference {
            exact = Some(object_id);
        }
    }
    exact
        .ok_or(SlotError::RevisionUnavailable)?
        .parse()
        .map_err(|_| SlotError::InvalidUpstreamRevision)
}

fn git_command() -> Command {
    let mut git = Command::new("git");
    for (key, _) in SystemEnv.vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            git.env_remove(key);
        }
    }
    git.current_dir("/")
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "protocol.allow=never",
        ]);
    git
}

fn local_command() -> Command {
    let mut git = git_command();
    git.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    git
}

fn upstream_command(remote: &RepositoryRemote) -> Command {
    if remote.as_str().starts_with('/') {
        let mut git = local_command();
        git.args(["-c", "protocol.file.allow=always"]);
        return git;
    }
    let mut git = git_command();
    if remote.as_str().starts_with("ssh:") {
        git.args(["-c", "protocol.ssh.allow=always"])
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    } else {
        git.args(["-c", "protocol.https.allow=always"]);
    }
    git
}

fn output(operation: &'static str, command: &mut Command) -> Result<Output, SlotError> {
    command
        .output()
        .map_err(|source| SlotError::GitStart { operation, source })
}

fn success(operation: &'static str, output: Output) -> Result<Output, SlotError> {
    if !output.status.success() {
        return Err(SlotError::Git {
            operation,
            status: output.status,
        });
    }
    Ok(output)
}

fn checked(operation: &'static str, command: &mut Command) -> Result<(), SlotError> {
    success(operation, output(operation, command)?)?;
    Ok(())
}
