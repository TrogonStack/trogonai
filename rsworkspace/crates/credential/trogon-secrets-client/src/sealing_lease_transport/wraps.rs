use trogon_sealing::ShareWraps;

/// Lease-profile wrap bounds shared by Session and journal holders: one or two
/// shares, distinct KEK refs, and the published size ceilings.
pub(crate) fn share_wraps_within_lease_bounds(wraps: &ShareWraps) -> bool {
    let shares = wraps.as_slice();
    (1..=2).contains(&shares.len())
        && !matches!(shares, [a, b] if a.kek_ref() == b.kek_ref())
        && shares
            .iter()
            .all(|share| share.kek_ref().as_str().len() <= 4096 && share.wrapped_dek().as_bytes().len() <= 65_536)
}
