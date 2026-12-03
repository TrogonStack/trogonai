use crate::thread::ThreadError;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Emoji(String);

impl Emoji {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<Emoji> for String {
    fn from(value: Emoji) -> Self {
        value.0
    }
}

impl TryFrom<String> for Emoji {
    type Error = ThreadError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let value = value.trim();
        let name = value.strip_prefix(':').unwrap_or(value);
        let name = name.strip_suffix(':').unwrap_or(name);
        if !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
        {
            let name = name.to_ascii_lowercase();
            return Ok(Self(reaction_alias(&name).map_or(name, str::to_owned)));
        }

        let bare = value.replace('\u{fe0f}', "");
        if bare == "?" {
            return Ok(Self("question".into()));
        }
        let emoji = emojis::get(value)
            .or_else(|| emojis::get(&bare))
            .ok_or(ThreadError::Invalid("emoji"))?;
        let name = match emoji.shortcode() {
            Some("laughing") => Some("laugh"),
            Some("heavy_check_mark") => Some("check"),
            Some("heavy_multiplication_x") => Some("x"),
            Some("partying_face") => Some("party"),
            _ => catalog()
                .find(|(_, glyph)| *glyph == picker_glyph(emoji))
                .map(|(name, _)| name),
        };
        name.map(|name| Self(name.into())).ok_or(ThreadError::Invalid("emoji"))
    }
}

pub fn catalog() -> impl Iterator<Item = (&'static str, &'static str)> {
    PICKER_IDS
        .iter()
        .filter_map(|&id| emojis::get_by_shortcode(picker_shortcode(id)).map(|emoji| (id, picker_glyph(emoji))))
}

fn picker_glyph(emoji: &emojis::Emoji) -> &str {
    emoji.as_str().trim_end_matches('\u{fe0f}')
}

// Keep reaction IDs stable when the glyph catalog uses different shortcodes.
fn picker_shortcode(id: &str) -> &str {
    match id {
        "thumbs_up" => "+1",
        "thumbs_down" => "-1",
        "point_up" => "point_up_2",
        "smile" => "blush",
        "laugh" => "joy",
        "sad" => "cry",
        "cry" => "sob",
        "love_eyes" => "heart_eyes",
        "cool" => "sunglasses",
        "surprised" => "open_mouth",
        "neutral" => "neutral_face",
        "sick" => "nauseated_face",
        "mind_blown" => "exploding_head",
        "grimace" => "grimacing",
        "rolling_eyes" => "roll_eyes",
        "hug" => "hugs",
        "zany" => "zany_face",
        "blue_circle" => "large_blue_circle",
        "check" => "white_check_mark",
        "stop" => "stop_sign",
        "info" => "information_source",
        "lightning" => "zap",
        "party" => "tada",
        "confetti" => "confetti_ball",
        "medal" => "1st_place_medal",
        "lightbulb" => "bulb",
        "pin" => "pushpin",
        "calendar" => "date",
        "clock" => "clock1",
        "hourglass" => "hourglass_flowing_sand",
        "megaphone" => "loudspeaker",
        "speech_bubble" => "speech_balloon",
        "inbox" => "inbox_tray",
        "outbox" => "outbox_tray",
        "folder" => "file_folder",
        "file" => "page_facing_up",
        "chart_up" => "chart_with_upwards_trend",
        "chart_down" => "chart_with_downwards_trend",
        "refresh" => "arrows_counterclockwise",
        "sun" => "sunny",
        "rain" => "cloud_with_rain",
        "snow" => "snowflake",
        id => id,
    }
}

