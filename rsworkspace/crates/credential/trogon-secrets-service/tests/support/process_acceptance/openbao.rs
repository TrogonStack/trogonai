use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use base64::{Engine as _, engine::general_purpose};
use reqwest::{Method, StatusCode, Url};
use serde_json::{Value, json};
use testcontainers_modules::testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor},
};
use trogon_credential_domain::{AuditCorrelationId, CredentialOwnerId, CredentialStatus};
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, Dek, KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding,
    KeyCapability, KeyOperationError, KeyPurpose, KeyRef, KeyState, KeyUseDenialReason, ResourceId, ResourceTypeId,
    TenantId, UnwrapDek, WrapDek,
};
use trogon_key_management_openbao::OpenBaoTransit;
use trogon_nats::test_support::{published_port, start_tied};
use trogon_secret_store::{
    OpenBaoAppRole, OpenBaoChildTokens, OpenBaoMount, OpenBaoPolicyName, OpenBaoTokenRole, OpenBaoTokenSetMaterial,
    OpenBaoTransport, SecretDestroyReason, SecretStoreCorrelatedStageDestroy, SecretStoreCreateTokenSet,
    SecretStoreTokenSetGet, TokenSetCreateError, TokenSetCreatePolicy, TokenSetId, TokenSetLocator, TokenSetStoreError,
};
use trogon_std::SecretString;
use trogon_std::fs::SystemFs;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{FixtureResult, FixtureWorkspace, fixture_error};

const OPENBAO_IMAGE: &str = "openbao/openbao";
const OPENBAO_IMAGE_TAG: &str = "2.5.5";
const OPENBAO_PORT: u16 = 8200;
const KV_MOUNT: &str = "native-fixture-kv";
const TRANSIT_MOUNT: &str = "native-fixture-transit";
const TRANSIT_KEY: &str = "fixture-kms-key";
const BROKER_APPROLE: &str = "fixture-broker";
const KMS_VALIDATION_APPROLE: &str = "fixture-kms-validation";
const BROKER_LOGIN_POLICY: &str = "fixture_broker_login";
const BROKER_READ_POLICY: &str = "fixture_broker_read";
const BROKER_WRITE_POLICY: &str = "fixture_broker_write";
const BROKER_CREATE_POLICY: &str = "fixture_broker_stage_create";
const BROKER_DESTROY_POLICY: &str = "fixture_broker_stage_destroy";
const KMS_VALIDATION_LOGIN_POLICY: &str = "fixture_kms_validation_login";
const KMS_VALIDATION_POLICY: &str = "fixture_kms_validation";
const KMS_DATA_PLANE_POLICY: &str = "fixture_kms_data_plane";
const BROKER_READ_ROLE: &str = "fixture_broker_read";
const BROKER_WRITE_ROLE: &str = "fixture_broker_write";
const BROKER_CREATE_ROLE: &str = "fixture_broker_stage_create";
const BROKER_DESTROY_ROLE: &str = "fixture_broker_stage_destroy";
const KMS_VALIDATION_ROLE: &str = "fixture_kms_validation";
const KMS_DATA_PLANE_ROLE: &str = "fixture-kms-data-plane";
const KMS_JWT_ISSUER: &str = "https://fixture-issuer.example";
const KMS_JWT_SUBJECT: &str = "fixture-credential-broker";
const KMS_JWT_AUDIENCE: &str = "fixture-key-custody";
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenBaoScope {
    pub token_role: String,
    pub policy: String,
}

impl OpenBaoScope {
    pub fn child_tokens(&self) -> FixtureResult<OpenBaoChildTokens> {
        Ok(OpenBaoChildTokens::new(
            OpenBaoTokenRole::new(&self.token_role)?,
            OpenBaoPolicyName::new(&self.policy)?,
        ))
    }
}

pub struct OpenBaoAppRoleFixture {
    pub role_id: String,
    pub secret_id_file: std::path::PathBuf,
}

impl OpenBaoAppRoleFixture {
    pub fn approle(&self) -> Result<OpenBaoAppRole, trogon_secret_store::OpenBaoAppRoleError> {
        OpenBaoAppRole::from_secret_id_file(&self.role_id, &self.secret_id_file, Arc::new(SystemFs))
    }

