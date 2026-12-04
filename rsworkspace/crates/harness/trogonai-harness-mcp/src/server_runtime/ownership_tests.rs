#[test]
fn native_transport_can_be_owned_by_a_worker_thread() {
    fn send<T: Send>() {}
    send::<McpTransportRuntime>();
}

#[test]
fn a_local_sink_keeps_rc_notifications_and_generation_local() {
    struct LocalSink(std::rc::Rc<std::cell::Cell<usize>>);
    impl LegacyUrlCompletionSink for LocalSink {
        fn accept(&self, _origin: &InputOrigin<'_>, _id: &str) -> LegacyUrlAcceptTransition {
            LegacyUrlAcceptTransition::Missing
        }
        fn consume(&self, _completion: &LegacyUrlCompletion<'_>) -> LegacyUrlConsumeTransition {
            LegacyUrlConsumeTransition::Missing
        }
        fn publish(&self, _payload: String) {
            self.0.set(self.0.get() + 1);
        }
    }
    let notifications = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut local = McpRuntime::new(Capabilities::default());
    local.set_legacy_url_completion_sink(Some(Box::new(LocalSink(notifications.clone()))));
    let generation = local.legacy_url_generation();
    local.sink().unwrap().publish("completed".into());
    assert_eq!(notifications.get(), 1);
    assert_eq!(std::rc::Rc::strong_count(&notifications), 2);
    local.set_legacy_url_completion_sink(Some(Box::new(LocalSink(notifications.clone()))));
    assert_eq!(local.legacy_url_generation(), generation);
    local.sink().unwrap().publish("completed again".into());
    assert_eq!(notifications.get(), 2);
    drop(local);
    assert_eq!(std::rc::Rc::strong_count(&notifications), 1);
}
