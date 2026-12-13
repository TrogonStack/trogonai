//! Completed replies cross the selected session durability boundary before later effects.

use trogonai_harness_agent::runtime_deps::UsagePersistenceError;
use trogonai_harness_agent::session_spend::SessionTokens;
use trogonai_harness_session::event_log::Event;
use trogonai_harness_session::log::FailedTailDisposition;
use trogonai_harness_session::reply_usage::{ReplyUsage, ReplyUsageState};
use trogonai_harness_types::UnixMillis;

use crate::active_session::ActiveSessionState;
use crate::server::ServerHost;

impl ActiveSessionState {
    /// Records what each of several provider replies cost, in order, as
    /// replies of their own.
    pub(crate) async fn persist_provider_usage(
        &self,
        host: &ServerHost,
        replies: Vec<trogonai_harness_types::ProviderUsage>,
    ) -> Result<(), UsagePersistenceError> {
        for usage in replies {
            let id = trogonai_harness_session::event_log::EventIdentifier::generate(host.entropy.as_ref());
            self.persist_reply_usage(host, ReplyUsage { id, usage }).await?;
        }
        Ok(())
    }

    /// Counts a model call a tool made on the session's behalf, and keeps it
    /// to be saved by [`Self::persist_tool_usage`].
    pub(crate) fn count_tool_usage(&self, usage: trogonai_harness_types::ProviderUsage) {
        let usage = usage.without_charge();
        if let Some(tokens) = self.tokens_spent.get() {
            tokens.add(usage);
        }
        self.unsaved_tool_usage.borrow_mut().push(usage);
    }

    /// Saves the model calls tools made since the last save as replies of
    /// their own, so a resumed session starts from them too.
    pub(crate) async fn persist_tool_usage(&self, host: &ServerHost) -> Result<(), UsagePersistenceError> {
        let replies = std::mem::take(&mut *self.unsaved_tool_usage.borrow_mut());
        self.persist_provider_usage(host, replies).await
    }

    /// The session's token tally, seeded on first use from the reply usage
    /// the session already persisted.
    ///
    /// A connection serves one prompt of a session at a time, so the seed is
    /// read once; a second reader racing the first would read the same total.
    pub(crate) async fn tokens_spent(&self) -> &SessionTokens {
        if let Some(tokens) = self.tokens_spent.get() {
            return tokens;
        }
        let persisted = self.persisted_reply_usage().await;
        self.tokens_spent
            .get_or_init(|| SessionTokens::from_persisted(&persisted))
    }

    /// Every reply receipt the session persisted, read from whichever store
    /// the session writes its replies to.
    async fn persisted_reply_usage(&self) -> ReplyUsageState {
        if let Some(writable) = self.log.lock().await.as_ref() {
            return writable.state().reply_usage.clone();
        }
        if let Some(wasm) = self.wasm.borrow().as_ref() {
            return wasm.state.reply_usage.clone();
        }
        self.journal
            .state()
            .await
            .map(|state| state.reply_usage().clone())
            .unwrap_or_default()
    }

    pub(crate) async fn persist_reply_usage(
        &self,
        host: &ServerHost,
        reply: ReplyUsage,
    ) -> Result<(), UsagePersistenceError> {
        if self.journal.is_attached() {
            self.journal
                .record_reply_usage(reply.clone())
                .await
                .map_err(|_| UsagePersistenceError::Unavailable)?;
        }
        let mut log = self.log.lock().await;
        if let Some(writable) = log.as_mut() {
            let cancel = trogonai_harness_host::CancelToken::new();
            let mut session_host = host.session_host();
            session_host.cancel = &cancel;
            let now = UnixMillis::from_system_time(host.clock.now()).ok_or(UsagePersistenceError::Unavailable)?;
            writable
                .append_event(
                    Event::ReplyUsageRecorded(reply),
                    now,
                    FailedTailDisposition::RetryExpectedTail,
                    &host.log_options,
                    &session_host,
                )
                .await?;
        } else if self.wasm.borrow().is_some() {
            self.history_turn_committer
                .commit_reply_usage(self, host, &reply)
                .await
                .map_err(|_| UsagePersistenceError::Unavailable)?;
        }
        Ok(())
    }
}
