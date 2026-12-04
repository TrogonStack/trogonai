#[cfg(test)]
mod tests;

use crate::endpoint::Endpoint;
use crate::thread_ref::ThreadRef;

/// What a conversation is bound to: an endpoint, or one thread within it.
///
/// The endpoint alone stays the unit of identity and access (who is speaking,
/// whether they may); this is the unit of conversation. A chat without
/// threads is one conversation, keyed exactly as its endpoint always was, so
/// adding threads changes nothing stored for the platforms that have none.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConversationKey {
    endpoint: Endpoint,
    thread: Option<ThreadRef>,
}

impl ConversationKey {
    pub fn new(endpoint: Endpoint, thread: Option<ThreadRef>) -> Self {
        Self { endpoint, thread }
    }

    /// A chat's own conversation, on a platform or in a chat without threads.
    pub fn chat(endpoint: &Endpoint) -> Self {
        Self::new(endpoint.clone(), None)
    }

    /// Whether this is a thread's conversation rather than a chat's own.
    pub fn is_thread(&self) -> bool {
        self.thread.is_some()
    }

    /// Whether a binding KV key is a thread's: an endpoint's three tokens plus
    /// the thread's, where a chat's own is the endpoint's alone. Tokens hold
    /// no dots, so counting them reads the key back.
    pub fn is_thread_kv_key(key: &str) -> bool {
        key.split('.').count() == 4
    }

    /// The binding's KV key: the endpoint's own key, followed by the thread
    /// when there is one.
    pub fn kv_key(&self) -> String {
        match &self.thread {
            Some(thread) => format!("{}.{thread}", self.endpoint.kv_key()),
            None => self.endpoint.kv_key(),
        }
    }
}

impl std::fmt::Display for ConversationKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.kv_key())
    }
}
