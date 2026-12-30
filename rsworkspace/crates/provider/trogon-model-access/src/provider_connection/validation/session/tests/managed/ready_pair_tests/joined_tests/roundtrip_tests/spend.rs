use trogon_session_store::SessionSpend;

use super::ManagedSession;

pub(super) async fn observe(sender: &ManagedSession, reviewer: &ManagedSession) -> [SessionSpend; 2] {
    sender
        .history
        .runtime
        .inspect_spend_pair(
            &sender.history.caller,
            (&sender.history.key, &sender.digest),
            reviewer.history.runtime.as_ref(),
            (&reviewer.history.key, &reviewer.digest),
        )
        .await
        .unwrap()
        .expect("paired Session spend")
}

/// The provider fixture records usage without a price. History::write_turns
/// already seeded unrelated starts. Each completed handoff turn adds one
/// unpriced outcome and leaves the earlier unresolved count unchanged.
pub(super) fn check(before: &[SessionSpend; 2], after: &[SessionSpend; 2], turns: [bool; 2]) {
    for ((initial, spend), runs) in before.iter().zip(after).zip(turns) {
        assert!(spend.totals_micros().is_empty());
        assert_eq!(spend.unpriced_count(), initial.unpriced_count() + usize::from(runs));
        assert_eq!(spend.partial_count(), 0);
        assert_eq!(spend.anomaly_count(), 0);
        assert_eq!(spend.unresolved_count(), initial.unresolved_count());
    }
}
