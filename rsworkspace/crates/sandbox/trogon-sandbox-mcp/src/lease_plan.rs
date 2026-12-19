//! Turns the plain `sandbox_lease` input into a `LeaseRequest`: fills in the defaults, sets the tenant and lets the
//! contract check the result. The sandbox contract itself stays strict; the leniency lives here.

use serde::Serialize;
use serde_json::{Map, Value};
use trogon_sandbox_contract::{
    ImageKind, LeaseRequest, NetworkPolicy, OciImageRef, ProviderKind, SandboxImage, TenantId, WorkspaceSource,
};
use trogon_sandbox_protocol::subjects;

use crate::constants::{DEFAULT_LEASE_CPU_SECONDS, DEFAULT_LEASE_MEMORY_MIB, DEFAULT_LEASE_TTL_SECONDS};
use crate::fresh_hex::fresh_hex;
use crate::inputs::lease_inputs::LeaseInput;
use crate::tool_error::ToolError;

/// Refuses a `tenant` that is not the server's: the flag decides the tenant, the input may only repeat it.
pub(crate) fn check_tenant(input: &LeaseInput, tenant: &TenantId) -> Result<(), ToolError> {
    match &input.tenant {
        Some(given) if *given != tenant.to_string() => Err(ToolError::Rejected {
            field: "tenant",
            message: format!("this server serves tenant `{tenant}`, not `{given}`; leave `tenant` out"),
        }),
        _ => Ok(()),
    }
}

/// The providers the caller named, or `None` when the server has to pick them.
pub(crate) fn named_providers(input: &LeaseInput) -> Result<Option<Vec<ProviderKind>>, ToolError> {
    input
        .provider_pref
        .as_ref()
        .map(|names| {
            names
                .iter()
                .map(|name| subjects::parse_provider_kind(name).map_err(|e| ToolError::invalid("provider_pref", e)))
                .collect()
        })
        .transpose()
}

/// The request for `input` for `tenant`, with every input check done. `provider_pref` is left empty: the caller
/// sets it, after the checks, from `named_providers` or from the providers the broker has live.
pub(crate) fn build(input: LeaseInput, tenant: &TenantId) -> Result<LeaseRequest, ToolError> {
    let spec = spec(&input)?;
    let image_shorthand = input.image.is_some();
    let mut request = Map::new();
    request.insert("tenant".into(), encode(tenant)?);
    request.insert("provider_pref".into(), Value::Array(Vec::new()));
    request.insert("spec".into(), Value::Object(spec));
    request.insert(
        "ttl_seconds".into(),
        Value::from(input.ttl_seconds.unwrap_or(DEFAULT_LEASE_TTL_SECONDS)),
    );
    request.insert(
        "idempotency_key".into(),
        Value::from(input.idempotency_key.unwrap_or_else(|| format!("mcp-{}", fresh_hex()))),
    );
    request.insert("tags".into(), encode(&input.tags)?);
    let optional = [
        ("name", input.name.map(Value::from)),
        ("persistent", input.persistent.map(Value::from)),
        ("region", input.region.map(Value::from)),
        ("fallback_regions", input.fallback_regions.map(encode).transpose()?),
        ("isolation_tier", input.isolation_tier),
        ("host_imports", input.host_imports),
        ("required_capabilities", input.required_capabilities),
        ("native", input.native),
        ("operation_id", input.operation_id),
    ];
    request.extend(
        optional
            .into_iter()
            .filter_map(|(key, value)| Some((key.to_string(), value?))),
    );
    let mut request: LeaseRequest =
        serde_json::from_value(Value::Object(request)).map_err(|e| ToolError::invalid("lease request", e))?;
    if image_shorthand {
        // The shorthand takes an OCI image reference, so a broker can pass over workers that boot only Wasm components.
        request
            .required_capabilities
            .get_or_insert_default()
            .image_kind
            .get_or_insert(ImageKind::Container);
    }
    Ok(request)
}

/// The `SandboxSpec` object: the caller's `spec` over the defaults, with the top-level shorthands folded in.
fn spec(input: &LeaseInput) -> Result<Map<String, Value>, ToolError> {
    let mut spec = input.spec.clone().unwrap_or_default();
    if let Some(providers) = &input.provider_pref
        && providers
            .iter()
            .any(|name| name == subjects::provider_token(ProviderKind::Virtax))
    {
        if providers.len() != 1 {
            return Err(ToolError::Rejected {
                field: "provider_pref",
                message: "request virtax as the sole provider".into(),
            });
        }
        let network = spec.entry("network_policy").or_insert(encode(NetworkPolicy::DenyAll)?);
        let named_profile = input
            .native
            .as_ref()
            .and_then(|native| native.pointer("/virtax/profile"))
            .and_then(Value::as_str)
            .is_some_and(|name| !name.is_empty());
        if network != &encode(NetworkPolicy::DenyAll)?
            && !(named_profile && network == &encode(NetworkPolicy::AllowAll)?)
        {
            return Err(ToolError::Rejected {
                field: "spec.network_policy",
                message: "virtax requires deny_all or allow_all with a tenant network profile".into(),
            });
        }
    }
    let shorthands = [
        ("image", input.image.as_deref().map(image).transpose()?),
        ("cpu_seconds", input.cpu_seconds.map(Value::from)),
        ("memory_mib", input.memory_mib.map(Value::from)),
        ("env", (!input.env.is_empty()).then(|| encode(&input.env)).transpose()?),
    ];
    for (key, value) in shorthands {
        let Some(value) = value else { continue };
        if spec.insert(key.to_string(), value).is_some() {
            return Err(ToolError::Rejected {
                field: "spec",
                message: format!("`{key}` is set both at the top level and inside spec; set it once"),
            });
        }
    }
    let defaults = [
        ("workspace", encode(WorkspaceSource::empty())?),
        ("cpu_seconds", Value::from(DEFAULT_LEASE_CPU_SECONDS)),
        ("memory_mib", Value::from(DEFAULT_LEASE_MEMORY_MIB)),
        ("env", Value::Object(Map::new())),
    ];
    for (key, value) in defaults {
        spec.entry(key).or_insert(value);
    }
    if !spec.contains_key("image") {
        return Err(ToolError::Rejected {
            field: "image",
            message: "set `image`, for example \"python:3-slim\"".to_string(),
        });
    }
    Ok(spec)
}

/// A registry image from an image string such as `python:3-slim`.
fn image(reference: &str) -> Result<Value, ToolError> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Err(ToolError::Rejected {
            field: "image",
            message: "an image reference cannot be empty".to_string(),
        });
    }
    let image = SandboxImage::Registry {
        reference: OciImageRef::parse_unqualified(reference),
        pull_secret: None,
    };
    encode(image)
}

fn encode<T: Serialize>(value: T) -> Result<Value, ToolError> {
    serde_json::to_value(value).map_err(ToolError::Encode)
}

#[cfg(test)]
mod tests;