    pub async fn login_token(&self, http: &reqwest::Client, address: &Url) -> FixtureResult<Zeroizing<String>> {
        let secret_id = Zeroizing::new(std::fs::read_to_string(&self.secret_id_file)?);
        let body = json!({
            "role_id": self.role_id,
            "secret_id": secret_id.trim(),
        });
        let response = send_json(
            http,
            Method::POST,
            api_url(address, "auth/approle/login")?,
            None,
            Some(&body),
        )
        .await?;
        Ok(Zeroizing::new(
            required_string(&response, "/auth/client_token")?.to_owned(),
        ))
    }

    pub async fn child_token(
        &self,
        http: &reqwest::Client,
        address: &Url,
        scope: &OpenBaoScope,
        login_token: &str,
    ) -> FixtureResult<Zeroizing<String>> {
        let response = send_json(
            http,
            Method::POST,
            api_url(address, &format!("auth/token/create/{}", scope.token_role))?,
            Some(login_token),
            Some(&json!({"policies": [scope.policy]})),
        )
        .await?;
        Ok(Zeroizing::new(
            required_string(&response, "/auth/client_token")?.to_owned(),
        ))
    }
}

pub struct OpenBaoPreflightReceipt {
    pub address: String,
    pub kv_mount: String,
    pub transit_mount: String,
    pub broker_role: String,
    pub kms_validation_role: String,
    pub kms_data_plane_role: String,
}

pub struct KmsProvisioning {
    pub validation: OpenBaoAppRoleFixture,
    pub validation_scope: OpenBaoScope,
    pub data_plane_jwt_file: PathBuf,
}

pub struct OpenBaoProvisioning {
    _container: ContainerAsync<GenericImage>,
    pub http: reqwest::Client,
    pub address: Url,
    pub kv_mount: OpenBaoMount,
    pub transit_mount: String,
    pub transit_key: String,
    pub broker: OpenBaoAppRoleFixture,
    pub broker_read_scope: OpenBaoScope,
    pub broker_write_scope: OpenBaoScope,
    pub broker_create_scope: OpenBaoScope,
    pub broker_destroy_scope: OpenBaoScope,
    pub kms: KmsProvisioning,
}

impl OpenBaoProvisioning {
    pub async fn start(workspace: &FixtureWorkspace) -> FixtureResult<Self> {
        let root_token = Zeroizing::new(format!("fixture-root-{}", Uuid::new_v4().simple()));
        let container = start_tied(|| {
            GenericImage::new(OPENBAO_IMAGE, OPENBAO_IMAGE_TAG)
                .with_wait_for(WaitFor::message_on_stdout(
                    "Development mode should NOT be used in production",
                ))
                .with_exposed_port(OPENBAO_PORT.tcp())
                .with_cmd(vec![
                    "server".to_owned(),
                    "-dev".to_owned(),
                    format!("-dev-root-token-id={}", root_token.as_str()),
                    "-dev-listen-address=0.0.0.0:8200".to_owned(),
                ])
        })
        .await?;
        let port = published_port(&container, OPENBAO_PORT).await;
        let address = Url::parse(&format!("http://127.0.0.1:{port}"))?;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        wait_until_ready(&http, &address).await?;
        let broker_read_scope = OpenBaoScope {
            token_role: BROKER_READ_ROLE.to_owned(),
            policy: BROKER_READ_POLICY.to_owned(),
        };
        let broker_write_scope = OpenBaoScope {
            token_role: BROKER_WRITE_ROLE.to_owned(),
            policy: BROKER_WRITE_POLICY.to_owned(),
        };
        let broker_create_scope = OpenBaoScope {
            token_role: BROKER_CREATE_ROLE.to_owned(),
            policy: BROKER_CREATE_POLICY.to_owned(),
        };
        let broker_destroy_scope = OpenBaoScope {
            token_role: BROKER_DESTROY_ROLE.to_owned(),
            policy: BROKER_DESTROY_POLICY.to_owned(),
        };
        let broker = provision(&http, &address, &root_token, workspace).await?;
        Ok(Self {
            _container: container,
            http,
            address,
            kv_mount: OpenBaoMount::new(KV_MOUNT)?,
            transit_mount: TRANSIT_MOUNT.to_owned(),
            transit_key: TRANSIT_KEY.to_owned(),
            broker: broker.0,
            broker_read_scope,
            broker_write_scope,
            broker_create_scope,
            broker_destroy_scope,
            kms: broker.1,
        })
    }

