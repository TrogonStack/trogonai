//! Ignored TLS coverage for the two-guest roundtrip Session RPC cases.

use super::super::{JoinedRpc, check};

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_preissued_guests_over_tls() {
    check(JoinedRpc::AssignedBoth).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_preissued_guests_autonomous_over_tls() {
    check(JoinedRpc::AssignedBothAutonomous).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_preissued_guests_managed_over_tls() {
    check(JoinedRpc::ManagedAssignedBoth).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_preissued_guests_managed_autonomous_over_tls() {
    check(JoinedRpc::ManagedAssignedBothAutonomous).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_preissued_guests_managed_decline_over_tls() {
    check(JoinedRpc::ManagedAssignedDecline).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_preissued_guests_managed_expired_over_tls() {
    check(JoinedRpc::ManagedAssignedExpired).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_preissued_guests_managed_withdrawn_over_tls() {
    check(JoinedRpc::ManagedAssignedWithdrawn).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_recovers_lost_sender_response_over_tls() {
    check(JoinedRpc::LostSenderResponse).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_recovers_lost_sender_response_managed_over_tls() {
    check(JoinedRpc::ManagedLostSenderResponse).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_owned_guests_over_tls() {
    check(JoinedRpc::OwnedBoth).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_owned_guests_autonomous_over_tls() {
    check(JoinedRpc::OwnedBothAutonomous).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_owned_guests_managed_over_tls() {
    check(JoinedRpc::ManagedOwnedBoth).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_two_owned_guests_managed_autonomous_over_tls() {
    check(JoinedRpc::ManagedOwnedBothAutonomous).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_reconciles_after_sender_worker_loss_over_tls() {
    check(JoinedRpc::LostSenderWorker).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_reconciles_after_sender_worker_loss_across_host_replacement_over_tls() {
    check(JoinedRpc::LostSenderWorkerHostReplace).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_reconciles_after_sender_worker_loss_across_host_replacement_managed_over_tls() {
    check(JoinedRpc::ManagedLostSenderWorkerHostReplace).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_reconciles_after_owned_sender_worker_loss_across_host_replacement_managed_over_tls() {
    check(JoinedRpc::ManagedOwnedLostSenderWorkerHostReplace).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_signed_registry_pair_managed_over_tls() {
    check(JoinedRpc::ManagedRegistryPair).await;
}
