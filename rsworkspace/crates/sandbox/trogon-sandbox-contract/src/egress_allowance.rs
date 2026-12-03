use serde::{Deserialize, Serialize};

use crate::{AllowRange, DomainPattern};

/// What let an egress connection through.
///
/// `DomainRule` names the pattern of the first domain rule that matched, and `AllowRange` the range that allowed the
/// address. `AllowAll` is a policy that allows every destination, and `Decider` a destination no rule listed that the
/// lease's decider allowed.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EgressAllowance {
    DomainRule { domain: DomainPattern },
    AllowRange { range: AllowRange },
    AllowAll,
    Decider,
}
