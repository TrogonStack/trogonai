//! What one session has spent in tokens across all its turns, for its
//! `max_session_tokens` ceiling, and how a child session's spend is charged to
//! the sessions above it.
//!
//! Budgets are hierarchical: each reply a child accepts counts against the
//! child and against every session that started it, so a ceiling cannot be
//! escaped by delegating work.

use std::sync::atomic::{AtomicU64, Ordering};

use trogonai_harness_config::MaxSessionTokens;
use trogonai_harness_session::reply_usage::ReplyUsageState;
use trogonai_harness_types::ProviderUsage;

/// The tokens one session has spent across all its turns.
///
/// The turn loop adds each reply it accepts; the surface adds the model calls
/// a tool makes on the session's behalf; a [`SessionBudget`] below it adds the
/// replies its child sessions accept.
#[derive(Debug, Default)]
pub struct SessionTokens {
    spent: AtomicU64,
    /// The part of `spent` charged by child sessions in this process.
    from_children: AtomicU64,
}

impl SessionTokens {
    /// A tally starting from what the session already spent before this process saw it.
    #[must_use]
    pub const fn starting_at(spent: u64) -> Self {
        Self {
            spent: AtomicU64::new(spent),
            from_children: AtomicU64::new(0),
        }
    }

    /// A tally starting from every reply a reloaded or resumed session persisted.
    ///
    /// Tool spend is not persisted per reply, so a tool's own model calls from
    /// an earlier process are not part of the starting total.
    #[must_use]
    pub fn from_persisted(replies: &ReplyUsageState) -> Self {
        Self::starting_at(counted_tokens(replies.total()))
    }

    /// Tokens counted so far.
    #[must_use]
    pub fn spent(&self) -> u64 {
        self.spent.load(Ordering::Relaxed)
    }

    /// Tokens counted so far that child sessions spent.
    #[must_use]
    pub fn spent_by_children(&self) -> u64 {
        self.from_children.load(Ordering::Relaxed)
    }

    /// Counts one report.
    pub fn add(&self, usage: ProviderUsage) {
        saturating_add(&self.spent, counted_tokens(usage));
    }

    /// Counts one report a child session accepted.
    fn add_from_child(&self, usage: ProviderUsage) {
        let counted = counted_tokens(usage);
        saturating_add(&self.spent, counted);
        saturating_add(&self.from_children, counted);
    }
}

/// Adds `counted` to `total` without wrapping.
fn saturating_add(total: &AtomicU64, counted: u64) {
    // Only this one total is ordered here, so relaxed is enough.
    let mut current = total.load(Ordering::Relaxed);
    while let Err(seen) = total.compare_exchange_weak(
        current,
        current.saturating_add(counted),
        Ordering::Relaxed,
        Ordering::Relaxed,
    ) {
        current = seen;
    }
}

/// One session's tally held to its ceiling, under the budgets of the sessions
/// that started it.
///
/// A child's effective ceiling is the smaller of its own and what each
/// ancestor has left: it may be given a tighter limit than its parent, never a
/// looser one. Children draw from their ancestors' remaining budget with no
/// share set aside up front, and are checked before every model call.
#[derive(Debug, Clone, Copy)]
pub struct SessionBudget<'a> {
    tokens: &'a SessionTokens,
    ceiling: MaxSessionTokens,
    parent: Option<&'a SessionBudget<'a>>,
}

/// Which ceiling a session's budget reached first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CeilingReached {
    /// The session's own ceiling.
    Own {
        /// What the session spent, its children included.
        spent: u64,
        /// Its ceiling.
        ceiling: u64,
        /// Whether its own replies were under the ceiling, so that a child's
        /// spend is what reached it.
        inside_child: bool,
    },
    /// The ceiling of a session above it.
    Ancestor {
        /// What that session spent, its children included.
        spent: u64,
        /// Its ceiling.
        ceiling: u64,
    },
}

impl<'a> SessionBudget<'a> {
    /// `tokens` held to `ceiling`, under `parent` when the session was started by another.
    #[must_use]
    pub const fn new(
        tokens: &'a SessionTokens,
        ceiling: MaxSessionTokens,
        parent: Option<&'a SessionBudget<'a>>,
    ) -> Self {
        Self {
            tokens,
            ceiling,
            parent,
        }
    }

    /// The session's own tally.
    #[must_use]
    pub const fn tokens(&self) -> &'a SessionTokens {
        self.tokens
    }

    /// Counts one reply the session accepted, against it and every session above it.
    pub fn charge(&self, usage: ProviderUsage) {
        self.tokens.add(usage);
        let mut above = self.parent;
        while let Some(budget) = above {
            budget.tokens.add_from_child(usage);
            above = budget.parent;
        }
    }

    /// The ceiling this session or one above it has reached, when any has.
    ///
    /// The session's own ceiling is checked first, then each ancestor's from
    /// the nearest up.
    #[must_use]
    pub fn reached(&self) -> Option<CeilingReached> {
        let spent = self.tokens.spent();
        if !self.ceiling.allows_more(spent) {
            let own = spent.saturating_sub(self.tokens.spent_by_children());
            return Some(CeilingReached::Own {
                spent,
                ceiling: self.ceiling.count(),
                inside_child: self.ceiling.allows_more(own),
            });
        }
        let mut above = self.parent;
        while let Some(budget) = above {
            let spent = budget.tokens.spent();
            if !budget.ceiling.allows_more(spent) {
                return Some(CeilingReached::Ancestor {
                    spent,
                    ceiling: budget.ceiling.count(),
                });
            }
            above = budget.parent;
        }
        None
    }

    /// Whether the session may make another model call.
    #[must_use]
    pub fn allows_more(&self) -> bool {
        self.reached().is_none()
    }
}

/// The tokens a report counts: the input and output tokens the provider
/// reported, cached input included, since the runtime's input count holds it.
fn counted_tokens(usage: ProviderUsage) -> u64 {
    usage
        .input_tokens
        .unwrap_or(0)
        .saturating_add(usage.output_tokens.unwrap_or(0))
}

#[cfg(test)]
mod tests;
