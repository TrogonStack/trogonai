//! Bounded recovery files for long native Bash output.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use trogonai_harness_host::FileSystem;

use super::constants::{RECOVERY_DIR, RECOVERY_FILE_LIMIT, RECOVERY_MAX_BYTES};

static NEXT_RECOVERY: AtomicU64 = AtomicU64::new(1);
const ALLOCATE_ATTEMPTS: u8 = 32;

/// Where a truncated command's combined output was saved, or why it was not.
pub(super) enum Recovery {
    /// Workspace-relative path the model can open with `read` or `bash`.
    Path(String),
    /// The host refused or failed to write the file.
    Failed(String),
}

/// Writes `output` under the workspace and drops older recovery files.
pub(super) async fn save(
    files: &dyn FileSystem,
    root: &Path,
    session_id: &str,
    call_id: &str,
    output: &str,
) -> Recovery {
    let session = file_stem(session_id);
    let directory = root.join(RECOVERY_DIR).join(&session);
    if let Err(error) = files.create_dir_all(&directory).await {
        return Recovery::Failed(error.to_string());
    }
    let (absolute, relative) = match allocate_name(files, &directory, &session, call_id).await {
        Ok(paths) => paths,
        Err(error) => return Recovery::Failed(error),
    };
    if files.exists(&absolute).await {
        return Recovery::Failed("recovery file already exists".to_owned());
    }
    if let Err(error) = files.write(&absolute, bound(output.as_bytes())).await {
        return Recovery::Failed(error.to_string());
    }
    cleanup(files, &directory, &absolute).await;
    Recovery::Path(relative)
}

async fn allocate_name(
    files: &dyn FileSystem,
    directory: &Path,
    session: &str,
    call_id: &str,
) -> Result<(PathBuf, String), String> {
    let stem = file_stem(call_id);
    let pid = std::process::id();
    for _ in 0..ALLOCATE_ATTEMPTS {
        let seq = NEXT_RECOVERY.fetch_add(1, Ordering::Relaxed);
        let name = format!("{:020}-{pid}-{seq:020}-{stem}.txt", unix_nanos());
        let absolute = directory.join(&name);
        if !files.exists(&absolute).await {
            let relative = format!("{RECOVERY_DIR}/{session}/{name}");
            return Ok((absolute, relative));
        }
    }
    Err("could not allocate a unique recovery file".to_owned())
}

fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn file_stem(value: &str) -> String {
    let stem: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if stem.is_empty() { "call".to_owned() } else { stem }
}

fn bound(bytes: &[u8]) -> &[u8] {
    if bytes.len() <= RECOVERY_MAX_BYTES {
        return bytes;
    }
    let mut end = RECOVERY_MAX_BYTES;
    while end > 0 && !std::str::from_utf8(&bytes[..end]).is_ok() {
        end -= 1;
    }
    &bytes[..end]
}

async fn cleanup(files: &dyn FileSystem, directory: &Path, keep: &Path) {
    let Ok(entries) = files.read_dir(directory).await else {
        return;
    };
    let mut dated = Vec::new();
    for path in entries {
        if !owned_name(&path) {
            continue;
        }
        let Ok(metadata) = files.metadata(&path).await else {
            continue;
        };
        if metadata.is_file {
            dated.push((metadata.modified, path));
        }
    }
    dated.sort_by(|left, right| compare_age(left.0, &left.1, right.0, &right.1));
    while dated.len() > RECOVERY_FILE_LIMIT {
        let Some(index) = dated.iter().position(|(_, path)| path != keep) else {
            break;
        };
        let (_, oldest) = dated.remove(index);
        let _ = files.remove(&oldest).await;
    }
}

fn owned_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(body) = name.strip_suffix(".txt") else {
        return false;
    };
    let Some((nanos, rest)) = body.split_once('-') else {
        return false;
    };
    if nanos.len() != 20 || !nanos.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let Some((pid, rest)) = rest.split_once('-') else {
        return false;
    };
    if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let Some((seq, stem)) = rest.split_once('-') else {
        return false;
    };
    seq.len() == 20 && seq.bytes().all(|byte| byte.is_ascii_digit()) && !stem.is_empty()
}

fn compare_age(
    left_time: Option<SystemTime>,
    left: &PathBuf,
    right_time: Option<SystemTime>,
    right: &PathBuf,
) -> std::cmp::Ordering {
    match (left_time, right_time) {
        (Some(left_time), Some(right_time)) => left_time.cmp(&right_time).then_with(|| left.cmp(right)),
        _ => left.cmp(right),
    }
}