    pub async fn verify(&self) -> FixtureResult<OpenBaoPreflightReceipt> {
        let broker_login = self.broker.login_token(&self.http, &self.address).await?;
        let read_token = self
            .broker
            .child_token(&self.http, &self.address, &self.broker_read_scope, &broker_login)
            .await?;
        let write_token = self
            .broker
            .child_token(&self.http, &self.address, &self.broker_write_scope, &broker_login)
            .await?;
        let kms_validation_login = self.kms.validation.login_token(&self.http, &self.address).await?;
        let kms_validation_token = self
            .kms
            .validation
            .child_token(
                &self.http,
                &self.address,
                &self.kms.validation_scope,
                &kms_validation_login,
            )
            .await?;
        let jwt = Zeroizing::new(std::fs::read_to_string(&self.kms.data_plane_jwt_file)?);
        let login = send_json(
            &self.http,
            Method::POST,
            api_url(&self.address, "auth/jwt/login")?,
            None,
            Some(&json!({"role": KMS_DATA_PLANE_ROLE, "jwt": jwt.trim()})),
        )
        .await?;
        let kms_data_plane_token = Zeroizing::new(required_string(&login, "/auth/client_token")?.to_owned());

        let kv_probe = format!("{}/data/trogonai/fixture-owner/token-sets/fixture-probe", self.kv_mount);
        expect_status(
            &self.http,
            Method::GET,
            api_url(&self.address, &kv_probe)?,
            Some(&broker_login),
            None,
            StatusCode::FORBIDDEN,
        )
        .await?;
        expect_status(
            &self.http,
            Method::GET,
            api_url(&self.address, &kv_probe)?,
            Some(&kms_validation_token),
            None,
            StatusCode::FORBIDDEN,
        )
        .await?;
        expect_status(
            &self.http,
            Method::GET,
            api_url(&self.address, &kv_probe)?,
            Some(&kms_data_plane_token),
            None,
            StatusCode::FORBIDDEN,
        )
        .await?;
        expect_status(
            &self.http,
            Method::POST,
            api_url(
                &self.address,
                &format!("{}/encrypt/{}", self.transit_mount, self.transit_key),
            )?,
            Some(&broker_login),
            Some(&json!({})),
            StatusCode::FORBIDDEN,
        )
        .await?;
        let key_path = format!("{}/keys/{}", self.transit_mount, self.transit_key);
        let config_path = format!("{}/config/keys", self.transit_mount);
        expect_status(
            &self.http,
            Method::GET,
            api_url(&self.address, &config_path)?,
            Some(&kms_validation_token),
            None,
            StatusCode::OK,
        )
        .await?;
        expect_status(
            &self.http,
            Method::GET,
            api_url(&self.address, &config_path)?,
            Some(&kms_data_plane_token),
            None,
            StatusCode::FORBIDDEN,
        )
        .await?;
        expect_status(
            &self.http,
            Method::GET,
            api_url(&self.address, &key_path)?,
            Some(&kms_validation_token),
            None,
            StatusCode::OK,
        )
        .await?;
        expect_status(
            &self.http,
            Method::GET,
            api_url(&self.address, &key_path)?,
            Some(&kms_data_plane_token),
            None,
            StatusCode::FORBIDDEN,
        )
        .await?;
        expect_status(
            &self.http,
            Method::GET,
            api_url(&self.address, "sys/health")?,
            Some(&kms_validation_token),
            None,
            StatusCode::OK,
        )
        .await?;
        self.verify_token_sets(&read_token, &write_token).await?;
        self.verify_stage_custody().await?;
        self.verify_transit(&kms_validation_token, true).await?;
        self.verify_transit(&kms_data_plane_token, false).await?;
        Ok(OpenBaoPreflightReceipt {
            address: self.address.to_string(),
            kv_mount: self.kv_mount.to_string(),
            transit_mount: self.transit_mount.clone(),
            broker_role: BROKER_APPROLE.to_owned(),
            kms_validation_role: KMS_VALIDATION_APPROLE.to_owned(),
            kms_data_plane_role: KMS_DATA_PLANE_ROLE.to_owned(),
        })
    }

