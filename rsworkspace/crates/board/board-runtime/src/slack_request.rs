use board_domain::{
    board::ChannelPath,
    thread::{ActorProfile, Content, SlackImportOrigin},
};

pub struct SlackRootImport<'a> {
    pub channel: &'a ChannelPath,
    pub key: &'a str,
    pub id: &'a str,
    pub external_thread: &'a str,
    pub actor_profile: &'a str,
    pub display: ActorProfile,
    pub content: Content,
    pub origin: Option<SlackImportOrigin>,
    pub no_sync: bool,
}

pub struct SlackTextEdit<'a> {
    pub key: &'a str,
    pub external_thread: &'a str,
    pub external_message: &'a str,
    pub actor_profile: &'a str,
    pub content: Content,
}
