pub(crate) const ALLOCATION_LABEL: &str = "sandbox.trogon.live/allocation";

/// Keeps a just-created Job discoverable until the worker has committed its UID.
pub(crate) const RECEIPT_FINALIZER: &str = "sandbox.trogon.live/record-uid";