    async fn verify_stage_custody(&self) -> FixtureResult<()> {
        let material = OpenBaoTokenSetMaterial::login_with_scopes(
            self.address.as_str(),
            OpenBaoTransport::PlaintextAllowed,
            self.kv_mount.clone(),
            self.broker.approle()?,
            self.broker_read_scope.child_tokens()?,
            self.broker_write_scope.child_tokens()?,
        )
        .await?;
        let creator = material.creator(self.broker_create_scope.child_tokens()?);
        let owner = CredentialOwnerId::new(format!("fixture-owner-{}", Uuid::new_v4().simple()))?;
        let id = TokenSetId::new(Uuid::new_v4().simple().to_string())?;
        let staged = TokenSetLocator::staged(owner.clone(), id.clone());
        let live = TokenSetLocator::live(owner, id);
        let correlation = AuditCorrelationId::new("process-fixture-stage-create")?;
        let value = SecretString::new(Uuid::new_v4().simple().to_string())?;
        let created = creator
            .create_token_set(&staged, value.clone(), TokenSetCreatePolicy::Staged, &correlation)
            .await?;
        let observed = material.get_token_set(&created, &correlation).await?;
        if observed
            .as_plaintext()
            .is_none_or(|observed| observed.as_str() != value.as_str())
        {
            return Err(fixture_error(
                "the Broker's scoped read did not return the staged version",
            ));
        }
        if !matches!(
            creator
                .create_token_set(&live, value, TokenSetCreatePolicy::Live, &correlation)
                .await,
            Err(TokenSetCreateError::Unavailable)
        ) {
            return Err(fixture_error(
                "the stage creation role was not confined to the staged path",
            ));
        }
        let destroyer = material.stage_destroyer(self.broker_destroy_scope.child_tokens()?);
        let cleanup_correlation = AuditCorrelationId::new("process-fixture-stage-cleanup")?;
        let reason = SecretDestroyReason::new("discarded fixture stage")?;
        destroyer
            .destroy_staged_token_set(&created, &reason, &cleanup_correlation)
            .await?;
        if !matches!(
            material.get_token_set(&created, &cleanup_correlation).await,
            Err(TokenSetStoreError::Unreadable {
                status: CredentialStatus::Destroyed,
                ..
            })
        ) {
            return Err(fixture_error(
                "the staged envelope remained readable after scoped cleanup",
            ));
        }
        Ok(())
    }

    async fn verify_token_sets(&self, read_token: &str, write_token: &str) -> FixtureResult<()> {
        let owner = format!("fixture-owner-{}", Uuid::new_v4().simple());
        let token_id = Uuid::new_v4().simple().to_string();
        let metadata_path = format!("{}/metadata/trogonai/{owner}/token-sets/{token_id}", self.kv_mount);
        let data_path = format!("{}/data/trogonai/{owner}/token-sets/{token_id}", self.kv_mount);
        send_json(
            &self.http,
            Method::POST,
            api_url(&self.address, &metadata_path)?,
            Some(write_token),
            Some(&json!({"cas_required": true, "max_versions": 2})),
        )
        .await?;
        let first = Uuid::new_v4().simple().to_string();
        send_json(
            &self.http,
            Method::POST,
            api_url(&self.address, &data_path)?,
            Some(write_token),
            Some(&json!({"data": {"value": first}, "options": {"cas": 0}})),
        )
        .await?;
        let read = send_json(
            &self.http,
            Method::GET,
            api_url(&self.address, &format!("{data_path}?version=1"))?,
            Some(read_token),
            None,
        )
        .await?;
        if required_string(&read, "/data/data/value")? != first {
            return Err(fixture_error("the KV v2 read did not return the written fixture value"));
        }
        let denied = Uuid::new_v4().simple().to_string();
        expect_status(
            &self.http,
            Method::POST,
            api_url(&self.address, &data_path)?,
            Some(read_token),
            Some(&json!({"data": {"value": denied}, "options": {"cas": 1}})),
            StatusCode::FORBIDDEN,
        )
        .await?;
        let second = Uuid::new_v4().simple().to_string();
        send_json(
            &self.http,
            Method::POST,
            api_url(&self.address, &data_path)?,
            Some(write_token),
            Some(&json!({"data": {"value": second}, "options": {"cas": 1}})),
        )
        .await?;
        Ok(())
    }

