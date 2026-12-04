use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use trogon_sandbox_contract::{
    LeaseError, ReadFileRequest, ReadFileResponse, SandboxFileWrite, WriteFilesRequest, WriteFilesResponse,
};

use crate::LeaseBinding;
use crate::constants::{DESCRIPTOR_SIZE, FILES_SHELL, READ_TOO_LARGE};
use crate::lease_fault::backend;
use crate::shell_quote::shell_quote;
use crate::target_user::TargetUser;
use trogon_sandbox_protocol::nats_transfer::MAX_TRANSFER_BYTES;

mod direct;

/// Writes files into the actor's own filesystem.
///
/// Relative paths resolve against the lease's bound working directory, matching how a relative `cwd` behaves for exec,
/// so a caller that never sets `working_dir` still gets the process's own working directory rather than an arbitrary
/// one.
///
/// `as_user` is not advisory. The write is performed by a child process that has dropped to that user, so the kernel
/// applies the same permission checks it would to a command the tenant ran themselves; doing the write as root and
/// chowning afterwards would let a caller reach files the user they named could never touch.
pub async fn write_files(request: &WriteFilesRequest, binding: &LeaseBinding) -> WriteFilesResponse {
    let user = match request.as_user.as_ref().map(TargetUser::resolve).transpose() {
        Ok(user) => user,
        Err(error) => return WriteFilesResponse::Denied(error),
    };
    let base = base_dir(user.as_ref(), binding);

    for file in &request.files {
        if let Err(error) = write_one(file, base.as_deref(), user.as_ref()).await {
            return WriteFilesResponse::Denied(error);
        }
    }
    WriteFilesResponse::Written
}

pub async fn read_file(request: &ReadFileRequest, binding: &LeaseBinding) -> ReadFileResponse {
    let user = match request.as_user.as_ref().map(TargetUser::resolve).transpose() {
        Ok(user) => user,
        Err(error) => return ReadFileResponse::Denied(error),
    };
    let path = resolve(&request.path, base_dir(user.as_ref(), binding).as_deref());

    match user.as_ref() {
        Some(user) if !user.is_root() => read_as_user(FILES_SHELL, &path, user).await,
        _ => read_directly(&path).await,
    }
}

async fn write_one(file: &SandboxFileWrite, base: Option<&str>, user: Option<&TargetUser>) -> Result<(), LeaseError> {
    let path = resolve(&file.path, base);
    match user {
        Some(user) if !user.is_root() => write_as_user(FILES_SHELL, &path, &file.content, file.mode, user).await,
        _ => write_directly(&path, &file.content, file.mode).await,
    }
}

async fn read_directly(path: &Path) -> ReadFileResponse {
    let opened = match open_regular(path, direct::Access::Read).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ReadFileResponse::NotFound,
        Err(error) => return ReadFileResponse::Denied(backend(format!("failed to read {}: {error}", path.display()))),
    };
    let metadata = match opened.metadata().await {
        Ok(metadata) => metadata,
        Err(error) => return ReadFileResponse::Denied(backend(format!("failed to stat {}: {error}", path.display()))),
    };
    if metadata.len() > MAX_TRANSFER_BYTES as u64 {
        return too_large(path, metadata.len());
    }
    let mut data = Vec::new();
    match opened.take(MAX_TRANSFER_BYTES as u64 + 1).read_to_end(&mut data).await {
        Ok(_) => read_result(path, data),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => ReadFileResponse::NotFound,
        Err(error) => ReadFileResponse::Denied(backend(format!("failed to read {}: {error}", path.display()))),
    }
}

async fn open_regular(path: &Path, access: direct::Access) -> std::io::Result<tokio::fs::File> {
    let path = path.to_owned();
    let file = tokio::task::spawn_blocking(move || direct::regular(&path, access)).await??;
    Ok(tokio::fs::File::from_std(file))
}

fn read_result(path: &Path, data: Vec<u8>) -> ReadFileResponse {
    if data.len() > MAX_TRANSFER_BYTES {
        return too_large(path, data.len() as u64);
    }
    ReadFileResponse::Content { data }
}

fn too_large(path: &Path, bytes: u64) -> ReadFileResponse {
    ReadFileResponse::Denied(LeaseError::FileTooLargeForTransport {
        path: path.display().to_string(),
        bytes,
        max_payload_bytes: MAX_TRANSFER_BYTES as u64,
    })
}

async fn write_directly(path: &Path, content: &[u8], mode: Option<u32>) -> Result<(), LeaseError> {
    let failure = |e| backend(format!("failed to write {}: {e}", path.display()));
    let mut file = open_regular(path, direct::Access::Write).await.map_err(failure)?;
    file.set_len(0).await.map_err(failure)?;
    file.write_all(content).await.map_err(failure)?;
    file.flush().await.map_err(failure)?;
    match mode {
        Some(mode) => file
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .await
            .map_err(|e| backend(format!("failed to chmod {}: {e}", path.display()))),
        None => Ok(()),
    }
}

