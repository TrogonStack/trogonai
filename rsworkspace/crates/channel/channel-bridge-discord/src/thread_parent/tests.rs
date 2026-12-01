use super::is_thread;
use twilight_model::channel::ChannelType;

#[test]
fn only_the_three_thread_kinds_are_threads() {
    for kind in [
        ChannelType::PublicThread,
        ChannelType::PrivateThread,
        ChannelType::AnnouncementThread,
    ] {
        assert!(is_thread(kind), "{kind:?}");
    }
    for kind in [ChannelType::GuildText, ChannelType::Private, ChannelType::GuildForum] {
        assert!(!is_thread(kind), "{kind:?}");
    }
}
