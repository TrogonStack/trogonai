/// Whether this client may request seal grants, or only open grants.
///
/// Subject publish permissions and issuer grants are independent of this
/// flag; the client still refuses a seal call when configured as open-only
/// so a miswired writer cannot spend a seal unit by accident.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JournalLeasePermission {
    /// May request both `seal` and `open` on the pinned journal store.
    Writer,
    /// May request `open` only.
    OpenOnly,
}

impl JournalLeasePermission {
    pub const fn allows_seal(self) -> bool {
        matches!(self, Self::Writer)
    }
}
