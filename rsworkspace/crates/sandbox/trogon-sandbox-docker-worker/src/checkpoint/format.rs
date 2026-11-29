use std::collections::BTreeMap;

use super::constants::{FORMAT_ANNOTATION, WRITABLE_LAYER_FORMAT};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CheckpointFormat {
    Processes,
    WritableLayer,
}

impl CheckpointFormat {
    pub(crate) fn read(annotations: &BTreeMap<String, String>) -> anyhow::Result<Self> {
        match annotations.get(FORMAT_ANNOTATION).map(String::as_str) {
            None => Ok(Self::Processes),
            Some(WRITABLE_LAYER_FORMAT) => Ok(Self::WritableLayer),
            Some(value) => anyhow::bail!("unsupported Docker checkpoint format {value}"),
        }
    }

    pub(crate) fn annotate(self, annotations: &mut BTreeMap<String, String>) {
        if self == Self::WritableLayer {
            annotations.insert(FORMAT_ANNOTATION.into(), WRITABLE_LAYER_FORMAT.into());
        }
    }
}
