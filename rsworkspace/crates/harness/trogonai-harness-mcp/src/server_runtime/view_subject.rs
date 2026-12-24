//! Who a view is taken for, and which tools are withheld from it.

/// Which published tools policy has revoked outright.
pub trait RevokedTools {
    /// Whether every way of calling this tool is denied.
    fn revoked(&self, prefixed_name: &str) -> bool;
}

/// Nothing is revoked.
///
/// This is the caller that holds no rules to apply, which is every caller in a
/// test and every surface that has not been given any.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NothingRevoked;

impl RevokedTools for NothingRevoked {
    fn revoked(&self, _prefixed_name: &str) -> bool {
        false
    }
}

/// Revokes exactly one tool, by its prefixed name.
#[cfg(test)]
pub(crate) struct Revoking(pub(crate) &'static str);

#[cfg(test)]
impl RevokedTools for Revoking {
    fn revoked(&self, prefixed_name: &str) -> bool {
        prefixed_name == self.0
    }
}

/// Who a view belongs to, and what they may see beyond tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Viewer<'view> {
    /// Who the authority belongs to.
    pub owner_id: &'view str,
    /// Who delegated it.
    pub parent_id: &'view str,
    /// Whether MCP features other than tools are visible at all.
    pub features_visible: bool,
}
