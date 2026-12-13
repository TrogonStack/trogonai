use crate::{Store, attachment_imports::AttachmentImports, schedules::Schedules, watchers::Watchers};

/// Every reactor and aggregate holds a `Store`, and an async fn keeps a copy of each one it holds
/// across an await in its future and its poll frame. A `Store` that inlines its NATS handles is
/// over 20 KB, and startup's poll frame grew past 500 KB from those copies.
#[test]
fn a_store_clone_does_not_copy_its_nats_handles() {
    assert!(size_of::<Store>() <= 128, "Store is {} bytes", size_of::<Store>());
}

#[test]
fn the_reactors_stay_small_enough_to_hold_across_awaits() {
    for (name, size) in [
        ("Watchers", size_of::<Watchers>()),
        ("Schedules", size_of::<Schedules>()),
        ("AttachmentImports", size_of::<AttachmentImports>()),
    ] {
        assert!(size <= 16 * 1024, "{name} is {size} bytes");
    }
}
