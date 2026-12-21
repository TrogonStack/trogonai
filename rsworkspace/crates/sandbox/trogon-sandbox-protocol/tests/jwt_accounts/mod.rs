//! NATS operator, account and user JWTs for a test server that uses JWT accounts.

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
