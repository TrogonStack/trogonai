mod common;

use common::{server_binary, LiveServer, Path};
use durable_nats_sdk::{
    promises::{CreateOptions, PromiseClient},
    protection::{Field, Outcome, ProtectedCodec},
    KeyAlias, KeyEntry, OriginProtection, PayloadProtection,
};
use durable_nats_wasm_worker::{Capture, ModuleHash, MODULE_TAG};
use serde_json::json;
use std::collections::BTreeMap;

#[tokio::test]
#[ignore = "requires Docker and the engine"]
async fn protected_export_requires_opt_in_and_replays_without_the_server() {
    let guest = wat::parse_str(
        r#"(component
      (core module $m (func (export "run") (param i64) (result i64) local.get 0))
      (core instance $i (instantiate $m))
      (func (export "run") (param "input" s64) (result s64)
        (canon lift (core func $i "run"))))"#,
    )
    .unwrap();
    let server = LiveServer::start().await;
    let mut exports = Vec::new();
    for path in Path::ALL {
        let dir = tempfile::tempdir().unwrap();
        let origin = format!("sealed-{path:?}-{}", std::process::id());
        let alias = KeyAlias::parse("fixture").unwrap();
        let entry = KeyEntry::new([13; 32], [21; 32], false).unwrap();
        let ring = OriginProtection::new(alias.clone(), BTreeMap::from([(alias, entry)])).unwrap();
        let codec =
            ProtectedCodec::new(&origin, &PayloadProtection::single(&origin, ring)).unwrap();
        let id = "sealed-root";
        let param = codec
            .seal_logical(&json!([42]), id, Field::Param, None, None, None)
            .unwrap();
        let result = codec
            .seal_logical(
                &json!(42),
                id,
                Field::Value,
                Some(Outcome::Resolved),
                None,
                None,
            )
            .unwrap();
        let promises = PromiseClient::new(server.transport(path, &origin).await);
        promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .param(param)
                    .tag("workflow:fn", "guest")
                    .tag(MODULE_TAG, ModuleHash::of(&guest).as_str())
                    .tag("workflow:wasm-journal", "1"),
            )
            .await
            .unwrap();
        promises.resolve(id, result).await.unwrap();
        let file = dir.path().join("export");
        let mut command = tokio::process::Command::new(server_binary());
        command
            .args([
                "wasm-capture",
                "--nats-url",
                &server.nats_url,
                "--origin",
                &origin,
                "--run",
                id,
                "--output",
            ])
            .arg(&file)
            .kill_on_drop(true);
        assert!(!command.output().await.unwrap().status.success());
        assert!(!file.exists());
        assert!(command
            .arg("--include-protected")
            .output()
            .await
            .unwrap()
            .status
            .success());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        exports.push((std::fs::read(file).unwrap(), codec));
    }
    drop(server);
    for (bytes, codec) in exports {
        assert!(Capture::parse(&bytes).is_err());
        assert_eq!(
            Capture::replay_protected(&bytes, &guest, &codec)
                .await
                .unwrap(),
            ("match", true)
        );
    }
}