async fn write_as_user(
    shell: &str,
    path: &Path,
    content: &[u8],
    mode: Option<u32>,
    user: &TargetUser,
) -> Result<(), LeaseError> {
    // The content travels on stdin rather than inside the script, so a file that happens to contain a quote, a newline
    // or a NUL is written byte for byte.
    let quoted = shell_quote(&path.to_string_lossy());
    let mut script = String::from("set -e\n");
    let parent = path.parent().unwrap_or(Path::new(""));
    script.push_str(&format!("mkdir -p {}\n", shell_quote(&parent.to_string_lossy())));
    script.push_str(&format!("cat > {quoted}\n"));
    if let Some(mode) = mode {
        script.push_str(&format!("chmod {mode:o} {quoted}\n"));
    }

    let mut child = spawn_as_user(shell, &script, user, Stdio::piped())?;
    for mut stdin in child.stdin.take().into_iter() {
        // A failed write is not reported here: the shell may have already exited, and the exit status below says why
        // far more precisely than a broken pipe would.
        let _ = stdin.write_all(content).await;
        let _ = stdin.shutdown().await;
    }
    let (status, _, stderr) = capture_child(child, 0).await.map_err(failure_to_capture)?;

    if status.success() {
        return Ok(());
    }
    Err(backend(format!(
        "failed to write {} as {}: {}",
        path.display(),
        user.name(),
        stderr_of(&stderr)
    )))
}

async fn read_as_user(shell: &str, path: &Path, user: &TargetUser) -> ReadFileResponse {
    let (status, data, stderr) = match capture_as_user(shell, path, user).await {
        Ok(output) => output,
        Err(error) => return ReadFileResponse::Denied(error),
    };

    if status.success() {
        return read_result(path, data);
    }
    if status.code() == Some(READ_TOO_LARGE) {
        return match std::str::from_utf8(&data)
            .ok()
            .and_then(|size| size.trim_end().parse::<u64>().ok())
        {
            Some(bytes) if bytes > MAX_TRANSFER_BYTES as u64 => too_large(path, bytes),
            _ => ReadFileResponse::Denied(backend("file helper returned an invalid file size".into())),
        };
    }
    let stderr = stderr_of(&stderr);
    // Only a path that does not exist is "not found": a file that exists but belongs to another user is exactly what
    // asking for `as_user` is meant to surface as a denial, and calling it missing would be a lie.
    if is_missing_file(&stderr) {
        return ReadFileResponse::NotFound;
    }
    ReadFileResponse::Denied(backend(format!(
        "failed to read {} as {}: {stderr}",
        path.display(),
        user.name()
    )))
}

async fn capture_as_user(
    shell: &str,
    path: &Path,
    user: &TargetUser,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), LeaseError> {
    // Opening as the target user before sizing prevents metadata disclosure on denied reads
    // and keeps the size check tied to the descriptor used for the transfer.
    let script = format!(
        r#"exec < {path}
if size=$({DESCRIPTOR_SIZE} 2>/dev/null) && [ "$size" -gt {MAX_TRANSFER_BYTES} ]; then
    printf '%s\n' "$size"
    exit {READ_TOO_LARGE}
fi
exec head -c {bounded}"#,
        path = shell_quote(&path.to_string_lossy()),
        bounded = MAX_TRANSFER_BYTES + 1,
    );
    let child = spawn_as_user(shell, &script, user, Stdio::null())?;
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        capture_child(child, MAX_TRANSFER_BYTES + 1),
    )
    .await
    .map_err(|_| backend("file helper read timed out".into()))?
    .map_err(failure_to_capture)
}

fn failure_to_capture(error: std::io::Error) -> LeaseError {
    backend(format!("file helper failed: {error}"))
}

async fn capture_child(mut child: Child, max_stdout: usize) -> std::io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    async fn bounded(stream: impl AsyncReadExt + Unpin, limit: usize) -> std::io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        stream.take(limit as u64).read_to_end(&mut bytes).await?;
        Ok(bytes)
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("file helper missing stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::other("file helper missing stderr"))?;
    tokio::try_join!(child.wait(), bounded(stdout, max_stdout), bounded(stderr, 512))
}

fn spawn_as_user(shell: &str, script: &str, user: &TargetUser, stdin: Stdio) -> Result<Child, LeaseError> {
    let mut command = Command::new(shell);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .kill_on_drop(true);
    command.arg("-c").arg(script);
    command.stdin(stdin);
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    user.apply(&mut command);
    command
        .spawn()
        .map_err(|e| backend(format!("failed to start {shell} as {}: {e}", user.name())))
}

/// Whether a shell's stderr says the path does not exist.
///
/// bash and busybox print `No such file or directory`, while dash (the `/bin/sh` on Debian and Ubuntu) prints
/// `cannot open <path>: No such file` for a failed redirection. Neither matches a permission or directory error.
fn is_missing_file(stderr: &str) -> bool {
    stderr.contains("No such file")
}

fn stderr_of(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr).trim().chars().take(512).collect()
}

/// Where a relative path resolves.
///
/// A sandbox user's home wins over the lease's working directory, mirroring how an exec run as that user starts in
/// their home, so a write and a subsequent command agree on what a bare filename means.
fn base_dir(user: Option<&TargetUser>, binding: &LeaseBinding) -> Option<String> {
    user.map(|user| user.home().to_string())
        .or_else(|| binding.working_dir.clone())
}

fn resolve(path: &str, base: Option<&str>) -> PathBuf {
    let path = Path::new(path);
    match base {
        Some(base) => Path::new(base).join(path),
        None => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests;
