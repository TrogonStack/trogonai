use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use crate::ArtifactError;

pub fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, ArtifactError> {
    let f = File::open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(ArtifactError::Artifact(path.into()));
    }
    let mut bytes = Vec::new();
    f.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(ArtifactError::Artifact(path.into()));
    }
    Ok(bytes)
}
