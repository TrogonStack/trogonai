mod constants;

use serde::{Deserialize, Serialize};

use super::ConsoleError;

use constants::{DEFAULT, MAX_PROFILES};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    slot: String,
    pub(super) label: String,
}

impl Profile {
    pub(super) fn slot(&self) -> &str {
        &self.slot
    }

    pub(super) fn named_slot(&self) -> Option<&str> {
        (self.slot != DEFAULT).then_some(&self.slot)
    }

    pub(super) fn return_path(&self) -> String {
        let path = "/provider-settings?oauth=returned";
        match self.named_slot() {
            None => path.to_owned(),
            Some(slot) => format!("{path}&slot={slot}"),
        }
    }
}

#[derive(Serialize)]
#[serde(transparent)]
pub(super) struct Profiles(Vec<Profile>);

impl Profiles {
    pub(super) fn new(label: String, mut additional: Vec<Profile>) -> Result<Self, ConsoleError> {
        if additional.len() >= MAX_PROFILES {
            return Err(ConsoleError::Configuration);
        }
        additional.insert(
            0,
            Profile {
                slot: DEFAULT.to_owned(),
                label,
            },
        );
        for (index, account) in additional.iter().enumerate() {
            let slot = account.slot.as_bytes();
            let label = &account.label;
            if slot.len() > 48
                || !slot.first().is_some_and(u8::is_ascii_lowercase)
                || !slot
                    .iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
                || label.is_empty()
                || label.len() > 256
                || label.trim() != label
                || label.chars().any(char::is_control)
                || additional[..index]
                    .iter()
                    .any(|p| p.slot == account.slot || p.label.eq_ignore_ascii_case(label))
            {
                return Err(ConsoleError::Configuration);
            }
        }
        Ok(Self(additional))
    }

    pub(super) fn select(&self, slot: Option<&str>) -> Option<&Profile> {
        self.0.iter().find(|p| p.slot == slot.unwrap_or(DEFAULT))
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Profile> {
        self.0.iter()
    }
}
