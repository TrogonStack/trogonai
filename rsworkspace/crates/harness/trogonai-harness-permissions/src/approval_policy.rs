//! Host policy for narrowing an admitted permission decision.
//!
//! The permission ladder already decides whether a call may run. This seam lets a host inspect
//! an admitted decision and require a fresh revalidation or a human escalation for risky effects.
//! It is consulted only after admission, so it cannot turn a host refusal into an admission.

use trogonai_harness_contracts::{PermissionMode, ToolRisk};
use trogonai_harness_types::ToolName;

use crate::classification::Verdict;

/// What a host wants done with an already admitted permission decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalPolicyDecision {
    /// Keep the admission the ladder produced.
    Accept,
    /// Read the current rules, grants, session state, and exact authority again.
    Revalidate,
    /// Require a fresh human decision instead of relying on the admission.
    Escalate,
}

/// How the ladder admitted the call before the policy was consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalOrigin {
    /// A configured rule admitted the call.
    ConfiguredRule,
    /// A remembered session decision or session grant admitted the call.
    RememberedDecision,
    /// The unattended automatic mode admitted the call.
    AutomaticMode,
    /// An automatic reviewer admitted the call.
    AutomaticReview,
    /// A person allowed this one call.
    HumanOnce,
    /// A person allowed this call and later ones like it.
    HumanAlways,
    /// The host vouched for the call itself.
    HostAuthority,
    /// A built-in deterministic policy admitted the call.
    BuiltIn,
    /// Permission checks were disabled outright.
    Yolo,
    /// The admission source was not identifiable from the outcome.
    Unknown,
}

/// The admitted decision a host policy inspects.
#[derive(Debug, Clone, Copy)]
pub struct ApprovalContext<'a> {
    /// The tool the call names.
    pub tool_name: &'a ToolName,
    /// The tool's declared effect risk, when it is registered.
    pub tool_risk: Option<ToolRisk>,
    /// How the ladder admitted the call.
    pub origin: ApprovalOrigin,
    /// The permission mode that governed the admission.
    pub mode: PermissionMode,
    /// The automatic reviewer's verdict, when one was produced.
    pub review: Option<&'a Verdict>,
    /// Whether this decision already came from a revalidation.
    pub revalidated: bool,
}

/// Host policy for escalating or revalidating an admitted call.
///
/// Returning [`ApprovalPolicyDecision::Accept`] preserves the existing admission behavior. A policy
/// may only narrow an admitted call. It never sees a refusal and cannot override one.
pub trait ApprovalDecisionPolicy: Send + Sync {
    /// Chooses what to do with an admitted decision.
    fn decide(&self, _context: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        ApprovalPolicyDecision::Accept
    }
}

#[cfg(test)]
mod tests;
