//! The list of models a person is shown, and why it might be shorter than theirs.
//!
//! The part that matters is the explanation. A catalog fetched without a
//! credential is a shorter list, and a shorter list that does not say it is
//! short reads as everything the account has. Which sentence is shown depends on
//! what stopped the credential from being used, because "sign in" and "pick a
//! team" and "your key was rejected" are three different things for a person to
//! do next.

use std::fmt::Write as _;

use serde::Serialize;
use trogonai_harness_auth::{self, CatalogPublicOnlyReason};
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{ModelId, OutputFormat};

use crate::model_catalog::AccessMetadata;

mod constants;
use constants::WRITE_CANNOT_FAIL;

/// The route name shown beside each model id, matching upstream
/// `providerDisplayName`.
fn provider_display_name(provider: &ProviderId) -> &str {
    trogonai_harness_auth::provider_catalog::label(provider)
}

/// Catalog details tied to a stable model identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDetail {
    id: ModelId,
    name: Option<crate::model_catalog::ModelDisplayName>,
    capabilities: crate::capabilities::Capabilities,
}

impl ModelDetail {
    /// Uses the same catalog merge that supplies session controls.
    #[must_use]
    pub fn from_catalog_entry(entry: &crate::model_catalog::CatalogEntry) -> Self {
        Self {
            id: entry.id.clone(),
            name: entry.name.clone(),
            capabilities: crate::capabilities::Capabilities::resolve(
                entry.id.as_str(),
                Some(&entry.gateway_metadata()),
            ),
        }
    }

    fn render(&self, provider: ProviderId) -> ModelDetailJson<'_> {
        let efforts = match self.capabilities.reasoning() {
            crate::capabilities::Reasoning::Selectable(levels) => levels
                .levels()
                .iter()
                .filter(|effort| !effort.is_default())
                .map(|effort| effort.label())
                .collect(),
            _ => Vec::new(),
        };
        ModelDetailJson {
            name: self.name.as_ref(),
            efforts,
            fast: self.capabilities.features().fast_mode,
            ultrafast: crate::premium_latency::admit(
                trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast,
                provider,
                self.id.as_str(),
                self.capabilities.features().premium_latency,
                &trogonai_harness_types::ProviderRouting::gateway_default(),
            )
            .is_ok(),
        }
    }
}

#[derive(Debug, Serialize)]
struct ModelDetailJson<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a crate::model_catalog::ModelDisplayName>,
    efforts: Vec<&'a str>,
    fast: bool,
    ultrafast: bool,
}

/// A catalog listing, ready to be rendered.
///
/// The ids are borrowed: a listing is rendered where it is taken, and copying
/// the catalog to describe it would let the description outlive it.
#[derive(Debug, Clone, Copy)]
pub struct ModelListSnapshot<'a> {
    ids: &'a [ModelId],
    details: &'a [ModelDetail],
    provider: ProviderId,
    limit: Option<usize>,
    access: AccessMetadata,
}

impl<'a> ModelListSnapshot<'a> {
    /// A listing of every model in the catalog, as it was fetched.
    #[must_use]
    pub const fn new(ids: &'a [ModelId], access: AccessMetadata) -> Self {
        Self {
            ids,
            details: &[],
            provider: ProviderId::Gateway,
            limit: None,
            access,
        }
    }

    /// Names which route's catalog this listing came from.
    #[must_use]
    pub const fn with_provider(mut self, provider: ProviderId) -> Self {
        self.provider = provider;
        self
    }

    /// Attaches details only when every stable id matches the listing.
    #[must_use]
    pub fn with_details(mut self, details: &'a [ModelDetail]) -> Self {
        if self.ids.len() == details.len() && self.ids.iter().zip(details).all(|(id, detail)| *id == detail.id) {
            self.details = details;
        }
        self
    }

    /// Shows at most this many, and counts the rest.
    ///
    /// The count above the list stays the full one, because a person deciding
    /// whether to widen the limit needs to know what it is hiding.
    #[must_use]
    pub const fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Renders whichever way the caller asked for.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The `[models]`-prefixed lines a command prints.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        if self.ids.is_empty() {
            writeln!(
                out,
                "[models] no models returned by {}",
                self.empty_catalog_provider_name()
            )
            .expect(WRITE_CANNOT_FAIL);
            if let Some(explanation) = self.catalog_explanation() {
                writeln!(out, "[models] {explanation}").expect(WRITE_CANNOT_FAIL);
            }
            return out;
        }

