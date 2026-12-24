use super::ProcessManager;
use crate::{
    Store, attachment_imports::AttachmentImports, keyed_streams::KeyedStreams, schedules::Schedules,
    subject_journal::Journal, watchers::Watchers,
};

/// An async fn keeps a copy of everything it holds across an await in its future and its poll
/// frame, and one inlined NATS stream or bucket handle is over 1 KB. A `Store` that inlined its
/// handles was over 20 KB and grew startup's poll frame past 500 KB.
#[test]
fn types_that_share_their_nats_handles_stay_small() {
    for (name, size, cap) in [
        ("Store", size_of::<Store>(), 128),
        ("KeyedStreams", size_of::<KeyedStreams>(), 64),
        ("Journal", size_of::<Journal>(), 64),
        ("ProcessManager", size_of::<ProcessManager>(), 192),
        ("Watchers", size_of::<Watchers>(), 512),
        ("Schedules", size_of::<Schedules>(), 512),
        ("AttachmentImports", size_of::<AttachmentImports>(), 512),
    ] {
        assert!(size <= cap, "{name} is {size} bytes, over its {cap} byte cap");
    }
}
