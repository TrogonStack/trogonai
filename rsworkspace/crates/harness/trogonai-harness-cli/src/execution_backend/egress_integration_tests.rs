//! Unit tests for the `execution_backend` module.

use super::*;

#[test]
#[ignore = "requires Docker relay image and public HTTPS access to example.com"]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "the ignored Docker test takes its image from the operator's process environment, which is how the test runner passes it"
    )
)]
fn real_docker_egress_enforces_https_policy_and_cannot_bypass_proxy() {
    let root = std::env::temp_dir().join(format!("trogonai-cli-egress-{}", std::process::id()));
    std::fs::create_dir(&root).expect("workspace");
    let policy = root.join("policy.json");
    std::fs::write(&policy, r#"{"mode":"enforce","rules":[{"origin":"https://example.com","methods":["GET"],"path_prefix":"/"}],"secrets":[]}"#).expect("policy");
    let environment = trogonai_harness_host::MapEnvironment::new()
        .with(BACKEND_VARIABLE, "docker")
        .with(
            "TROGONAI_AGENT_DOCKER_IMAGE",
            std::env::var("TROGONAI_AGENT_DOCKER_TEST_IMAGE").expect("test image"),
        )
        .with("TROGONAI_AGENT_EGRESS_POLICY", policy.display().to_string());
    let entropy = trogonai_harness_host_native::SystemEntropy::open().expect("entropy");
    let composition = compose(&environment, &root, &entropy).expect("compose proxy");
    let script = r#"curl --fail --silent --show-error --max-time 15 https://example.com/ > /workspace/example || exit 2
code=$(curl --silent --max-time 10 --output /dev/null --write-out '%{http_code}' --request POST https://example.com/)
test "$code" = 403 || exit 3
if curl --fail --silent --max-time 3 https://169.254.169.254/ >/dev/null 2>&1; then exit 4; fi
if curl --fail --silent --max-time 3 https://example.org/ >/dev/null 2>&1; then exit 5; fi
if curl --noproxy '*' --silent --max-time 1 http://1.1.1.1/ >/dev/null 2>&1; then exit 6; fi
printf https-egress-ok"#;
    let result = futures_executor::block_on(
        composition.process.run(
            trogonai_harness_host::Command::new("/bin/bash")
                .arg("-c")
                .arg(script)
                .timeout(std::time::Duration::from_secs(40)),
        ),
    )
    .expect("command result");
    assert_eq!(
        result.status,
        trogonai_harness_host::ExitStatus::Code(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, b"https-egress-ok");
    assert!(
        std::fs::read_to_string(root.join("example"))
            .expect("HTTPS response")
            .contains("Example Domain")
    );
    drop(composition);
    std::fs::remove_dir_all(root).expect("remove workspace");
}
