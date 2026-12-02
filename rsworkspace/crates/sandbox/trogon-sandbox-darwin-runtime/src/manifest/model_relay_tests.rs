use serde_json::{Value, json};

use super::*;

#[test]
fn only_the_configured_tenant_and_exact_opt_in_receive_the_relay_port() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("asset");
    std::fs::write(&file, b"fixture")?;
    let digest = digest_boot_file(&file)?;
    let artifact = json!({"path":file,"digest":digest});
    let image = json!({"registry":"registry.example.test","repository":"guest","digest":digest});
    let mut manifest = json!({
        "host":artifact, "kernel":artifact, "initrd":artifact, "disk":artifact,
        "image":image, "boot_args":"", "max_cpus":1, "max_memory_mib":512, "startup_seconds":30
    });
    let manifest_path = root.path().join("manifest.json");
    let load = |manifest: &Value| -> Result<Manifest> {
        std::fs::write(&manifest_path, serde_json::to_vec(manifest)?)?;
        Manifest::read_verified(&manifest_path)
    };

    let mut request = json!({
        "lease_id":"fixture",
        "request":{
            "tenant":"relay-tenant", "provider_pref":["darwin_vm"], "ttl_seconds":60, "idempotency_key":"relay",
            "spec":{
                "image":{"kind":"registry","reference":image}, "workspace":{"empty":{}},
                "env":{}, "memory_mib":256, "cpu_seconds":30,
                "platform":{"guest":{"os":"darwin","architecture":"arm64","execution_mode":"native"}},
                "network_policy":{"user_defined":{
                    "rules":[], "allow_ranges":["192.0.2.1:8180"], "deny_ranges":[], "opaque_tunnels":"allow"
                }}
            }
        }
    });
    let parse = |wire: Value| serde_json::from_value::<ProviderDispatchPayload>(wire);
    assert!(load(&manifest)?.validate(&parse(request.clone())?).is_err());
    manifest["model_relay"] = json!({"tenant":"relay-tenant","host_port":18180});
    let configured = load(&manifest)?;
    let payload = parse(request.clone())?;
    let boot = configured.boot_profile();
    assert!(boot.accepts(&payload.request.tenant, &payload.request.spec));
    assert_eq!(configured.validate(&payload)?.model_relay_port, NonZeroU16::new(18180));
    let relay_grant = serde_json::to_value(&boot.model_relay)?;
    assert_eq!(relay_grant.as_object().context("model relay grant missing")?.len(), 1);
    assert!(relay_grant["fingerprint"].is_string());

    for (pointer, replacement) in [
        ("/request/tenant", json!("other-tenant")),
        ("/request/provider_pref", json!(["darwin_vm", "local_docker"])),
        ("/request/spec/platform/guest/execution_mode", Value::Null),
        (
            "/request/spec/network_policy/user_defined/allow_ranges",
            json!(["192.0.2.1:8181"]),
        ),
        (
            "/request/spec/network_policy/user_defined/allow_ranges",
            json!(["192.0.2.1"]),
        ),
        (
            "/request/spec/network_policy/user_defined/opaque_tunnels",
            json!("refuse"),
        ),
        ("/request/spec/network_policy", json!("allow_all")),
    ] {
        let mut different = request.clone();
        *different.pointer_mut(pointer).context("bad fixture pointer")? = replacement;
        assert!(configured.validate(&parse(different)?).is_err(), "accepted {pointer}");
    }
    request["request"]["spec"]["network_policy"] = json!("deny_all");
    assert!(
        configured
            .validate(&parse(request)?)
            .is_ok_and(|resources| resources.model_relay_port.is_none())
    );
    Ok(())
}
