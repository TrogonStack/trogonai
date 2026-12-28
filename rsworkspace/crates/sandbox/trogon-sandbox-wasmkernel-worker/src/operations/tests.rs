use serde::de::DeserializeOwned;
use trogon_sandbox_contract::{
    GetSandboxDomainResponse, ListProcessesResponse, NativeHandleResponse, NetworkPolicyUpdateResponse,
    ResourceUsageResponse, RestartCommandResponse, SandboxFreezeResponse, SandboxSuspendResponse, SandboxWakeResponse,
    WriteStdinResponse,
};

use super::*;

fn reads<T: DeserializeOwned + std::fmt::Debug>(refusal: &Refusal) -> serde_json::Result<String> {
    let read: T = serde_json::from_slice(&encode(refusal)?)?;
    Ok(format!("{read:?}"))
}

/// The broker decodes each reply as the type of its verb.
#[test]
fn a_refusal_is_a_reply_of_every_verb_it_answers() -> serde_json::Result<()> {
    let unsupported = Refusal::Unsupported;
    for read in [
        reads::<GetSandboxDomainResponse>(&unsupported)?,
        reads::<ListProcessesResponse>(&unsupported)?,
        reads::<NativeHandleResponse>(&unsupported)?,
        reads::<ResourceUsageResponse>(&unsupported)?,
        reads::<RestartCommandResponse>(&unsupported)?,
        reads::<SandboxFreezeResponse>(&unsupported)?,
        reads::<SandboxSuspendResponse>(&unsupported)?,
        reads::<SandboxWakeResponse>(&unsupported)?,
        reads::<WriteStdinResponse>(&unsupported)?,
    ] {
        assert_eq!(read, "Unsupported");
    }
    assert!(reads::<NetworkPolicyUpdateResponse>(&Refusal::invalid("no network"))?.starts_with("Denied"));
    Ok(())
}
