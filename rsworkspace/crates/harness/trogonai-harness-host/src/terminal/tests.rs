use std::sync::Mutex;

use super::*;

/// A title bar that remembers what it was told.
#[derive(Default)]
struct Recorded {
    model: Mutex<Option<ModelId>>,
    clears: Mutex<usize>,
}

impl TerminalTitle for Recorded {
    fn set_model(&self, model: &ModelId) {
        *self.model.lock().expect("not poisoned") = Some(model.clone());
    }

    fn clear(&self) {
        *self.clears.lock().expect("not poisoned") += 1;
    }
}

#[test]
fn the_title_carries_the_model_it_was_given_and_counts_its_clears() {
    let recorded = Recorded::default();
    let model = ModelId::new("rust/provider-model").expect("non-empty");

    recorded.set_model(&model);
    recorded.clear();

    assert_eq!(recorded.model.lock().expect("not poisoned").as_ref(), Some(&model));
    assert_eq!(*recorded.clears.lock().expect("not poisoned"), 1);
}

#[test]
fn a_host_with_no_title_bar_accepts_both_calls_and_does_nothing() {
    let model = ModelId::new("rust/provider-model").expect("non-empty");
    NoTerminalTitle.set_model(&model);
    NoTerminalTitle.clear();
}
