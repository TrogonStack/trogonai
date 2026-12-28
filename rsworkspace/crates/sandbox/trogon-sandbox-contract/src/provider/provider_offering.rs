use serde::{Deserialize, Serialize};

use crate::{
    CreateSpec, ImageKind, IsolationTier, OciImageRef, OfferingActions, OfferingImage, OfferingLimits, OfferingNetwork,
    ProviderCapabilityProfile, ProviderKind, SandboxImage,
};

/// What a lease request targeting one provider can rely on.
///
/// A request can name a provider but not a worker, so every field holds for all live workers.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderOffering {
    pub display_name: String,
    pub isolation_tier: IsolationTier,
    pub image: OfferingImage,
    pub network: OfferingNetwork,
    pub limits: OfferingLimits,
    pub actions: OfferingActions,
    /// `null` when no default image is advertised or live workers need different values.
    #[serde(default)]
    pub create_spec: Option<CreateSpec>,
}

impl ProviderOffering {
    /// Merges the profiles of a provider's live workers, or `None` when there are none.
    pub fn merge<'a>(
        kind: ProviderKind,
        profiles: impl IntoIterator<Item = &'a ProviderCapabilityProfile>,
    ) -> Option<Self> {
        profiles
            .into_iter()
            .map(|profile| Self::from_profile(kind, profile))
            .reduce(Self::narrow)
    }

    fn from_profile(kind: ProviderKind, profile: &ProviderCapabilityProfile) -> Self {
        let isolation = &profile.isolation;
        let snapshot = &profile.snapshot;
        let placement = &profile.placement;
        // A template is a name in the provider's own terms, so it stays whole with no registry.
        let image = placement
            .template
            .as_ref()
            .map(|template| OciImageRef {
                registry: String::new(),
                repository: template.clone(),
                tag: None,
                digest: None,
            })
            .or_else(|| placement.guest_boot.as_ref().map(|boot| boot.image.clone()))
            .or_else(|| placement.default_image.as_deref().map(OciImageRef::parse_unqualified));
        Self {
            display_name: kind.display_name().to_owned(),
            isolation_tier: isolation.default_tier,
            image: OfferingImage {
                kinds: placement.image_kinds.clone(),
                default: image.as_ref().map(OciImageRef::allowlist_string),
            },
            create_spec: image.and_then(|reference| {
                CreateSpec::new(
                    kind,
                    profile,
                    SandboxImage::Registry {
                        reference,
                        pull_secret: None,
                    },
                )
            }),
            network: OfferingNetwork {
                deny_all: isolation.egress.deny_all.is_supported(),
                enforcement: isolation.egress_enforcement,
            },
            limits: OfferingLimits {
                max_lifetime_seconds: profile.lifecycle.max_lease_lifetime_seconds,
            },
            actions: OfferingActions {
                // Only a worker that says it boots an operating system image vouches for a shell.
                shell: placement
                    .image_kinds
                    .iter()
                    .any(|kind| matches!(kind, ImageKind::Container | ImageKind::ProviderImage)),
                files: isolation.supports_file_ops.is_supported(),
                terminal: isolation.supports_terminal.is_supported(),
                pause: profile.lifecycle.supports_pause_resume.is_supported(),
                // The broker captures a running lease, as an OCI artifact or a provider-native one.
                snapshot: snapshot.can_checkpoint_running.is_supported()
                    && (!snapshot.supported_artifact_types.is_empty()
                        || snapshot.supports_native_snapshots.is_supported()),
                expose_ports: isolation.supports_port_preview.is_supported() && profile.ingress.allows(1),
            },
        }
    }

    fn narrow(mut self, other: Self) -> Self {
        self.isolation_tier = self.isolation_tier.min(other.isolation_tier);
        if self.create_spec != other.create_spec {
            self.create_spec = None;
        }
        if other.image.kinds.is_empty() {
            self.image.kinds.clear();
        } else {
            self.image.kinds.retain(|kind| other.image.kinds.contains(kind));
        }
        if self.image.default != other.image.default {
            self.image.default = None;
        }
        self.network.deny_all &= other.network.deny_all;
        self.network.enforcement = self.network.enforcement.min(other.network.enforcement);
        self.limits.max_lifetime_seconds = self
            .limits
            .max_lifetime_seconds
            .into_iter()
            .chain(other.limits.max_lifetime_seconds)
            .min();
        let actions = &mut self.actions;
        actions.shell &= other.actions.shell;
        actions.files &= other.actions.files;
        actions.terminal &= other.actions.terminal;
        actions.pause &= other.actions.pause;
        actions.snapshot &= other.actions.snapshot;
        actions.expose_ports &= other.actions.expose_ports;
        self
    }
}

#[cfg(test)]
mod tests;
