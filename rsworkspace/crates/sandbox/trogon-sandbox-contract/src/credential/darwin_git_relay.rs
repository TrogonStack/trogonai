use std::net::{Ipv4Addr, SocketAddrV4};

use sha2::{Digest as _, Sha256};

use crate::{GitCredentialOperation, LeaseAttemptIdentity, TenantId};

pub const DARWIN_GIT_FETCH_ENDPOINT: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 8181);
pub const DARWIN_GIT_PUSH_ENDPOINT: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 8182);

/// Local socket name shared by the broker and the host of the signed Darwin attempt.
pub fn darwin_git_relay_socket_name(
    tenant: &TenantId,
    attempt: &LeaseAttemptIdentity,
    operation: GitCredentialOperation,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"trogon-sandbox/darwin-git-relay/v1\0");
    let provider = format!("{:?}", attempt.provider);
    let epoch = attempt
        .target
        .epoch
        .map(|value| value.get().to_string())
        .unwrap_or_default();
    let verb = match operation {
        GitCredentialOperation::Fetch => "fetch",
        GitCredentialOperation::Push => "push",
    };
    for field in [
        tenant.as_str(),
        attempt.lease_id.as_str(),
        &provider,
        attempt.target.worker_id.as_str(),
        attempt.target.attempt_id.as_str(),
        &epoch,
        verb,
    ] {
        digest.update((field.len() as u64).to_be_bytes());
        digest.update(field.as_bytes());
    }
    let digest = digest.finalize();
    format!("{}.sock", hex::encode(&digest[..16]))
}
