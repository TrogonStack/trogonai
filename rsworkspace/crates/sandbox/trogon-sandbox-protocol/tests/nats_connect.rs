mod nats_common;

use trogon_nats::test_support::ConfigFileTestServer;
use trogon_sandbox_protocol::NatsConnectError;
use trogon_sandbox_protocol::nats_connect::{connect, connect_persistent};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the rendered message is the contract under test; typed variants are matched separately"
    )
)]
async fn an_unparseable_url_is_an_invalid_url_error() -> TestResult {
    let error = connect("not a url").await.err().ok_or("expected an error")?;
    assert!(matches!(error, NatsConnectError::InvalidUrl(_)));
    assert!(error.to_string().starts_with("invalid NATS URL"));
    Ok(())
}

#[tokio::test]
async fn an_unreachable_server_is_a_connect_error() -> TestResult {
    let error = connect("nats://127.0.0.1:1").await.err().ok_or("expected an error")?;
    assert!(matches!(error, NatsConnectError::Connect(_)));
    Ok(())
}

#[tokio::test]
async fn connects_without_credentials() -> TestResult {
    let server = nats_common::Server::start().await;
    let client = connect(&server.url()).await?;
    client.flush().await?;
    Ok(())
}

#[tokio::test]
async fn userinfo_in_the_url_authenticates_as_user_and_password() -> TestResult {
    let server = nats_common::Server::start_with_config(
        "authorization { users = [ { user: \"alice\", password: \"s3cret\" } ] }\n",
    )
    .await;
    let url = server.url().replacen("nats://", "nats://alice:s3cret@", 1);
    let client = connect(&url).await?;
    client.flush().await?;

    let rejected = server.url().replacen("nats://", "nats://alice:wrong@", 1);
    assert!(connect(&rejected).await.is_err());
    Ok(())
}

#[tokio::test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the rendered message is the contract under test; typed variants are matched separately"
    )
)]
async fn a_user_without_a_password_is_refused() -> TestResult {
    let error = connect("nats://alice@127.0.0.1:4222")
        .await
        .err()
        .ok_or("expected an error")?;
    assert!(matches!(error, NatsConnectError::MissingPassword(_)));
    assert!(error.to_string().contains("no password"));
    Ok(())
}

#[tokio::test]
async fn a_tls_url_requires_tls_and_reports_an_unreachable_server() -> TestResult {
    let error = connect("tls://127.0.0.1:1").await.err().ok_or("expected an error")?;
    assert!(matches!(error, NatsConnectError::Connect(_)));
    Ok(())
}

#[tokio::test]
async fn a_persistent_connection_without_credentials_connects() -> TestResult {
    let server = nats_common::Server::start().await;
    let client = connect_persistent(&server.url(), None).await?;
    client.flush().await?;
    Ok(())
}

#[tokio::test]
async fn a_persistent_connection_to_an_unreachable_server_fails() -> TestResult {
    let error = connect_persistent("nats://127.0.0.1:1", None)
        .await
        .err()
        .ok_or("expected an error")?;
    assert!(matches!(error, NatsConnectError::Connect(_)));
    Ok(())
}

#[tokio::test]
async fn a_persistent_connection_authenticates_with_url_userinfo() -> TestResult {
    let server = nats_common::Server::start_with_config(
        "authorization { users = [ { user: \"alice\", password: \"s3cret\" } ] }\n",
    )
    .await;
    let url = server.url().replacen("nats://", "nats://alice:s3cret@", 1);
    let client = connect_persistent(&url, None).await?;
    client.flush().await?;
    Ok(())
}

#[tokio::test]
async fn a_creds_file_alongside_url_userinfo_is_refused() -> TestResult {
    let creds = tempfile::NamedTempFile::new()?;
    let error = connect_persistent("nats://alice:s3cret@127.0.0.1:4222", Some(creds.path()))
        .await
        .err()
        .ok_or("expected an error")?;
    assert!(matches!(error, NatsConnectError::ConflictingCredentials));
    Ok(())
}

#[tokio::test]
async fn a_missing_creds_file_is_refused_before_dialing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let error = connect_persistent("nats://127.0.0.1:1", Some(&dir.path().join("absent.creds")))
        .await
        .err()
        .ok_or("expected an error")?;
    assert!(matches!(
        error,
        NatsConnectError::Connect(trogon_nats::ConnectError::InvalidCredentials(_))
    ));
    Ok(())
}

#[tokio::test]
async fn a_creds_file_authenticates_against_a_jwt_account_server() -> TestResult {
    let accounts = jwt_accounts::OperatorAccounts::generate()?;
    let server = ConfigFileTestServer::start(
        &accounts.server_config(),
        &[(jwt_accounts::OPERATOR_JWT_PATH, accounts.operator_jwt.as_bytes())],
    )
    .await;
    let url = format!("nats://{}", server.address());
    let creds = tempfile::NamedTempFile::new()?;
    std::fs::write(creds.path(), accounts.user_creds())?;

    let client = connect_persistent(&url, Some(creds.path())).await?;
    client.flush().await?;

    let anonymous = connect_persistent(&url, None).await;
    assert!(
        anonymous.is_err(),
        "a JWT account server must refuse a client without credentials"
    );
    Ok(())
}

mod jwt_accounts {
    use nats_jwt_rs::account::Account;
    use nats_jwt_rs::operator::Operator;
    use nats_jwt_rs::user::User;

    pub const OPERATOR_JWT_PATH: &str = "/etc/nats/operator.jwt";

    /// An operator with a system account and one application account holding one user.
    pub struct OperatorAccounts {
        pub operator_jwt: String,
        system_account: String,
        account_jwts: Vec<(String, String)>,
        user_jwt: String,
        user_seed: String,
    }

    impl OperatorAccounts {
        pub fn generate() -> Result<Self, Box<dyn std::error::Error>> {
            let operator = nkeys::KeyPair::new_operator();
            let system = nkeys::KeyPair::new_account();
            let app = nkeys::KeyPair::new_account();
            let user = nkeys::KeyPair::new_user();

            let mut operator_claims = Operator::new_claims("sandbox-it".to_owned(), operator.public_key());
            operator_claims.nats.system_account = Some(system.public_key());
            let account_jwts = [("SYS", &system), ("APP", &app)]
                .into_iter()
                .map(|(name, account)| {
                    let claims = Account::new_claims(name.to_owned(), account.public_key());
                    Ok((account.public_key(), claims.encode(&operator)?))
                })
                .collect::<Result<_, Box<dyn std::error::Error>>>()?;
            let user_claims = User::new_claims("worker".to_owned(), user.public_key());

            Ok(Self {
                operator_jwt: operator_claims.encode(&operator)?,
                system_account: system.public_key(),
                account_jwts,
                user_jwt: user_claims.encode(&app)?,
                user_seed: user.seed()?,
            })
        }

        pub fn server_config(&self) -> String {
            let preload: String = self
                .account_jwts
                .iter()
                .map(|(account, jwt)| format!("  {account}: \"{jwt}\"\n"))
                .collect();
            format!(
                "operator: \"{OPERATOR_JWT_PATH}\"\nsystem_account: {}\nresolver: MEMORY\nresolver_preload: {{\n{preload}}}\n",
                self.system_account
            )
        }

        /// The user's JWT and seed in the credentials file format `nsc` writes.
        pub fn user_creds(&self) -> String {
            format!(
                "-----BEGIN NATS USER JWT-----\n{}\n------END NATS USER JWT------\n\n-----BEGIN USER NKEY SEED-----\n{}\n------END USER NKEY SEED------\n",
                self.user_jwt, self.user_seed
            )
        }
    }
}
