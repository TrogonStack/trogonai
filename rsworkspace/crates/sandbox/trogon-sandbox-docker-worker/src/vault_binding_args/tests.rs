use clap::Parser as _;
use trogon_std::env::InMemoryEnv;

use super::VaultBindingArgs;

#[derive(clap::Parser)]
struct Cli {
    #[command(flatten)]
    vault: VaultBindingArgs,
}

fn parse(args: &[&str]) -> Result<VaultBindingArgs, clap::Error> {
    Cli::try_parse_from(std::iter::once("worker").chain(args.iter().copied())).map(|cli| cli.vault)
}

const FULL: &[&str] = &[
    "--vault-binding-nats-url",
    "nats://vault.example.test:4222",
    "--vault-binding-openbao-addr",
    "https://bao.example.test:8200",
    "--vault-binding-openbao-token-env",
    "BAO_TOKEN_FOR_TEST",
];

#[test]
fn the_binding_is_off_without_a_nats_url() -> anyhow::Result<()> {
    let args = parse(&[])?;
    assert!(args.sidecar_config(&InMemoryEnv::new())?.is_none());
    Ok(())
}

#[test]
fn stray_vault_flags_without_a_nats_url_are_refused() {
    assert!(parse(&["--vault-binding-openbao-addr", "https://bao.example.test"]).is_err());
}

#[test]
fn a_full_config_reads_the_token_from_the_named_variable() -> anyhow::Result<()> {
    let env = InMemoryEnv::new();
    env.set("BAO_TOKEN_FOR_TEST", "not-a-real-token");
    let config = parse(FULL)?
        .sidecar_config(&env)?
        .ok_or_else(|| anyhow::anyhow!("the binding is configured"))?;
    assert_eq!(config.nats_url, "nats://vault.example.test:4222");
    assert_eq!(config.openbao_addr, "https://bao.example.test:8200");
    assert!(!config.openbao_allow_plaintext);
    assert!(!format!("{config:?}").contains("not-a-real-token"));
    Ok(())
}

#[test]
fn a_missing_or_empty_token_variable_refuses_to_start() -> anyhow::Result<()> {
    let args = parse(FULL)?;
    let env = InMemoryEnv::new();
    assert!(args.sidecar_config(&env).is_err());
    env.set("BAO_TOKEN_FOR_TEST", "");
    assert!(args.sidecar_config(&env).is_err());
    Ok(())
}

#[test]
fn a_nats_url_without_the_openbao_settings_refuses_to_start() -> anyhow::Result<()> {
    let args = parse(&["--vault-binding-nats-url", "nats://vault.example.test:4222"])?;
    assert!(args.sidecar_config(&InMemoryEnv::new()).is_err());
    Ok(())
}
