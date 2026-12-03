use super::{IndexPreparationError, MAX_TRACKED_FILES, Result};

// libgit2 parses and writes supported indexes. This guard refuses layouts and
// extensions that would lose user-visible state when passed through its writer.
pub(super) fn validate(raw: &[u8]) -> Result<()> {
    let invalid = IndexPreparationError::Unsupported;
    let Some((header, entries)) = raw.split_first_chunk::<12>() else {
        return Err(invalid);
    };
    if &header[..8] != b"DIRC\0\0\0\x02" || entries.len() < 20 {
        return Err(invalid);
    }
    let count = read_u32(&header[8..])? as usize;
    if count == 0 || count > MAX_TRACKED_FILES {
        return Err(invalid);
    }
    let mut rest = &entries[..entries.len() - 20];
    for _ in 0..count {
        let path = rest.get(62..).ok_or(IndexPreparationError::Unsupported)?;
        let len = path
            .iter()
            .position(|byte| *byte == 0)
            .ok_or(IndexPreparationError::Unsupported)?;
        let padded = (62 + len + 1).next_multiple_of(8);
        if !rest
            .get((62 + len)..padded)
            .is_some_and(|pad| pad.iter().all(|byte| *byte == 0))
        {
            return Err(IndexPreparationError::Unsupported);
        }
        rest = &rest[padded..];
    }
    if rest.is_empty() {
        return Ok(());
    }
    if !(rest.starts_with(b"TREE") && rest.len() >= 8 && read_u32(&rest[4..8])? as usize == rest.len() - 8) {
        return Err(IndexPreparationError::Unsupported);
    }
    Ok(())
}

fn read_u32(bytes: &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(
        bytes.try_into().map_err(|_| IndexPreparationError::Unsupported)?,
    ))
}
