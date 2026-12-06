use twilight_model::id::Id;

use super::{Place, addressed, place};
use crate::test_message::constants::{BOT, DM_CHANNEL, GUILD_CHANNEL, USER};
use crate::test_message::{Shape, plain};
use trogon_channel::{SafeToken, ThreadRef};

const DM: Shape = Shape {
    guild: false,
    author_is_bot: false,
    mentions_bot: false,
};

fn guild(mentions_bot: bool) -> Shape {
    Shape {
        guild: true,
        author_is_bot: false,
        mentions_bot,
    }
}

#[test]
fn a_direct_message_or_a_mention_speaks_to_the_bot_and_a_bot_never_does() {
    let bot = Id::new(BOT);
    assert!(addressed(&plain(DM), bot));
    assert!(addressed(&plain(guild(true)), bot));
    assert!(
        !addressed(&plain(guild(false)), bot),
        "a guild line not meant for the bot"
    );
    let from_a_bot = Shape {
        author_is_bot: true,
        ..DM
    };
    assert!(!addressed(&plain(from_a_bot), bot));
}

#[test]
fn a_dm_is_its_author_a_channel_itself_and_a_thread_its_parent() {
    assert_eq!(
        place(&plain(DM), None),
        Place {
            peer: SafeToken::from(USER),
            thread: None
        },
        "a DM channel's own id would recognize no seeded user"
    );
    assert_eq!(
        place(&plain(guild(true)), None),
        Place {
            peer: SafeToken::from(GUILD_CHANNEL),
            thread: None
        }
    );
    assert_eq!(
        place(&plain(guild(true)), Some(Id::new(6001))),
        Place {
            peer: SafeToken::from(6001_u64),
            thread: Some(ThreadRef::from(GUILD_CHANNEL)),
        }
    );
    assert_ne!(DM_CHANNEL, USER);
}
