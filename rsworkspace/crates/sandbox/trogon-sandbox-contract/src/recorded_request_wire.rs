use serde::Deserialize;

/// An allowed request as it crosses the wire, before the target's query and fragment are cut.
#[derive(Deserialize)]
pub(crate) struct RecordedRequestWire {
    pub(crate) method: String,
    pub(crate) target: String,
}