    async fn verify_transit(&self, token: &str, validate_mount: bool) -> FixtureResult<()> {
        let key = KeyRef::new(TRANSIT_KEY)?;
        let tenant = TenantId::new("fixture-tenant")?;
        let purpose = KeyPurpose::new("fixture-purpose")?;
        let binding = AuthenticatedBinding::new(
            tenant.clone(),
            ResourceTypeId::new("fixture-resource")?,
            ResourceId::new("fixture-resource-1")?,
            purpose.clone(),
            BindingVersion::new(1)?,
        );
        let admission = FixtureAdmission {
            binding: KeyBinding::new(
                key.clone(),
                tenant,
                purpose,
                KeyState::Active,
                KeyAdmission::Enabled,
                KeyBackendLifecycle::Active,
                vec![KeyCapability::EnvelopeWrapping],
            ),
        };
        let mut transit = OpenBaoTransit::new(
            self.address.clone(),
            Zeroizing::new(token.to_owned()),
            Duration::from_secs(5),
            admission,
        )?;
        transit.bind_key(key.clone(), self.transit_mount.clone(), self.transit_key.clone())?;
        if validate_mount {
            transit.validate_mount(&self.transit_mount).await?;
        }
        let mut dek_bytes = [0_u8; 32];
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        dek_bytes[..16].copy_from_slice(first.as_bytes());
        dek_bytes[16..].copy_from_slice(second.as_bytes());
        let expected = dek_bytes;
        let dek = Dek::from_bytes(Zeroizing::new(dek_bytes));
        let wrapped = transit.wrap_dek(&key, dek, &binding).await?;
        let unwrapped = transit.unwrap_dek(&key, &wrapped, &binding).await?;
        if unwrapped.expose() != &expected {
            return Err(fixture_error("Transit did not round-trip the fixture DEK"));
        }
        Ok(())
    }
}

struct FixtureAdmission {
    binding: KeyBinding,
}

impl KeyAdmissionView for FixtureAdmission {
    async fn binding(&self, key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        if key == self.binding.key_ref() {
            Ok(self.binding.clone())
        } else {
            Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))
        }
    }
}

