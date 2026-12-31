//! The broker retains the verified OIDC subject binding. Only an opaque,
//! custody-keyed account fingerprint crosses into Connector control.
use super::{CHATGPT_ISSUER, RESOURCE, openbao_fixture::scoped_token_with_admin};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use std::time::Duration;
use trogon_secrets_service::{
    TenantAccount,
    account_identity::{
        AuthorizedBoundary, FingerprintBoundary, FingerprintInput, ProviderIdentityTuple, provider_account,
    },
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use zeroize::Zeroizing;

#[path = "managed_identity/constants.rs"]
mod managed_identity_constants;
use managed_identity_constants::{KEY, POLICY};

#[derive(serde::Serialize)]
struct CreateHmacKeyRequest {
    r#type: &'static str,
    key_size: u8,
}

#[derive(serde::Serialize)]
struct HmacRequest {
    input: String,
    key_version: u8,
}

pub(super) struct Setup {
    pub address: String,
    pub admin: Zeroizing<String>,
    pub tenant: String,
    pub subject: String,
    pub create: bool,
}

pub(super) struct Identity {
    client: reqwest::Client,
    address: String,
    token: Zeroizing<String>,
    tenant: TenantAccount,
    subject: ProviderIdentityTuple,
}

impl Setup {
    pub(super) async fn open(self) -> Result<Option<Identity>, ()> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| ())?;
        let url = format!("{}/v1/token-set-test/keys/{KEY}", self.address);
        let read = || client.get(&url).header("X-Vault-Token", self.admin.as_str()).send();
        let mut info = read().await.map_err(|_| ())?;
        if info.status() == reqwest::StatusCode::NOT_FOUND {
            if !self.create {
                // Only legacy disconnect may proceed with no identity key.
                // Enrollment and normal recovery both require an account.
                return Ok(None);
            }
            client
                .post(&url)
                .header("X-Vault-Token", self.admin.as_str())
                .json(&CreateHmacKeyRequest {
                    r#type: "hmac",
                    key_size: 32,
                })
                .send()
                .await
                .map_err(|_| ())?
                .error_for_status()
                .map_err(|_| ())?;
            info = read().await.map_err(|_| ())?;
        }
        let doc: serde_json::Value = info.error_for_status().map_err(|_| ())?.json().await.map_err(|_| ())?;
        let data = &doc["data"];
        if data["type"] != "hmac"
            || data["name"] != KEY
            || data["latest_version"] != 1
            || data["exportable"] != false
            || data["deletion_allowed"] != false
        {
            return Err(());
        }
        let token = scoped_token_with_admin(
            &client,
            &self.address,
            &self.admin,
            Duration::from_secs(120),
            "provider-identity",
            POLICY,
        )
        .await?;
        if URL_SAFE_NO_PAD.decode(&self.subject).map_err(|_| ())?.len() != 32 {
            return Err(());
        }
        let subject = ProviderIdentityTuple::new(self.subject, None, None, None, None).map_err(|_| ())?;
        Ok(Some(Identity {
            client,
            address: self.address,
            token,
            tenant: TenantAccount::parse(&self.tenant).map_err(|_| ())?,
            subject,
        }))
    }
}

impl Identity {
    pub(super) async fn account(&self, connection: &Connection) -> Result<types::ProviderAccount, ()> {
        let boundary = FingerprintBoundary::from_authorized_state(AuthorizedBoundary {
            tenant: self.tenant.clone(),
            custody_project_id: connection.resource_parent.project_id.value.clone(),
            owner: connection.owner.as_option().cloned().ok_or(())?,
            connector_release: connection.connector_release_ref.as_option().cloned().ok_or(())?,
            provider_app: connection.provider_app_ref.as_option().cloned().ok_or(())?,
            exact_issuer: CHATGPT_ISSUER.into(),
            canonical_resource: Some(RESOURCE.into()),
            subject_kind: types::ProviderSubjectKind::User,
        })
        .map_err(|_| ())?;
        let framed = FingerprintInput::new(1, boundary, self.subject.clone())
            .map_err(|_| ())?
            .frame()
            .map_err(|_| ())?;
        let document: serde_json::Value = self
            .client
            .post(format!("{}/v1/token-set-test/hmac/{KEY}/sha2-256", self.address))
            .header("X-Vault-Token", self.token.as_str())
            .json(&HmacRequest {
                input: STANDARD.encode(framed),
                key_version: 1,
            })
            .send()
            .await
            .map_err(|_| ())?
            .error_for_status()
            .map_err(|_| ())?
            .json()
            .await
            .map_err(|_| ())?;
        let output = document["data"]["hmac"]
            .as_str()
            .and_then(|value| value.strip_prefix("vault:v1:"))
            .ok_or(())?;
        let value = STANDARD.decode(output).map_err(|_| ())?;
        if value.len() != 32 {
            return Err(());
        }
        provider_account(
            types::ProviderSubjectKind::User,
            types::ProviderAccountFingerprint { value, generation: 1 },
            &self.subject,
        )
        .map_err(|_| ())
    }
}
