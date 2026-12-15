use super::*;
use serde_json::{Value, json};

type TestResult = Result<()>;
struct Fixture {
    directory: tempfile::TempDir,
    path: PathBuf,
    value: Value,
}
impl Fixture {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        for (name, bytes) in [
            ("host", &b"synthetic-host"[..]),
            ("kernel", b"synthetic-kernel"),
            ("initrd", b"synthetic-initrd"),
            ("module", b"synthetic-module"),
        ] {
            std::fs::write(directory.path().join(name), bytes)?;
        }
        std::fs::write(
            directory.path().join("disk"),
            serde_json::to_vec(&json!({"totalBytes":4 * (1 << 20)}))?,
        )?;
        let artifact = |name: &str| -> Result<Value> {
            Ok(json!({"path":name,"digest":digest_boot_file(&directory.path().join(name))?}))
        };
        let value = json!({
            "image":{"registry":"","repository":"synthetic","digest":Digest::from_sha256([1;32])},
            "host":artifact("host")?,"kernel":artifact("kernel")?,"initrd":artifact("initrd")?,"disk":artifact("disk")?,"module":artifact("module")?,
            "packed_disk_digest":Digest::from_sha256([2;32]),"boot_args":"","max_memory_mib":64,"max_cpus":1,"startup_seconds":3
        });
        let path = directory.path().join("manifest.json");
        Ok(Self { directory, path, value })
    }
    fn load(&self, value: &Value) -> Result<Manifest> {
        std::fs::write(&self.path, serde_json::to_vec(value)?)?;
        Manifest::read_verified(&self.path)
    }
    fn payload(&self, manifest: &Manifest) -> Result<ProviderDispatchPayload> {
        Ok(serde_json::from_value(
            json!({"lease_id":"wasm-fixture", "request":{"tenant":"wasm-fixture","provider_pref":["darwin_vm"],"persistent":false,"ttl_seconds":60,"idempotency_key":"wasm-fixture","spec":{
                "image":{"kind":"registry","reference":manifest.image},"workspace":{"empty":{}},"env":{},"platform":{"guest":{"os":"darwin","architecture":"arm64","execution_mode":"wasm"}},"cpu_seconds":60,"memory_mib":64,"disk_mib":4,"network_policy":"deny_all"
            }}}),
        )?)
    }
}

#[test]
fn wasm_manifest_admits_only_pinned_paired_assets_and_reports_logical_disk_capacity() -> TestResult {
    let fixture = Fixture::new()?;
    let manifest = fixture.load(&fixture.value)?;
    ensure!(
        manifest.guest().execution_mode == GuestExecutionMode::Wasm,
        "module did not select Wasm mode"
    );
    ensure!(
        manifest.boot_profile().disk_mib.map(std::num::NonZeroU32::get) == Some(4),
        "packed manifest length replaced logical disk capacity"
    );
    ensure!(
        manifest.validate(&fixture.payload(&manifest)?).is_ok(),
        "matching Wasm dispatch was rejected"
    );
    Ok(())
}

#[test]
fn wasm_manifest_refuses_unpaired_assets_and_unsupported_native_features() -> TestResult {
    let fixture = Fixture::new()?;
    for field in ["module", "packed_disk_digest"] {
        let mut value = fixture.value.clone();
        value.as_object_mut().context("manifest object")?.remove(field);
        ensure!(fixture.load(&value).is_err(), "unpaired Wasm identity was accepted");
    }
    for (field, value) in [
        ("metal", json!(true)),
        ("max_cpus", json!(2)),
        ("max_memory_mib", json!(2049)),
    ] {
        let mut manifest = fixture.value.clone();
        manifest[field] = value;
        ensure!(
            fixture.load(&manifest).is_err(),
            "unsupported Wasm host feature was admitted"
        );
    }
    Ok(())
}

#[test]
fn wasm_snapshot_compatibility_binds_the_core_module_and_logical_base_identity() -> TestResult {
    let fixture = Fixture::new()?;
    let original = fixture.load(&fixture.value)?.snapshot_compatibility()?;
    for field in ["module", "packed_disk_digest"] {
        let mut value = fixture.value.clone();
        if field == "module" {
            let path = fixture.directory.path().join("other-module");
            std::fs::write(&path, b"other synthetic module")?;
            value[field] = json!({"path":"other-module","digest":digest_boot_file(&path)?});
        } else {
            value[field] = json!(Digest::from_sha256([3; 32]));
        }
        ensure!(
            fixture.load(&value)?.snapshot_compatibility()? != original,
            "Wasm snapshot compatibility omitted a boot identity"
        );
    }
    Ok(())
}

#[test]
fn changed_verified_wasm_module_is_refused_before_dispatch() -> TestResult {
    let fixture = Fixture::new()?;
    let manifest = fixture.load(&fixture.value)?;
    let payload = fixture.payload(&manifest)?;
    std::fs::write(
        fixture.directory.path().join("module"),
        b"changed module after verification",
    )?;
    ensure!(
        manifest.validate(&payload).is_err(),
        "changed Wasm module passed verified identity guard"
    );
    Ok(())
}