fn reaction_alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "+1" | "thumbsup" => "thumbs_up",
        "-1" | "thumbsdown" => "thumbs_down",
        "slightly_smiling_face" => "smile",
        "laughing" | "satisfied" | "joy" => "laugh",
        "thinking_face" => "thinking",
        "white_frowning_face" => "sad",
        "sob" => "cry",
        "heart_eyes" => "love_eyes",
        "sunglasses" => "cool",
        "open_mouth" => "surprised",
        "neutral_face" => "neutral",
        "nauseated_face" => "sick",
        "exploding_head" => "mind_blown",
        "grimacing" => "grimace",
        "hugging_face" => "hug",
        "zany_face" => "zany",
        "white_check_mark" | "heavy_check_mark" => "check",
        "heavy_multiplication_x" => "x",
        "octagonal_sign" => "stop",
        "information_source" => "info",
        "zap" => "lightning",
        "large_green_circle" => "green_circle",
        "large_yellow_circle" => "yellow_circle",
        "large_blue_circle" => "blue_circle",
        "tada" | "partying_face" => "party",
        "confetti_ball" => "confetti",
        "first_place_medal" => "medal",
        "bulb" => "lightbulb",
        "pushpin" => "pin",
        "clock1" => "clock",
        "mega" => "megaphone",
        "speech_balloon" => "speech_bubble",
        "inbox_tray" => "inbox",
        "outbox_tray" => "outbox",
        "file_folder" => "folder",
        "page_facing_up" => "file",
        "chart_with_upwards_trend" => "chart_up",
        "chart_with_downwards_trend" => "chart_down",
        "arrows_counterclockwise" => "refresh",
        "sunny" => "sun",
        "rain_cloud" => "rain",
        "snowflake" => "snow",
        _ => return None,
    })
}

const PICKER_IDS: &[&str] = &[
    "thumbs_up",
    "thumbs_down",
    "heart",
    "smile",
    "laugh",
    "check",
    "eyes",
    "clap",
    "party",
    "rocket",
    "100",
    "angry",
    "arrow_down",
    "arrow_left",
    "arrow_right",
    "arrow_up",
    "balloon",
    "beer",
    "bell",
    "black_circle",
    "blue_circle",
    "boom",
    "bug",
    "calendar",
    "chart_down",
    "chart_up",
    "clipboard",
    "clock",
    "cloud",
    "coffee",
    "confetti",
    "confused",
    "cool",
    "cry",
    "email",
    "exclamation",
    "facepalm",
    "file",
    "fire",
    "folder",
    "gear",
    "gift",
    "green_circle",
    "grimace",
    "hammer",
    "hourglass",
    "hug",
    "inbox",
    "info",
    "key",
    "lightbulb",
    "lightning",
    "link",
    "lock",
    "love_eyes",
    "medal",
    "megaphone",
    "memo",
    "mind_blown",
    "muscle",
    "neutral",
    "ok_hand",
    "outbox",
    "package",
    "pin",
    "pizza",
    "point_down",
    "point_left",
    "point_right",
    "point_up",
    "pray",
    "question",
    "rain",
    "rainbow",
    "raised_hands",
    "red_circle",
    "refresh",
    "relieved",
    "rolling_eyes",
    "rotating_light",
    "sad",
    "ship",
    "shrug",
    "sick",
    "sleeping",
    "snow",
    "sparkles",
    "speech_bubble",
    "star",
    "stop",
    "sun",
    "surprised",
    "thinking",
    "trophy",
    "unlock",
    "warning",
    "wave",
    "white_circle",
    "wink",
    "worried",
    "wrench",
    "x",
    "yellow_circle",
    "zany",
];

#[cfg(test)]
mod tests {
    use super::{Emoji, PICKER_IDS, catalog};

    #[test]
    fn picker_glyphs_match_their_stored_reaction_ids() -> Result<(), crate::thread::ThreadError> {
        assert_eq!(catalog().count(), PICKER_IDS.len());
        for (id, glyph) in catalog() {
            assert_eq!(Emoji::try_from(glyph.to_owned())?.as_str(), id, "{glyph}");
            let unqualified = glyph.replace('\u{fe0f}', "");
            assert_eq!(Emoji::try_from(unqualified)?.as_str(), id, "{glyph}");
        }
        Ok(())
    }

    #[test]
    fn existing_aliases_and_custom_ids_keep_their_meaning() -> Result<(), crate::thread::ThreadError> {
        for (value, id) in [
            (" :+1: ", "thumbs_up"),
            ("❤\u{fe0f}", "heart"),
            ("✔\u{fe0f}", "check"),
            ("✖\u{fe0f}", "x"),
            ("😆", "laugh"),
            ("🥳", "party"),
            ("?", "question"),
            ("cry", "cry"),
            ("large_blue_circle", "blue_circle"),
            ("😢", "sad"),
            ("roll_eyes", "roll_eyes"),
            ("ship_it", "ship_it"),
        ] {
            assert_eq!(Emoji::try_from(value.to_owned())?.as_str(), id, "{value}");
        }
        assert!(Emoji::try_from("not a reaction".to_owned()).is_err());
        assert!(Emoji::try_from("🐈".to_owned()).is_err());
        Ok(())
    }
}
