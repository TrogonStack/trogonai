use super::*;

struct StoppedReader(Option<ReaderFinish>);

impl ReaderStatus for StoppedReader {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        self.0
    }
}

fn modern() -> SubscriptionState<'static> {
    SubscriptionState::new(Transport::ModernStdio, 3, Vec::new())
}

#[test]
fn a_fresh_subscription_has_nothing_outstanding() {
    let state = modern();
    assert!(!state.has_any_invalidation());
    assert!(!state.has_invalidation());
    assert_eq!(state.invalidation_generation(), 0);
    assert_eq!(state.connection_generation(), 3);
    assert_eq!(state.finish_reason(), FinishReason::Running);
    assert!(!state.is_finished());
}

#[test]
fn an_invalidation_stays_outstanding_until_its_own_generation_is_cleared() {
    let mut state = modern();
    let first = state.raise_invalidation(FeatureInvalidation::Tools);
    assert!(state.has_invalidation());

    state.clear_invalidation_through(first);
    assert!(!state.has_invalidation());
}

#[test]
fn clearing_a_stale_generation_leaves_the_newer_one_outstanding() {
    let mut state = modern();
    let first = state.raise_invalidation(FeatureInvalidation::Tools);
    state.raise_invalidation(FeatureInvalidation::Tools);
    state.clear_invalidation_through(first);
    assert!(state.has_invalidation());
}

#[test]
fn resources_templates_and_reads_share_one_counter() {
    let mut state = modern();
    let raised = state.raise_invalidation(FeatureInvalidation::Resources);
    assert!(state.has_invalidation_for(FeatureInvalidation::Resources));
    assert!(state.has_invalidation_for(FeatureInvalidation::ResourceTemplates));
    assert!(state.has_invalidation_for(FeatureInvalidation::ResourceRead));
    assert!(!state.has_invalidation_for(FeatureInvalidation::Prompts));
    assert_eq!(
        state.invalidation_generation_for(FeatureInvalidation::ResourceTemplates),
        raised
    );

    state.clear_invalidation_through_for(FeatureInvalidation::ResourceTemplates, raised);
    assert!(!state.has_invalidation_for(FeatureInvalidation::Resources));
}

#[test]
fn a_resource_update_invalidates_reads_but_not_the_list() {
    let mut state = modern();
    let raised = state.raise_resource_update();
    assert!(state.has_invalidation_for(FeatureInvalidation::ResourceRead));
    assert!(!state.has_invalidation_for(FeatureInvalidation::Resources));
    assert!(state.has_any_invalidation());

    state.clear_resource_updates_through(raised);
    assert!(!state.has_invalidation_for(FeatureInvalidation::ResourceRead));
    assert_eq!(state.resource_update_generation(), raised);
}

#[test]
fn clearing_the_resource_list_does_not_clear_a_resource_update() {
    let mut state = modern();
    let listed = state.raise_invalidation(FeatureInvalidation::Resources);
    state.raise_resource_update();
    state.clear_invalidation_through_for(FeatureInvalidation::ResourceRead, listed);
    assert!(state.has_invalidation_for(FeatureInvalidation::ResourceRead));
}

#[test]
fn nothing_is_published_against_a_subscription_that_knows_it_is_stale() {
    let mut state = modern();
    assert!(state.lock_commit_if_current().is_some());

    state.raise_invalidation(FeatureInvalidation::Tools);
    assert!(state.lock_commit_if_current().is_none());
    assert!(
        state
            .lock_feature_commit_if_current(FeatureInvalidation::Prompts)
            .is_some()
    );
    assert!(
        state
            .lock_feature_commit_if_current(FeatureInvalidation::Tools)
            .is_none()
    );
}

#[test]
fn the_commit_lock_is_the_subscription_itself() {
    let mut state = modern();
    let mut commit = state.lock_commit_if_current().expect("a fresh subscription is current");
    commit.set_identity(7, 2);
    assert_eq!(commit.identity().request_id, 7);
    assert_eq!(commit.identity().generation, 2);
    assert_eq!(state.identity().generation, 2);
}

#[test]
fn only_the_modern_protocol_owes_an_acknowledgement() {
    let mut state = modern();
    assert!(state.requires_acknowledgement());
    assert!(!state.is_acknowledged());
    state.acknowledge();
    assert!(state.is_acknowledged());

    let legacy = SubscriptionState::new(Transport::LegacyStdio, 1, Vec::new());
    assert!(!legacy.requires_acknowledgement());
}

#[test]
fn a_legacy_stream_ends_when_its_reader_does() {
    let running = StoppedReader(None);
    let state = SubscriptionState::new(Transport::LegacySse(&running), 1, Vec::new());
    assert!(!state.is_finished());
    assert_eq!(state.finish_reason(), FinishReason::Running);

    let challenged = StoppedReader(Some(ReaderFinish::AuthenticationRequired));
    let state = SubscriptionState::new(Transport::LegacySse(&challenged), 1, Vec::new());
    assert!(state.is_finished());
    assert_eq!(state.finish_reason(), FinishReason::AuthenticationRequired);

    let closed = StoppedReader(Some(ReaderFinish::Closed));
    let state = SubscriptionState::new(Transport::LegacySse(&closed), 1, Vec::new());
    assert_eq!(state.finish_reason(), FinishReason::Closed);
}

#[test]
fn a_listener_that_stopped_says_why() {
    let mut state = modern();
    state.request_stop();
    assert!(state.stop_requested());
    state.finish(FinishReason::Cancelled);
    assert!(state.is_finished());
    assert_eq!(state.finish_reason(), FinishReason::Cancelled);
}

#[test]
fn a_refused_filter_is_remembered() {
    let mut state = modern();
    assert!(!state.is_unsupported());
    state.mark_unsupported();
    assert!(state.is_unsupported());
}

#[test]
fn coalesced_notifications_are_counted_separately_from_all_of_them() {
    let mut state = modern();
    state.record_notification(false);
    state.record_notification(true);
    assert_eq!(state.notification_stats(), NotificationStats { seen: 2, coalesced: 1 });
}

#[test]
fn a_subscription_knows_which_resources_it_asked_about() {
    let state = SubscriptionState::new(
        Transport::ModernHttp,
        1,
        vec!["file:///a".to_owned(), "file:///b".to_owned()],
    );
    assert!(state.subscribes_to_resource("file:///b"));
    assert!(!state.subscribes_to_resource("file:///c"));
    assert_eq!(state.resource_subscriptions().len(), 2);
}
