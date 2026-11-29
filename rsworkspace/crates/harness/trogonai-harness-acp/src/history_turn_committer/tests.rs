use futures_executor::block_on;

use super::*;

#[test]
fn no_committer_has_nowhere_a_history_turn_reaches_it_to_commit_through() {
    let session = crate::fixture::active_session();
    let host = crate::fixture::server_host();
    let turn = HistoryTurn::CompactedSummary(trogonai_harness_types::history::CompactedSummaryHistoryTurn::new(
        "nowhere this seam commits it to",
        1,
        0,
    ));

    let outcome = block_on(NoCommitter.commit_history_turn(&session, &host, &turn));

    assert_eq!(outcome, Err(HistoryTurnCommitError::Unsupported));
}
