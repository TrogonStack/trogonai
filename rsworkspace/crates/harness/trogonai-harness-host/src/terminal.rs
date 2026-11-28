//! The terminal's title bar.
//!
//! Whether a host can back a PTY at all is [`crate::TerminalSupport`]. This is
//! only the strip of text above the session.

use trogonai_harness_types::ModelId;

/// Sets what the terminal calls itself.
///
/// Mirrors `host.TerminalTitle`. Nothing here reports failure, and that is the
/// point: a title is metadata for the person watching, so a session that ends
/// because a terminal refused an escape sequence has traded something that
/// matters for something that does not.
pub trait TerminalTitle: Send + Sync {
    /// Announces the model now serving the session.
    ///
    /// Implementations own the framing and the escaping. A model id is a
    /// configured string, and a configured string is not an escape sequence
    /// until whoever writes it to a terminal makes it one.
    fn set_model(&self, model: &ModelId);

    /// Restores whatever the terminal called itself before.
    fn clear(&self);
}

/// A title setter for hosts with no title to set.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTerminalTitle;

impl TerminalTitle for NoTerminalTitle {
    fn set_model(&self, _model: &ModelId) {}

    fn clear(&self) {}
}

#[cfg(test)]
mod tests {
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
}
