use trogon_sandbox_contract::{FileKind, FileOp, FileOpResponse, FileRecursion, FileResultTruncation, FileStat};
use trogon_sandbox_wasmkernel_protocol::Who;

use crate::constants::MAX_LISTING_BYTES;
use crate::files::constants::{ENTRIES, LIST};
use crate::files::mode_bits::ModeBits;
use crate::files::script_check::checked;
use crate::files::{FileError, FilePath};
use crate::lease::Lease;

pub(super) async fn stat(lease: &Lease, who: Who, path: &FilePath) -> Result<FileOpResponse, FileError> {
    // The first `stat` says why there is nothing to describe, which `entries` leaves out.
    let script = format!("stat -- \"$1\" >/dev/null || exit 1\n{ENTRIES}");
    let output = lease
        .script(&script, &[path.absolute()], Vec::new(), who, MAX_LISTING_BYTES)
        .await?;
    let output = checked(output, path)?;
    let mut stat = entries(&output.stdout).pop().ok_or(FileError::Unreadable)?;
    stat.path = path.given().to_owned();
    stat.name = path.name().to_owned();
    Ok(FileOpResponse::Stat { stat })
}

pub(super) async fn list(
    lease: &Lease,
    who: Who,
    path: &FilePath,
    recursion: FileRecursion,
    max_entries: Option<u32>,
) -> Result<FileOpResponse, FileError> {
    let max = max_entries
        .unwrap_or(FileOp::DEFAULT_MAX_ENTRIES)
        .clamp(1, FileOp::MAX_ENTRIES) as usize;
    // One more than asked for tells whether there are more.
    let (recursive, most) = (flag(recursion.is_recursive()), (max + 1).to_string());
    let output = lease
        .script(
            LIST,
            &[path.absolute(), recursive, &most, ENTRIES],
            Vec::new(),
            who,
            MAX_LISTING_BYTES,
        )
        .await?;
    let output = checked(output, path)?;
    let mut entries = entries(&output.stdout);
    let more = entries.len() > max || output.stdout_cut;
    entries.truncate(max);
    Ok(FileOpResponse::Listing {
        entries,
        truncated: FileResultTruncation::from(more),
    })
}

pub(super) fn flag(set: bool) -> &'static str {
    if set { "1" } else { "0" }
}

/// Reads what [`ENTRIES`] prints, up to the first part that is cut or makes no sense.
fn entries(mut output: &[u8]) -> Vec<FileStat> {
    let mut entries = Vec::new();
    while let Some((batch, rest)) = batch(output) {
        entries.extend(batch);
        output = rest;
    }
    entries
}

fn batch(output: &[u8]) -> Option<(Vec<FileStat>, &[u8])> {
    let (count, mut rest) = split(output, b'\n')?;
    let count: usize = count.parse().ok()?;
    // A count larger than the output could hold is refused before anything is allocated for it.
    if count > output.len() {
        return None;
    }
    let mut batch = Vec::with_capacity(count);
    for _ in 0..count {
        let (line, after) = split(rest, b'\n')?;
        let mut numbers = line.split(' ');
        let mode = ModeBits::from_hex(numbers.next()?)?;
        let size = numbers.next()?.parse().ok()?;
        let changed: i64 = numbers.next()?.parse().ok()?;
        batch.push(FileStat {
            path: String::new(),
            name: String::new(),
            kind: mode.kind(),
            size,
            mode: Some(mode.permissions()),
            modified_unix_ms: Some(changed.saturating_mul(1000)),
            symlink_target: None,
        });
        rest = after;
    }
    for entry in &mut batch {
        let (path, after) = split(rest, 0)?;
        let (target, after) = split(after, 0)?;
        entry.path = path.strip_prefix("./").unwrap_or(&path).to_owned();
        entry.name = entry.path.rsplit('/').next().unwrap_or_default().to_owned();
        entry.symlink_target = (entry.kind == FileKind::Symlink).then(|| target.into_owned());
        rest = after;
    }
    Some((batch, rest))
}

fn split(bytes: &[u8], end: u8) -> Option<(std::borrow::Cow<'_, str>, &[u8])> {
    let at = bytes.iter().position(|byte| *byte == end)?;
    let (text, rest) = bytes.split_at(at);
    Some((String::from_utf8_lossy(text), rest.get(1..).unwrap_or_default()))
}

#[cfg(test)]
mod tests;
