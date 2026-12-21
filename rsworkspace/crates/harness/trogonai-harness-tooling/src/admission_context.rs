//! The values an ordinary call is admitted with, kept apart from the rungs
//! that use them so the reviewer and the ladder can each name the other.

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::auto_review::AutomaticReviewer;

use crate::registry::Registry;
use crate::run_command::CommandHost;

/// The reviewer an escalated call is put to, and what watches it.
pub struct AutomaticReview<'a> {
    /// The reviewer, or nothing at all when automatic review is off.
    pub reviewer: Option<&'a dyn AutomaticReviewer>,
    /// Where the three outcomes of a review are recorded.
    pub tracer: &'a Tracer,
}

/// Everything the ladder needs that does not come from the call itself.
pub struct OrdinaryAdmission<'a> {
    /// What the call's name is looked up in.
    pub registry: &'a Registry,
    /// What a command would be settled against.
    pub host: &'a CommandHost<'a>,
    /// The reviewer the last rung puts the call to.
    pub review: &'a AutomaticReview<'a>,
    /// The mode the session is running under.
    pub mode: PermissionMode,
    /// Whether the tool arrived over a protocol rather than being registered.
    pub dynamic: bool,
}
