use oci_client::client::{ClientConfig, ClientProtocol, Config, ImageLayer};
use oci_client::manifest::OciImageManifest;
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference};
use serde::Serialize;
use trogon_sandbox_oci::is_loopback_registry;

use crate::constants::{HANDLER_INTERFACE, WASM_CONFIG_MEDIA_TYPE, WASM_LAYER_MEDIA_TYPE};
use crate::{ComposedComponent, PublishError, PublishedImage};

/// Fixed so the same component always yields the same config blob, and so the same image digest.
const CREATED: &str = "1970-01-01T00:00:00Z";

/// Pushes composed components to a registry as wasmCloud component images: one `application/wasm`
/// layer and an `application/vnd.wasm.config.v0+json` config.
///
/// Plain HTTP is used only when the registry host is loopback (`localhost`, `*.localhost`, or a
/// loopback IP), which covers Desktop's built-in `oci.localhost:8200`. Every other registry is HTTPS.
/// Anonymous auth only.
#[derive(Clone)]
pub struct Publisher {
    registry: String,
    client: Client,
}

#[derive(Serialize)]
struct WasmConfig<'a> {
    created: &'a str,
    author: &'a str,
    architecture: &'a str,
    os: &'a str,
    #[serde(rename = "layerDigests")]
    layer_digests: Vec<String>,
    component: ComponentInfo,
}

#[derive(Serialize)]
struct ComponentInfo {
    exports: Vec<&'static str>,
    imports: Vec<&'static str>,
}

impl Publisher {
    /// `registry` is `host` or `host:port`.
    pub fn new(registry: impl Into<String>) -> Self {
        let registry = registry.into();
        let protocol = if is_loopback_registry(&registry) {
            ClientProtocol::HttpsExcept(vec![registry.clone()])
        } else {
            ClientProtocol::Https
        };
        let client = Client::new(ClientConfig {
            protocol,
            ..Default::default()
        });
        Self { registry, client }
    }

    /// Pushes `component` as `registry/repository:sha-<12 hex of its sha256>` and returns the
    /// digest-pinned reference.
    pub async fn publish(
        &self,
        repository: &str,
        component: &ComposedComponent,
    ) -> Result<PublishedImage, PublishError> {
        let sha = component.sha256_hex();
        let tag = format!("sha-{}", &sha[..12]);
        let text = format!("{}/{repository}:{tag}", self.registry);
        let reference: Reference = text.parse().map_err(|_| PublishError::Reference(text.clone()))?;

        let layer = ImageLayer::new(component.bytes().to_vec(), WASM_LAYER_MEDIA_TYPE.to_string(), None);
        let config_json = serde_json::to_vec(&WasmConfig {
            created: CREATED,
            author: "trogon-sandbox-wasmcloud-worker",
            architecture: "wasm",
            os: "wasip2",
            layer_digests: vec![format!("sha256:{sha}")],
            component: ComponentInfo {
                exports: vec![HANDLER_INTERFACE],
                imports: Vec::new(),
            },
        })
        .map_err(PublishError::Config)?;
        let config = Config::new(config_json, WASM_CONFIG_MEDIA_TYPE.to_string(), None);
        let manifest = OciImageManifest::build(std::slice::from_ref(&layer), &config, None);

        let auth = RegistryAuth::Anonymous;
        self.client
            .push(&reference, std::slice::from_ref(&layer), config, &auth, Some(manifest))
            .await
            .map_err(PublishError::Push)?;
        let digest = self
            .client
            .fetch_manifest_digest(&reference, &auth)
            .await
            .map_err(PublishError::Digest)?;
        Ok(PublishedImage {
            reference: format!("{text}@{digest}"),
            digest,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_blob_matches_the_wasm_image_shape() {
        let json = serde_json::to_value(WasmConfig {
            created: CREATED,
            author: "a",
            architecture: "wasm",
            os: "wasip2",
            layer_digests: vec!["sha256:ab".to_string()],
            component: ComponentInfo {
                exports: vec![HANDLER_INTERFACE],
                imports: Vec::new(),
            },
        })
        .expect("serializes");
        assert_eq!(json["architecture"], "wasm");
        assert_eq!(json["layerDigests"][0], "sha256:ab");
        assert_eq!(json["component"]["exports"][0], "wasi:http/handler@0.3.0");
    }
}
