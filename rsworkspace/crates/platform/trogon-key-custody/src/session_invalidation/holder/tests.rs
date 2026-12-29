use super::*;
use crate::session_invalidation::SessionInvalidationWatchState as State;

#[test]
fn holder_binds_series_and_health_generation_without_using_global_boundary() {
    let series = |tenant: String| format!("{tenant}.SESSION_EVENTS").parse::<SeriesId>().unwrap();
    let key = series(nkeys::KeyPair::new_account().public_key());
    let other = series(nkeys::KeyPair::new_account().public_key());
    let (sender, receiver) = tokio::sync::watch::channel(State::default());
    let watch = SessionInvalidationReceiver::new(key.clone(), receiver);
    assert!(watch.holder().is_err());
    sender.send_replace(State::ready(91, 10, 0));
    let holder = watch.holder().unwrap();
    assert_eq!(holder.applied_revision(&key), Some(10));
    assert_eq!(holder.applied_revision(&other), None);
    sender.send_replace(State::ready(91, 95, 0));
    assert_eq!(holder.applied_revision(&key), Some(95));
    // A recovered snapshot can supersede an outage before the client samples it.
    sender.send_replace(State::ready(91, 95, 1));
    assert_eq!(holder.applied_revision(&key), None);
    let replacement = watch.holder().unwrap();
    assert_eq!(replacement.applied_revision(&key), Some(95));
    drop(sender);
    assert_eq!(replacement.applied_revision(&key), None);
}