async fn provision(
    http: &reqwest::Client,
    address: &Url,
    root_token: &str,
    workspace: &FixtureWorkspace,
) -> FixtureResult<(OpenBaoAppRoleFixture, KmsProvisioning)> {
    root_json(
        http,
        address,
        root_token,
        Method::POST,
        "sys/auth/approle",
        Some(json!({"type": "approle"})),
    )
    .await?;
    root_json(
        http,
        address,
        root_token,
        Method::POST,
        &format!("sys/mounts/{KV_MOUNT}"),
        Some(json!({"type": "kv", "options": {"version": "2"}})),
    )
    .await?;
    root_json(
        http,
        address,
        root_token,
        Method::POST,
        &format!("sys/mounts/{TRANSIT_MOUNT}"),
        Some(json!({"type": "transit"})),
    )
    .await?;
    root_json(
        http,
        address,
        root_token,
        Method::POST,
        &format!("{TRANSIT_MOUNT}/config/keys"),
        Some(json!({"disable_upsert": true})),
    )
    .await?;
    root_json(
        http,
        address,
        root_token,
        Method::POST,
        &format!("{TRANSIT_MOUNT}/keys/{TRANSIT_KEY}"),
        Some(json!({"type": "aes256-gcm96"})),
    )
    .await?;

    for (name, policy) in [
        (
            BROKER_LOGIN_POLICY,
            token_login_policy(&[
                BROKER_READ_ROLE,
                BROKER_WRITE_ROLE,
                BROKER_CREATE_ROLE,
                BROKER_DESTROY_ROLE,
            ]),
        ),
        (BROKER_READ_POLICY, token_read_policy(KV_MOUNT)),
        (BROKER_WRITE_POLICY, token_write_policy(KV_MOUNT)),
        (BROKER_CREATE_POLICY, stage_create_policy(KV_MOUNT)),
        (BROKER_DESTROY_POLICY, stage_destroy_policy(KV_MOUNT)),
        (KMS_VALIDATION_LOGIN_POLICY, token_login_policy(&[KMS_VALIDATION_ROLE])),
        (KMS_VALIDATION_POLICY, transit_policy(TRANSIT_MOUNT, TRANSIT_KEY, true)),
        (KMS_DATA_PLANE_POLICY, transit_policy(TRANSIT_MOUNT, TRANSIT_KEY, false)),
    ] {
        put_policy(http, address, root_token, name, &policy).await?;
    }
    for (role, policy) in [
        (BROKER_READ_ROLE, BROKER_READ_POLICY),
        (BROKER_WRITE_ROLE, BROKER_WRITE_POLICY),
        (BROKER_CREATE_ROLE, BROKER_CREATE_POLICY),
        (BROKER_DESTROY_ROLE, BROKER_DESTROY_POLICY),
        (KMS_VALIDATION_ROLE, KMS_VALIDATION_POLICY),
    ] {
        put_token_role(http, address, root_token, role, policy).await?;
    }
    let broker = put_approle(
        http,
        address,
        root_token,
        workspace,
        BROKER_APPROLE,
        BROKER_LOGIN_POLICY,
    )
    .await?;
    let validation = put_approle(
        http,
        address,
        root_token,
        workspace,
        KMS_VALIDATION_APPROLE,
        KMS_VALIDATION_LOGIN_POLICY,
    )
    .await?;
    let data_plane_jwt_file = provision_data_plane_jwt(http, address, root_token, workspace).await?;
    Ok((
        broker,
        KmsProvisioning {
            validation,
            validation_scope: OpenBaoScope {
                token_role: KMS_VALIDATION_ROLE.to_owned(),
                policy: KMS_VALIDATION_POLICY.to_owned(),
            },
            data_plane_jwt_file,
        },
    ))
}

async fn provision_data_plane_jwt(
    http: &reqwest::Client,
    address: &Url,
    root_token: &str,
    workspace: &FixtureWorkspace,
) -> FixtureResult<PathBuf> {
    let signing_key = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)?;
    let public_key = signing_key.public_key().as_der()?;
    let public_key_pem = format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        general_purpose::STANDARD.encode(public_key.as_ref())
    );
    let role_path = format!("auth/jwt/role/{KMS_DATA_PLANE_ROLE}");
    for (path, body) in [
        ("sys/auth/jwt", json!({"type": "jwt"})),
        (
            "auth/jwt/config",
            json!({
                "jwt_validation_pubkeys": [public_key_pem],
                "jwt_supported_algs": ["ES256"],
                "bound_issuer": KMS_JWT_ISSUER,
            }),
        ),
        (
            &role_path,
            json!({
                "role_type": "jwt",
                "bound_subject": KMS_JWT_SUBJECT,
                "bound_audiences": [KMS_JWT_AUDIENCE],
                "user_claim": "sub",
                "token_policies": [KMS_DATA_PLANE_POLICY],
                "token_no_default_policy": true,
                "token_ttl": "5m",
            }),
        ),
    ] {
        root_json(http, address, root_token, Method::POST, path, Some(body)).await?;
    }
    let wrong_audience = data_plane_assertion(&signing_key, "different-fixture-audience")?;
    expect_status(
        http,
        Method::POST,
        api_url(address, "auth/jwt/login")?,
        None,
        Some(&json!({"role": KMS_DATA_PLANE_ROLE, "jwt": wrong_audience.as_str()})),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let assertion = data_plane_assertion(&signing_key, KMS_JWT_AUDIENCE)?;
    Ok(workspace.write_secret("kms-data-plane.jwt", &assertion)?)
}