        writeln!(out, "[models] {} available", self.ids.len()).expect(WRITE_CANNOT_FAIL);
        let shown = self.shown_count();
        for id in &self.ids[..shown] {
            if self.provider == ProviderId::Gateway {
                writeln!(out, " - {}", id.as_str()).expect(WRITE_CANNOT_FAIL);
            } else {
                writeln!(out, " - {} · {}", id.as_str(), provider_display_name(&self.provider))
                    .expect(WRITE_CANNOT_FAIL);
            }
        }
        if self.ids.len() > shown {
            writeln!(out, " ... and {} more", self.ids.len() - shown).expect(WRITE_CANNOT_FAIL);
        }
        if let Some(explanation) = self.catalog_explanation() {
            writeln!(out, "[models] {explanation}").expect(WRITE_CANNOT_FAIL);
        }
        out
    }

    /// The same listing inside a panel, where the prefix would be noise.
    #[must_use]
    pub fn render_interactive_body(&self) -> String {
        let mut out = String::new();
        if self.ids.is_empty() {
            write!(out, "no models returned by {}", self.empty_catalog_provider_name()).expect(WRITE_CANNOT_FAIL);
            if let Some(explanation) = self.catalog_explanation() {
                write!(out, "\n{explanation}").expect(WRITE_CANNOT_FAIL);
            }
            return out;
        }

        write!(out, "{} available", self.ids.len()).expect(WRITE_CANNOT_FAIL);
        let shown = self.shown_count();
        for id in &self.ids[..shown] {
            if self.provider == ProviderId::Gateway {
                write!(out, "\n - {}", id.as_str()).expect(WRITE_CANNOT_FAIL);
            } else {
                write!(out, "\n - {} · {}", id.as_str(), provider_display_name(&self.provider))
                    .expect(WRITE_CANNOT_FAIL);
            }
        }
        if self.ids.len() > shown {
            write!(out, "\n ... and {} more", self.ids.len() - shown).expect(WRITE_CANNOT_FAIL);
        }
        if let Some(explanation) = self.catalog_explanation() {
            write!(out, "\n{explanation}").expect(WRITE_CANNOT_FAIL);
        }
        out
    }

    /// `ids` holds only what is shown, while `count` holds everything, so a
    /// script that reads the array and a person who reads the count are looking
    /// at the same two numbers rather than at one number twice.
    #[must_use]
    pub fn render_json(&self) -> String {
        let shown = self.shown_count();
        let ids: Vec<&str> = self.ids[..shown].iter().map(ModelId::as_str).collect();
        let has_details = !self.ids.is_empty() && self.details.len() == self.ids.len();
        let models = (self.provider != ProviderId::Gateway || has_details).then(|| {
            let source = (self.provider != ProviderId::Gateway).then(|| provider_display_name(&self.provider));
            ids.iter()
                .enumerate()
                .map(|(index, id)| ModelEntry {
                    id,
                    source,
                    detail: has_details.then(|| self.details[index].render(self.provider)),
                })
                .collect::<Vec<_>>()
        });
        let document = ModelListJson {
            kind: "models",
            count: self.ids.len(),
            shown_count: shown,
            more_count: self.ids.len() - shown,
            private_models_hidden: self.access.private_models_may_be_hidden,
            ids,
            models,
        };
        serde_json::to_string(&document).expect("a listing of names and counts serializes")
    }

    /// How many of the ids are listed rather than counted.
    fn shown_count(&self) -> usize {
        self.limit.map_or(self.ids.len(), |limit| self.ids.len().min(limit))
    }

    /// What to call the route when its catalog came back empty.
    fn empty_catalog_provider_name(&self) -> &str {
        match self.provider {
            ProviderId::Gateway => "gateway",
            _ => provider_display_name(&self.provider),
        }
    }

    /// What to tell a person whose private models are not in this list.
    ///
    /// Nothing, when none are hidden. A catalog that is complete does not need
    /// a sentence explaining that it is, and printing one every time is how a
    /// person learns to stop reading them.
    fn catalog_explanation(&self) -> Option<&'static str> {
        if !self.access.private_models_may_be_hidden {
            return None;
        }
        Some(match self.access.public_only_reason {
            None => "Using the public model catalog.",
            Some(CatalogPublicOnlyReason::NoCredential) => {
                "Using the public model catalog; sign in with Vercel or use an AI Gateway API key for team-private models."
            }
            Some(CatalogPublicOnlyReason::TrogonaiLoginTeamRequired) => {
                "Choose a Vercel team to load its private models."
            }
            Some(CatalogPublicOnlyReason::TrogonaiLoginRefreshRequired) => {
                "Vercel sign-in must refresh before team-private models can load."
            }
            Some(CatalogPublicOnlyReason::CredentialRefreshRequired) => {
                "Sign-in must refresh before private models can load."
            }
            Some(CatalogPublicOnlyReason::CredentialRefreshFailed) => {
                "Vercel sign-in refresh failed; using the public model catalog."
            }
            Some(CatalogPublicOnlyReason::AuthenticatedCredentialRejected) => {
                "Your Gateway credential was rejected; using the public model catalog."
            }
            Some(CatalogPublicOnlyReason::ChatgptSubscription) => {
                "Using the public model catalog; ChatGPT subscription credentials do not load private Gateway models."
            }
            Some(CatalogPublicOnlyReason::GrokSubscription) => {
                "Using the public model catalog; Grok subscription credentials do not load private Gateway models."
            }
        })
    }
}

/// The listing as a script reads it.
#[derive(Debug, Serialize)]
struct ModelListJson<'a> {
    /// Which snapshot this is.
    kind: &'static str,
    /// How many models the catalog holds.
    count: usize,
    /// How many of them are in `ids`.
    shown_count: usize,
    /// How many were left out by the limit.
    more_count: usize,
    /// Whether the catalog may be missing models this account can use.
    private_models_hidden: bool,
    /// The models that are shown.
    ids: Vec<&'a str>,
    /// Each model with its route, when the listing is not from the gateway.
    #[serde(skip_serializing_if = "Option::is_none")]
    models: Option<Vec<ModelEntry<'a>>>,
}

#[derive(Debug, Serialize)]
struct ModelEntry<'a> {
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    detail: Option<ModelDetailJson<'a>>,
}

#[cfg(test)]
mod tests;
