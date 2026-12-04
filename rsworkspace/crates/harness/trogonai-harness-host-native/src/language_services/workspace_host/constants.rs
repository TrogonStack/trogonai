/// The most bytes one read hands the guest.
pub(super) const MAX_READ_BYTES: usize = 1024 * 1024;

/// The most names one `entries` call hands the guest.
pub(super) const MAX_LISTED_ENTRIES: usize = 4096;