fn data_plane_assertion(signing_key: &EcdsaKeyPair, audience: &str) -> FixtureResult<Zeroizing<String>> {
    let encoding = &general_purpose::URL_SAFE_NO_PAD;
    let header = encoding.encode(br#"{"alg":"ES256","typ":"JWT"}"#);
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let claims = encoding.encode(serde_json::to_vec(&json!({
        "iss": KMS_JWT_ISSUER,
        "sub": KMS_JWT_SUBJECT,
        "aud": [audience],
        "iat": now,
        "exp": now + 300,
    }))?);
    let input = format!("{header}.{claims}");
    let signature = signing_key.sign(&SystemRandom::new(), input.as_bytes())?;
    Ok(Zeroizing::new(format!(
        "{input}.{}",
        encoding.encode(signature.as_ref())
    )))
}

fn token_login_policy(roles: &[&str]) -> String {
    let mut policy = String::new();
    for role in roles {
        policy.push_str(&format!(
            "path \"auth/token/create/{role}\" {{ capabilities = [\"update\"] }}\n"
        ));
    }
    policy.push_str("path \"auth/token/renew-self\" { capabilities = [\"update\"] }\n");
    policy.push_str("path \"auth/token/lookup-self\" { capabilities = [\"read\"] }\n");
    policy
}

fn token_read_policy(mount: &str) -> String {
    format!(
        "path \"{mount}/data/trogonai/+/token-sets/*\" {{ capabilities = [\"read\"] }}\n\
         path \"{mount}/metadata/trogonai/+/token-sets/*\" {{ capabilities = [\"read\", \"list\"] }}\n"
    )
}

fn token_write_policy(mount: &str) -> String {
    format!(
        "path \"{mount}/data/trogonai/+/token-sets/*\" {{ capabilities = [\"create\", \"read\", \"update\"] }}\n\
         path \"{mount}/metadata/trogonai/+/token-sets/*\" {{ capabilities = [\"create\", \"read\", \"update\", \"list\"] }}\n\
         path \"{mount}/destroy/trogonai/+/token-sets/*\" {{ capabilities = [\"update\"] }}\n"
    )
}

fn stage_create_policy(mount: &str) -> String {
    format!(
        "path \"{mount}/data/trogonai/+/token-sets/staged/*\" {{ capabilities = [\"create\", \"update\"] }}\n\
         path \"{mount}/metadata/trogonai/+/token-sets/staged/*\" {{ capabilities = [\"create\", \"read\", \"update\"] }}\n"
    )
}

fn stage_destroy_policy(mount: &str) -> String {
    format!(
        "path \"{mount}/destroy/trogonai/+/token-sets/staged/*\" {{ capabilities = [\"update\"] }}\n\
         path \"{mount}/metadata/trogonai/+/token-sets/staged/*\" {{ capabilities = [\"read\"] }}\n"
    )
}

fn transit_policy(mount: &str, key: &str, validation: bool) -> String {
    let mut policy = format!(
        "path \"{mount}/encrypt/{key}\" {{ capabilities = [\"update\"] }}\n\
         path \"{mount}/decrypt/{key}\" {{ capabilities = [\"update\"] }}\n\
"
    );
    if validation {
        policy.push_str(&format!(
            "path \"{mount}/config/keys\" {{ capabilities = [\"read\"] }}\n\
             path \"{mount}/keys/{key}\" {{ capabilities = [\"read\"] }}\n\
             path \"sys/health\" {{ capabilities = [\"read\"] }}\n"
        ));
    }
    policy
}

async fn put_policy(
    http: &reqwest::Client,
    address: &Url,
    root_token: &str,
    name: &str,
    policy: &str,
) -> FixtureResult<()> {
    root_json(
        http,
        address,
        root_token,
        Method::PUT,
        &format!("sys/policies/acl/{name}"),
        Some(json!({"policy": policy})),
    )
    .await?;
    Ok(())
}

async fn put_token_role(
    http: &reqwest::Client,
    address: &Url,
    root_token: &str,
    name: &str,
    policy: &str,
) -> FixtureResult<()> {
    root_json(
        http,
        address,
        root_token,
        Method::POST,
        &format!("auth/token/roles/{name}"),
        Some(json!({
            "allowed_policies": [policy],
            "orphan": false,
            "renewable": false,
            "token_no_default_policy": true,
            "token_explicit_max_ttl": "10m",
        })),
    )
    .await?;
    Ok(())
}

async fn put_approle(
    http: &reqwest::Client,
    address: &Url,
    root_token: &str,
    workspace: &FixtureWorkspace,
    name: &str,
    login_policy: &str,
) -> FixtureResult<OpenBaoAppRoleFixture> {
    root_json(
        http,
        address,
        root_token,
        Method::POST,
        &format!("auth/approle/role/{name}"),
        Some(json!({
            "token_policies": [login_policy],
            "token_no_default_policy": true,
            "token_ttl": "10m",
            "token_max_ttl": "30m",
        })),
    )
    .await?;
    let role = root_json(
        http,
        address,
        root_token,
        Method::GET,
        &format!("auth/approle/role/{name}/role-id"),
        None,
    )
    .await?;
    let role_id = required_string(&role, "/data/role_id")?.to_owned();
    let secret = root_json(
        http,
        address,
        root_token,
        Method::POST,
        &format!("auth/approle/role/{name}/secret-id"),
        Some(json!({})),
    )
    .await?;
    let secret_id = Zeroizing::new(required_string(&secret, "/data/secret_id")?.to_owned());
    let secret_id_file = workspace.write_secret(&format!("{name}.secret-id"), &secret_id)?;
    Ok(OpenBaoAppRoleFixture {
        role_id,
        secret_id_file,
    })
}

async fn wait_until_ready(http: &reqwest::Client, address: &Url) -> FixtureResult<()> {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(response) = http.get(api_url(address, "sys/health")?).send().await
                && response.status().is_success()
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| fixture_error("OpenBao did not become ready within 15s"))?
}

