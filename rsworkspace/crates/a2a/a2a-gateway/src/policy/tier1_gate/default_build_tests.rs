use trogon_std::env::InMemoryEnv;

use super::*;

#[tokio::test]
async fn from_env_returns_noop_when_disabled() {
    let env = InMemoryEnv::new();
    let layer = Tier1SpiceDbConfig::from_env(&env).await.expect("noop ok");
    assert!(!layer.gate.is_enabled());
    assert!(layer.owner_emitter.is_none());
}

#[tokio::test]
async fn from_env_refuses_to_run_unenforced_when_enabled() {
    for raw in ["1", "true", " on ", "\tyes\n"] {
        let env = InMemoryEnv::new();
        env.set(ENV_TIER1_SPICEDB_ENABLED, raw);
        let error = Tier1SpiceDbConfig::from_env(&env)
            .await
            .expect_err("enabled gate without the feature must not boot");
        assert_eq!(
            error,
            Tier1SpiceDbBuildError::NotCompiledIn {
                enabled_var: ENV_TIER1_SPICEDB_ENABLED
            },
            "{raw:?}",
        );
    }
}

#[tokio::test]
async fn from_env_stays_noop_when_explicitly_off() {
    let env = InMemoryEnv::new();
    env.set(ENV_TIER1_SPICEDB_ENABLED, "off");
    assert!(Tier1SpiceDbConfig::from_env(&env).await.is_ok());
}
