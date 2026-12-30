use super::ManagedSession;

/// The provider fixture records usage without a price. Each completed turn
/// counts once, including after a lost response or worker replacement.
pub(super) async fn check(sender: &ManagedSession, reviewer: &ManagedSession, lead_runs: bool, review_runs: bool) {
    let [lead_spend, review_spend] = sender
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
        .expect("paired Session spend");
    for (spend, runs) in [(&lead_spend, lead_runs), (&review_spend, review_runs)] {
        assert!(spend.totals_micros().is_empty());
        assert_eq!(spend.unpriced_count(), usize::from(runs));
        assert_eq!(spend.partial_count(), 0);
        assert_eq!(spend.anomaly_count(), 0);
        assert_eq!(spend.unresolved_count(), 0);
    }
}
