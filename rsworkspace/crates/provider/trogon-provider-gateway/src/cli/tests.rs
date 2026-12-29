use super::Cli;
use clap::Parser;
use std::net::{IpAddr, Ipv6Addr};
use std::path::Path;

#[test]
fn serves_without_a_subcommand_or_implicit_overrides() {
    let cli = Cli::try_parse_from(["trogon-provider-gateway"]).unwrap();

    assert_eq!(cli.config, None);
    assert_eq!(cli.host, None);
    assert_eq!(cli.port, None);
}

#[test]
fn parses_config_and_typed_address_overrides() {
    let cli = Cli::try_parse_from([
        "trogon-provider-gateway",
        "--config",
        "gateway.toml",
        "--host",
        "::1",
        "--port",
        "0",
    ])
    .unwrap();

    assert_eq!(cli.config.as_deref(), Some(Path::new("gateway.toml")));
    assert_eq!(cli.host, Some(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    assert_eq!(cli.port, Some(0));
}

#[test]
fn rejects_invalid_hosts_and_ports() {
    for arguments in [
        ["trogon-provider-gateway", "--host", "localhost"],
        ["trogon-provider-gateway", "--port", "65536"],
        ["trogon-provider-gateway", "--port", "-1"],
    ] {
        assert!(Cli::try_parse_from(arguments).is_err());
    }
}

#[test]
fn rejects_unknown_arguments() {
    assert!(Cli::try_parse_from(["trogon-provider-gateway", "--nats-url", "localhost:4222"]).is_err());
}

#[test]
fn model_request_requires_its_own_operator_settings() {
    assert!(Cli::try_parse_from(["trogon-provider-gateway", "model-request"]).is_err());
    let cli = Cli::try_parse_from(["trogon-provider-gateway", "model-request", "--settings", "route.toml"]).unwrap();
    let Some(super::Command::ModelRequest { settings }) = cli.command else {
        panic!("expected the model request command");
    };
    assert_eq!(settings, Path::new("route.toml"));
    assert!(
        Cli::try_parse_from([
            "trogon-provider-gateway",
            "--port",
            "8317",
            "model-request",
            "--settings",
            "route.toml",
        ])
        .is_err()
    );
}

#[test]
fn provider_connection_mutations_require_command_identity_and_positive_revision() {
    let prefix = [
        "trogon-provider-gateway",
        "provider-connection",
        "--settings",
        "route.toml",
    ];
    let revoke = ["revoke", "--expected-revision", "7"];
    assert!(Cli::try_parse_from(prefix.into_iter().chain(revoke)).is_err());

    let command_id = uuid::Uuid::new_v4().to_string();
    let arguments = ["--command-id", command_id.as_str()];
    let cli = Cli::try_parse_from(prefix.into_iter().chain(revoke).chain(arguments)).unwrap();
    let Some(super::Command::ProviderConnection {
        settings,
        operation:
            super::ProviderConnectionOperation::Revoke {
                expected_revision,
                command_id: parsed_id,
            },
    }) = cli.command
    else {
        panic!("expected a scoped revoke command");
    };
    assert_eq!(settings, Path::new("route.toml"));
    assert_eq!(expected_revision.get(), 7);
    assert_eq!(parsed_id.to_string(), command_id);

    let zero = ["revoke", "--expected-revision", "0"];
    assert!(Cli::try_parse_from(prefix.into_iter().chain(zero).chain(arguments)).is_err());
}

#[test]
fn console_requires_a_dedicated_origin_issuer_tenant_and_one_authentication_mode() {
    let args = [
        "trogon-provider-gateway",
        "serve-provider-console",
        "--origin",
        "https://console.example",
        "--issuer",
        "https://login.example",
        "--port",
        "8081",
        "--tenant",
        "account",
    ];
    let direct = ["--auth-mode", "direct-oidc", "--client-id", "console"];
    let proxy = ["--auth-mode", "trusted-proxy", "--proxy-audience", "console-api"];
    let jwt = ["--auth-mode", "jwt-only", "--proxy-audience", "console-api"];
    assert!(Cli::try_parse_from(args[..8].iter().copied().chain(direct)).is_err());
    assert!(Cli::try_parse_from(args).is_err());
    assert!(Cli::try_parse_from(args.into_iter().chain(direct).chain(proxy)).is_err());
    let parse = |mode: [&str; 4], extra: &[&str]| {
        Cli::try_parse_from(args.into_iter().chain(mode).chain(extra.iter().copied()))
    };
    for requirement in ["--require-claim=groups=console-users", "--require-verified-email"] {
        assert!(parse(proxy, &[requirement]).is_err());
        assert!(parse(jwt, &[requirement]).is_err());
    }
    for claim in [
        "",
        "groups",
        "=member",
        "groups=",
        "bad name=member",
        "groups= member",
        "groups=member\n",
    ] {
        assert!(parse(direct, &["--require-claim", claim]).is_err());
    }
    let config = |flags: [&str; 4], extra: &[&str]| {
        let cli = parse(flags, extra).unwrap();
        let Some(super::Command::ServeProviderConsole {
            origin,
            auth,
            port: 8081,
            ..
        }) = cli.command
        else {
            panic!("expected a Console command");
        };
        auth.config(&origin)
    };
    let (scoped, requirements) = config(
        direct,
        &[
            "--require-claim=https://identity.example/groups=Console users",
            "--require-verified-email",
        ],
    )
    .unwrap();
    assert_eq!(scoped.as_direct_oidc().unwrap().scopes.as_slice(), ["openid", "email"]);
    assert!(requirements.require_verified_email);
    assert_eq!(
        requirements.required_claim,
        Some("https://identity.example/groups=Console users".parse().unwrap())
    );
    let config = |flags| {
        config(flags, &[]).map(|(auth, requirements)| {
            assert_eq!(requirements, Default::default());
            auth
        })
    };
    let direct = config(direct).unwrap();
    assert!(direct.bearer().is_none());
    let client = direct.as_direct_oidc().unwrap();
    assert_eq!(client.client_id.as_str(), "console");
    assert_eq!(client.scopes.as_slice(), ["openid"]);
    assert_eq!(client.redirect_uri.as_str(), "https://console.example/auth/callback");

    let proxy = config(proxy).unwrap();
    assert!(proxy.bearer().is_none());
    assert_eq!(proxy.as_trusted_proxy().unwrap().audience.as_str(), "console-api");
    assert_eq!(proxy.proxy_token_header(), Some("Authorization"));
    assert!(proxy.trusts_proxy_peer("127.0.0.1".parse().unwrap()));
    assert!(!proxy.trusts_proxy_peer("127.0.0.2".parse().unwrap()));

    assert_eq!(
        config(jwt).unwrap(),
        trogon_oidc::AuthConfig::jwt_only("https://login.example", ["console-api"]).unwrap()
    );
    assert!(config(["--auth-mode", "jwt-only", "--proxy-audience", " "]).is_err());
    assert!(config(["--auth-mode", "trusted-proxy", "--proxy-audience", " "]).is_err());
    assert!(config(["--auth-mode", "direct-oidc", "--client-id", " "]).is_err());
}

#[test]
fn status_reader_requires_a_dedicated_access_file() {
    let args = ["trogon-provider-gateway", "serve-provider-connection-status"];
    assert!(Cli::try_parse_from(args).is_err());
    let cli = Cli::try_parse_from(args.into_iter().chain(["--access", "connections.toml"])).unwrap();
    assert!(matches!(
        cli.command,
        Some(super::Command::ServeProviderConnectionStatus { access }) if access == Path::new("connections.toml")
    ));
}

#[test]
fn revocation_writer_requires_an_explicit_policy_file() {
    let args = ["trogon-provider-gateway", "serve-provider-revocations"];
    assert!(Cli::try_parse_from(args).is_err());
    let cli = Cli::try_parse_from(args.into_iter().chain(["--access", "revocations.toml"])).unwrap();
    assert!(matches!(
        cli.command,
        Some(super::Command::ServeProviderRevocations { access }) if access == Path::new("revocations.toml")
    ));
}

#[test]
fn registration_writer_requires_an_explicit_policy_file() {
    let args = ["trogon-provider-gateway", "serve-provider-registrations"];
    assert!(Cli::try_parse_from(args).is_err());
    let cli = Cli::try_parse_from(args.into_iter().chain(["--access", "registrations.toml"])).unwrap();
    assert!(matches!(
        cli.command,
        Some(super::Command::ServeProviderRegistrations { access }) if access == Path::new("registrations.toml")
    ));
}

#[test]
fn validation_writer_requires_an_explicit_policy_file() {
    let args = ["trogon-provider-gateway", "serve-provider-validations"];
    assert!(Cli::try_parse_from(args).is_err());
    let cli = Cli::try_parse_from(args.into_iter().chain(["--access", "validations.toml"])).unwrap();
    assert!(matches!(
        cli.command,
        Some(super::Command::ServeProviderValidations { access }) if access == Path::new("validations.toml")
    ));
}

#[test]
fn activation_writer_requires_an_explicit_policy_file() {
    let args = ["trogon-provider-gateway", "serve-provider-activations"];
    assert!(Cli::try_parse_from(args).is_err());
    let cli = Cli::try_parse_from(args.into_iter().chain(["--access", "activations.toml"])).unwrap();
    assert!(matches!(
        cli.command,
        Some(super::Command::ServeProviderActivations { access }) if access == Path::new("activations.toml")
    ));
}

#[test]
fn session_approval_config_requires_tenant_and_known_output() {
    let prefix = ["trogon-provider-gateway", "session-approval-config"];
    assert!(Cli::try_parse_from(prefix).is_err());
    assert!(Cli::try_parse_from(prefix.into_iter().chain(["--tenant", "account"])).is_err());
    assert!(Cli::try_parse_from(prefix.into_iter().chain(["--output", "stream"])).is_err());
    assert!(Cli::try_parse_from(prefix.into_iter().chain(["--tenant", "account", "--output", "unknown"])).is_err());

    for output in [
        "stream",
        "launch",
        "primary",
        "reader",
        "source",
        "turn",
        "scheduler",
        "exit-observer",
    ] {
        let cli = Cli::try_parse_from(
            prefix
                .into_iter()
                .chain(["--tenant", "ACCOUNTpublic", "--output", output]),
        )
        .unwrap();
        let Some(super::Command::SessionApprovalConfig { tenant, output: parsed }) = cli.command else {
            panic!("expected session-approval-config");
        };
        assert_eq!(tenant, "ACCOUNTpublic");
        assert_eq!(
            parsed,
            match output {
                "stream" => super::SessionApprovalOutput::Stream,
                "launch" => super::SessionApprovalOutput::Launch,
                "primary" => super::SessionApprovalOutput::Primary,
                "reader" => super::SessionApprovalOutput::Reader,
                "source" => super::SessionApprovalOutput::Source,
                "turn" => super::SessionApprovalOutput::Turn,
                "scheduler" => super::SessionApprovalOutput::Scheduler,
                "exit-observer" => super::SessionApprovalOutput::ExitObserver,
                _ => panic!("unexpected output"),
            }
        );
        assert_eq!(
            parsed.role().map(|role| role.as_str()),
            match output {
                "stream" => None,
                "source" => Some("source"),
                "turn" => Some("turn"),
                "scheduler" => Some("scheduler"),
                "exit-observer" => Some("exit-observer"),
                "launch" => Some("launch"),
                "primary" => Some("primary"),
                "reader" => Some("reader"),
                _ => panic!("unexpected output"),
            }
        );
    }

    assert!(
        Cli::try_parse_from([
            "trogon-provider-gateway",
            "--port",
            "8317",
            "session-approval-config",
            "--tenant",
            "account",
            "--output",
            "stream",
        ])
        .is_err()
    );
}
