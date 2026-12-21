mod constants;

use serde::{Deserialize, Serialize};

use super::ConsoleError;

use constants::{DEFAULT, MAX_PROFILES};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    slot: String,
    pub(super) label: String,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
}

impl Profile {
    pub(super) fn slot(&self) -> &str {
        &self.slot
    }

    pub(super) fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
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

fn valid_label(label: &str) -> bool {
    !label.is_empty() && label.len() <= 256 && label.trim() == label && !label.chars().any(char::is_control)
}

impl Profiles {
    pub(super) fn new(label: String, mut additional: Vec<Profile>) -> Result<Self, ConsoleError> {
        additional.insert(
            0,
            Profile {
                slot: DEFAULT.to_owned(),
                label,
                provider: None,
            },
        );
        let mut profiles = Self(Vec::new());
        profiles.extend(None, additional)?;
        Ok(profiles)
    }

    pub(super) fn name_primary(&mut self, name: &str) -> Result<(), ConsoleError> {
        if !valid_label(name) || self.0.iter().any(|p| p.provider.is_some()) {
            return Err(ConsoleError::Configuration);
        }
        for profile in &mut self.0 {
            profile.provider = Some(name.to_owned());
        }
        Ok(())
    }

    pub(super) fn add_provider(&mut self, name: &str, accounts: Vec<Profile>) -> Result<(), ConsoleError> {
        if !valid_label(name)
            || self
                .0
                .iter()
                .any(|p| p.provider().is_none_or(|other| other.eq_ignore_ascii_case(name)))
        {
            return Err(ConsoleError::Configuration);
        }
        self.extend(Some(name), accounts)
    }

    fn extend(&mut self, provider: Option<&str>, mut accounts: Vec<Profile>) -> Result<(), ConsoleError> {
        if accounts.is_empty() || self.0.len() + accounts.len() > MAX_PROFILES {
            return Err(ConsoleError::Configuration);
        }
        for (index, account) in accounts.iter().enumerate() {
            let slot = account.slot.as_bytes();
            if slot.len() > 48
                || !slot.first().is_some_and(u8::is_ascii_lowercase)
                || !slot
                    .iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
                || !valid_label(&account.label)
                || self.select(Some(&account.slot)).is_some()
                || accounts[..index]
                    .iter()
                    .any(|p| p.slot == account.slot || p.label.eq_ignore_ascii_case(&account.label))
            {
                return Err(ConsoleError::Configuration);
            }
        }
        for profile in &mut accounts {
            profile.provider = provider.map(str::to_owned);
        }
        self.0.extend(accounts);
        Ok(())
    }

    pub(super) fn select(&self, slot: Option<&str>) -> Option<&Profile> {
        self.0.iter().find(|p| p.slot == slot.unwrap_or(DEFAULT))
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Profile> {
        self.0.iter()
    }
}
