//! Only the client-supplied prefix is expendable. The live turn stays intact.
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use trogonai_harness_agent::runtime_config::HistoryStrategy;
use trogonai_harness_text::StreamingEstimator;
use trogonai_harness_types::Message;

use crate::hosted::HostedPolicy;
use crate::prompt_seam::PromptHandles;

pub(super) struct ContextFit {
    budget: Option<usize>,
    removable: usize,
    omitted: AtomicUsize,
    recovery: Mutex<Recovery>,
}

#[derive(Default)]
enum Recovery {
    #[default]
    Unavailable,
    Opening(Vec<Message>),
    Approved(Vec<Message>),
}

fn tokens(value: &impl serde::Serialize) -> usize {
    let Ok(bytes) = serde_json::to_vec(value) else {
        return usize::MAX;
    };
    let mut estimator = StreamingEstimator::new();
    estimator.consume_bytes(&bytes);
    usize::try_from(estimator.estimate().value()).unwrap_or(usize::MAX)
}

impl ContextFit {
    pub(super) fn new<T>(handles: &PromptHandles<T>, history: &[Message]) -> Option<Self> {
        let connection = handles.connection.borrow();
        if !connection.hosted.as_ref()?.auto_fit_context {
            return None;
        }
        let settings = handles.session.settings();
        let capabilities = connection.available_capabilities(settings.provider, &settings.model);
        let budget = HistoryStrategy::Shed
            .high_water_tokens(&capabilities)
            .map(|limit| limit.saturating_sub(tokens(&connection.host_tools_manifest)));
        let removable = history
            .iter()
            .rposition(|message| !matches!(message, Message::User { .. }))
            .map_or(0, |last| last + 1);
        Some(Self {
            budget,
            removable,
            omitted: AtomicUsize::new(0),
            recovery: Mutex::default(),
        })
    }

    pub(super) fn omitted(&self) -> usize {
        self.omitted.load(Ordering::SeqCst)
    }

    fn remaining_messages(&self) -> Option<u32> {
        u32::try_from(self.removable.checked_sub(self.omitted())?).ok()
    }

    pub(super) fn fit(
        &self,
        history: &[Message],
        live: &[Message],
        policy: Option<&dyn HostedPolicy>,
    ) -> Option<usize> {
        let start = self.omitted();
        let Some(limit) = self.budget else { return Some(start) };
        let mut remaining = limit.saturating_sub(tokens(&live));
        if let Some(policy) = policy.filter(|_| start < self.removable) {
            let advised = policy.history_budget(u64::try_from(remaining).ok()?, self.remaining_messages()?)?;
            remaining = usize::try_from(advised).ok().filter(|budget| *budget <= remaining)?;
        }
        let mut keep = self.removable;
        for index in (start..history.len()).rev() {
            let Some(left) = remaining.checked_sub(tokens(&history[index])) else {
                break;
            };
            remaining = left;
            if index == start
                || (matches!(history[index], Message::User { .. })
                    && !matches!(history[index - 1], Message::User { .. }))
            {
                keep = index.min(keep);
            }
        }
        self.omitted.store(keep, Ordering::SeqCst);
        Some(keep)
    }

    pub(super) fn remember_opening(&self, assembled: &[Message]) {
        if self.omitted() < self.removable
            && let Ok(mut recovery) = self.recovery.lock()
        {
            *recovery = Recovery::Opening(assembled.to_vec());
        }
    }

    pub(super) fn take_opening(
        &self,
        requests: &crate::hosted::Requests,
        error: &trogonai_harness_contracts::ProviderError,
    ) -> Option<Vec<Message>> {
        let mut recovery = self.recovery.lock().ok()?;
        let Recovery::Opening(messages) = std::mem::take(&mut *recovery) else {
            return None;
        };
        if !requests.recover_overflow(error, self.remaining_messages()?) {
            return None;
        }
        self.omitted.store(self.removable, Ordering::SeqCst);
        Some(messages)
    }

    pub(super) fn approve(&self, messages: Vec<Message>) -> Option<()> {
        *self.recovery.lock().ok()? = Recovery::Approved(messages);
        Some(())
    }

    pub(super) fn take_approved(&self) -> Option<Vec<Message>> {
        let mut recovery = self.recovery.lock().ok()?;
        let Recovery::Approved(messages) = std::mem::take(&mut *recovery) else {
            return None;
        };
        Some(messages)
    }
}
