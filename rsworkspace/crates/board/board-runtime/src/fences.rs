pub(crate) fn is_issue_fence(kind: &str) -> bool {
    matches!(
        kind,
        "issue.transfer_fence"
            | "issue.deletion_fence"
            | "trogonai.board.threads.v1.TaskQuarantined"
            | "trogonai.board.threads.v1.TransferFenceAcquired"
            | "trogonai.board.threads.v1.TransferFenceReleased"
            | "trogonai.board.threads.v1.TransferFenceDeclined"
    )
}
