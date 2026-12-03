use std::{collections::BTreeMap, num::NonZeroU16, path::PathBuf};

use serde::Deserialize;

use crate::{RepositoryId, RepositoryRemote};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolConfig {
    pub root: PathBuf,
    pub slot_count: NonZeroU16,
    pub repositories: BTreeMap<RepositoryId, RepositoryRemote>,
    #[serde(default)]
    pub prepare_git_index: bool,
}
