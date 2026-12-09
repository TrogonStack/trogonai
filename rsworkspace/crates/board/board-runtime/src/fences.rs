pub(crate) fn is_issue_fence(kind: &str) -> bool {
    matches!(
        kind,
        "issue.transfer_stage_sealed"
            | "issue.transfer_fence"
            | "issue.deletion_fence"
            | "trogonai.board.artifacts.v1.ArtifactTransferFenced"
            | "trogonai.board.artifacts.v1.ArtifactTransferReleased"
            | "trogonai.board.threads.v1.TaskQuarantined"
            | "trogonai.board.threads.v1.TransferFenceAcquired"
            | "trogonai.board.threads.v1.TransferFenceReleased"
            | "trogonai.board.threads.v1.TransferFenceDeclined"
    )
}
