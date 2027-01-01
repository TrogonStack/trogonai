use super::Cli;
use crate::console::ConsoleError;
use clap::Parser;
use std::net::{IpAddr, Ipv6Addr};
use std::path::Path;
use trogon_oidc::{ClaimMatcher, ClaimPolicy, ClaimType, WellKnownClaim};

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
fn rejects_the_console_owned_nats_administration_command() {
    assert!(
        Cli::try_parse_from([
            "trogon-provider-gateway",
            "serve-nats-administration",
            "--access",
            "nats.toml"
        ])
        .is_err()
    );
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
    let methods = ["--require-claim=amr=pwd", "--require-claim=amr=otp"];
    assert!(parse(direct, &methods).is_ok());
    assert!(parse(proxy, &methods).is_err());
    assert!(parse(jwt, &methods).is_err());
    for claim in [
        "",
        "groups",
        "=member",
        "groups=",
        " groups=member",
        "groups =member",
        "\u{a0}groups=member",
        "team\tgroups=member",
        "groups= member",
        "groups=member\n",
    ] {
        assert!(parse(direct, &["--require-claim", claim]).is_err());
        assert!(parse(direct, &["--require-claim=amr=otp", "--require-claim", claim]).is_err());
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
    let (scoped, claim_policy) = config(direct, &["--require-claim", "groups=console-users"]).unwrap();
    assert_eq!(scoped.as_direct_oidc().unwrap().scopes.as_slice(), ["openid"]);
    let console_users = ClaimMatcher::new(WellKnownClaim::Groups, "console-users");
    assert_eq!(claim_policy, ClaimPolicy::default().require(console_users));

    let (scoped, claim_policy) = config(direct, &["--require-verified-email"]).unwrap();
    assert_eq!(scoped.as_direct_oidc().unwrap().scopes.as_slice(), ["openid", "email"]);
    assert_eq!(claim_policy, ClaimPolicy::default().require_verified_email());

    let (scoped, claim_policy) = config(
        direct,
        &[
            "--require-claim=team groups=Console role=member",
            "--require-verified-email",
            "--require-claim",
            "amr=pwd",
            "--require-claim=amr=otp",
        ],
    )
    .unwrap();
    assert_eq!(scoped.as_direct_oidc().unwrap().scopes.as_slice(), ["openid", "email"]);
    let team_groups = ClaimMatcher::new(ClaimType::try_new("team groups").unwrap(), "Console role=member");
    let expected = ClaimPolicy::default()
        .require(team_groups)
        .require(ClaimMatcher::new(WellKnownClaim::Amr, "pwd"))
        .require(ClaimMatcher::new(WellKnownClaim::Amr, "otp"))
        .require_verified_email();
    assert_eq!(claim_policy, expected);
    let config = |flags| {
        config(flags, &[]).map(|(auth, claim_policy)| {
            assert_eq!(claim_policy, Default::default());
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
fn api_tokens_need_direct_sign_in_and_an_audience_of_their_own() {
    let parse = |extra: &[&str]| {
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
        Cli::try_parse_from(args.into_iter().chain(extra.iter().copied()))
    };
    let direct = ["--auth-mode=direct-oidc", "--client-id=console"];
    let api = "--api-audience=console-api";
    for mode in ["trusted-proxy", "jwt-only"] {
        let mode = format!("--auth-mode={mode}");
        assert!(parse(&[&mode, "--proxy-audience=console", api]).is_err());
        assert!(parse(&[&mode, api]).is_err());
    }
    // These rules read the ID token, so an API token would pass without them.
    for rule in ["--require-claim=groups=console-users", "--require-verified-email"] {
        assert!(parse(&[direct[0], direct[1], api, rule]).is_err());
    }
    let config = |audience: &str| {
        let audience = format!("--api-audience={audience}");
        let Some(super::Command::ServeProviderConsole { origin, auth, .. }) =
            parse(&[direct[0], direct[1], &audience]).unwrap().command
        else {
            panic!("expected a Console command");
        };
        auth.config(&origin)
    };
    let (auth, _) = config("console-api").unwrap();
    assert_eq!(auth.as_direct_oidc().unwrap().client_id.as_str(), "console");
    let expected = trogon_oidc::JwtConfig::try_new("https://login.example", ["console-api"]).unwrap();
    assert_eq!(auth.bearer(), Some(&expected));
    assert!(matches!(config("console"), Err(ConsoleError::ApiAudience)));
    assert!(matches!(config(" "), Err(ConsoleError::Configuration)));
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
