use serde::Serialize;

/// The reply to a dispatch whose payload could not be decoded or verified.
#[derive(Serialize)]
pub(super) struct DecodeErrorReply<'a> {
    pub(super) decode_error: &'a str,
}

/// The reply to a dispatch whose launch did not end in a grant (see
/// [`targeted_failure_reply`](trogon_sandbox_protocol::targeted_failure_reply)).
pub(super) fn launch_failure(error: &anyhow::Error) -> trogon_sandbox_contract::ProviderDispatchReply {
    let erased: &(dyn std::error::Error + Send + Sync) = error.as_ref();
    trogon_sandbox_protocol::targeted_failure_reply(erased)
}
