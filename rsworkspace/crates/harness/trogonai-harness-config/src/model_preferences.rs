//! Which model a person prefers for each route.

use trogonai_harness_types::{NameKey, ProviderId};

use crate::settings_model::SettingsModel;

mod constants;
pub use constants::MAX_PREFERENCES;

/// A settings file named more providers than this limit allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a settings file named more providers than the limit allows")]
pub struct TooManyModelPreferencesError;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    provider: NameKey,
    model: SettingsModel,
}

/// One optional model per provider name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelPreferences {
    entries: Vec<Entry>,
}

impl ModelPreferences {
    /// Nothing stated for any route.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What `provider` holds, if anything.
    #[must_use]
    pub fn get(&self, provider: ProviderId) -> Option<&SettingsModel> {
        self.get_name(provider.label())
    }

    fn get_name(&self, name: &str) -> Option<&SettingsModel> {
        self.entries
            .iter()
            .find(|entry| entry.provider.eql_name(name))
            .map(|entry| &entry.model)
    }

    /// Replaces what `provider` holds.
    ///
    /// # Errors
    ///
    /// [`TooManyModelPreferencesError`] when a new name would exceed [`MAX_PREFERENCES`].
    pub fn set(&mut self, provider: ProviderId, model: SettingsModel) -> Result<(), TooManyModelPreferencesError> {
        for entry in &mut self.entries {
            if entry.provider.eql_provider(provider) {
                entry.model = model;
                return Ok(());
            }
        }
        if self.entries.len() >= MAX_PREFERENCES {
            return Err(TooManyModelPreferencesError);
        }
        self.entries.push(Entry {
            provider: NameKey::from_provider(provider),
            model,
        });
        Ok(())
    }

    /// Takes what `provider` holds, leaving nothing there.
    pub fn take(&mut self, provider: ProviderId) -> Option<SettingsModel> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.provider.eql_provider(provider))?;
        Some(self.entries.remove(index).model)
    }

    /// Keeps what `incoming` stated and drops the rest.
    ///
    /// # Errors
    ///
    /// [`TooManyModelPreferencesError`] when the merge would exceed [`MAX_PREFERENCES`].
    pub fn merge(&mut self, incoming: Self) -> Result<(), TooManyModelPreferencesError> {
        let additional = incoming
            .entries
            .iter()
            .filter(|entry| self.get_name(entry.provider.label()).is_none())
            .count();
        if additional > MAX_PREFERENCES.saturating_sub(self.entries.len()) {
            return Err(TooManyModelPreferencesError);
        }
        self.entries.reserve(additional);
        for entry in incoming.entries {
            if let Some(existing) = self
                .entries
                .iter_mut()
                .find(|current| current.provider.eql_name(entry.provider.label()))
            {
                existing.model = entry.model;
            } else {
                self.entries.push(entry);
            }
        }
        Ok(())
    }

    /// How many routes have a model.
    #[must_use]
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// Whether nobody stated a model for any route.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Each provider name paired with the model it holds.
    pub fn iter(&self) -> impl Iterator<Item = (NameKey, &SettingsModel)> {
        self.entries.iter().map(|entry| (entry.provider, &entry.model))
    }
}

#[cfg(test)]
mod tests;
