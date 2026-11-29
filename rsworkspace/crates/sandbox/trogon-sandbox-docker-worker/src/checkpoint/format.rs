use std::collections::BTreeMap;

const ANNOTATION: &str = "trogon.docker.checkpoint.format";
const WRITABLE_LAYER: &str = "writable-layer-v2";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CheckpointFormat {
    Processes,
    WritableLayer,
}

impl CheckpointFormat {
    pub(crate) fn read(annotations: &BTreeMap<String, String>) -> anyhow::Result<Self> {
        match annotations.get(ANNOTATION).map(String::as_str) {
            None => Ok(Self::Processes),
            Some(WRITABLE_LAYER) => Ok(Self::WritableLayer),
            Some(value) => anyhow::bail!("unsupported Docker checkpoint format {value}"),
        }
    }

    pub(crate) fn annotate(self, annotations: &mut BTreeMap<String, String>) {
        if self == Self::WritableLayer {
            annotations.insert(ANNOTATION.into(), WRITABLE_LAYER.into());
        }
    }
}