fn api_url(address: &Url, path: &str) -> FixtureResult<Url> {
    Ok(address.join(&format!("v1/{path}"))?)
}

async fn root_json(
    http: &reqwest::Client,
    address: &Url,
    root_token: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> FixtureResult<Value> {
    send_json(http, method, api_url(address, path)?, Some(root_token), body.as_ref()).await
}

async fn send_json(
    http: &reqwest::Client,
    method: Method,
    url: Url,
    token: Option<&str>,
    body: Option<&Value>,
) -> FixtureResult<Value> {
    let mut request = http.request(method.clone(), url.clone());
    if let Some(token) = token {
        request = request.header("X-Vault-Token", token);
    }
    if let Some(body) = body {
        request = request.json(body);
    }
    let mut response = request.send().await?;
    let status = response.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(fixture_error("OpenBao response exceeded the fixture bound"));
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        return Err(fixture_error(format!(
            "OpenBao {} {} returned {status}",
            method.as_str(),
            url.path()
        )));
    }
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

async fn expect_status(
    http: &reqwest::Client,
    method: Method,
    url: Url,
    token: Option<&str>,
    body: Option<&Value>,
    expected: StatusCode,
) -> FixtureResult<()> {
    let path = url.path().to_owned();
    let mut request = http.request(method, url);
    if let Some(token) = token {
        request = request.header("X-Vault-Token", token);
    }
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().await?;
    if response.status() != expected {
        return Err(fixture_error(format!(
            "OpenBao fixture policy check for {} expected {expected}, got {}",
            path,
            response.status()
        )));
    }
    Ok(())
}

fn required_string<'a>(value: &'a Value, pointer: &str) -> FixtureResult<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| fixture_error(format!("OpenBao response is missing {pointer}")))
}
