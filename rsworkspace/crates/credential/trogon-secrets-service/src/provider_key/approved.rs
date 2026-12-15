//! A browser may select a reviewed enrollment. Only the deployment's approval
//! file can name the mounted key that the custody writer opens.

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use async_nats::jetstream::Context;
use serde::Deserialize;
use trogon_identity_types::SubjectPrincipal;
use trogon_secret_store::{SecretStoreCreate, SecretStoreMetadata};
use trogon_std::fs::SystemFs;
use trogon_std::{ReadFile, SecretString};

use super::{Error, History, Plan, ProviderEndpoint, inventory, plan::Authorized, read_key};
use crate::{ServiceConfig, StaticReleasePolicies, StaticTenantOwners, TenantAccount};

const MAX_APPROVAL_BYTES: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Access {
    enrollments: Vec<Enrollment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    tenant: String,
    person: String,
    project: String,
    secret_ref: String,
    #[serde(default)]
    endpoint: ProviderEndpoint,
    key_file: PathBuf,
}

impl Enrollment {
    fn plan(&self) -> Plan {
        Plan::from_approval(&self.tenant, &self.project, &self.secret_ref, self.endpoint)
    }
}

impl Access {
    fn load(path: &Path) -> Result<Self, Error> {
        Self::read(File::open(path).map_err(|_| Error::Configuration)?)
    }

    fn read(source: impl Read) -> Result<Self, Error> {
        let mut text = String::new();
        if source
            .take(MAX_APPROVAL_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|_| Error::Configuration)?
            > MAX_APPROVAL_BYTES as usize
        {
            return Err(Error::Configuration);
        }
        let access: Self = toml::from_str(&text).map_err(|_| Error::Configuration)?;
        let mut slots = BTreeSet::new();
        for row in &access.enrollments {
            if !row.key_file.is_absolute()
                || row.key_file.file_name().is_none()
                || row.key_file.components().any(|part| part == Component::ParentDir)
                || !slots.insert((&row.tenant, &row.secret_ref))
            {
                return Err(Error::Configuration);
            }
            SubjectPrincipal::from_tokens("person", &row.person).map_err(|_| Error::Configuration)?;
            row.plan().identity().map_err(|_| Error::Configuration)?;
        }
        Ok(access)
    }
}

pub(super) fn validate_access(access: &Path) -> Result<(), Error> {
    Access::load(access).map(|_| ())
}

#[derive(Clone)]
struct Request {
    tenant: TenantAccount,
    person: String,
    project: String,
    reference: String,
}

struct Approval {
    slot: Authorized,
    key_file: PathBuf,
}

impl Request {
    fn authorize(&self, access: Access, config: &ServiceConfig, fs: &impl ReadFile) -> Result<Approval, Error> {
        let row = access
            .enrollments
            .into_iter()
            .find(|row| {
                row.tenant == self.tenant.as_str()
                    && row.person == self.person
                    && row.project == self.project
                    && row.secret_ref == self.reference
            })
            .ok_or(Error::Denied)?;
        let owners = StaticTenantOwners::load(&config.tenant_owners_file, fs).map_err(|_| Error::Configuration)?;
        let policies =
            StaticReleasePolicies::load(&config.release_policies_file, fs).map_err(|_| Error::Configuration)?;
        Ok(Approval {
            slot: row.plan().authorize(&owners, &policies)?,
            key_file: row.key_file,
        })
    }

    async fn run<S, F>(
        &self,
        context: &Context,
        stream: &str,
        authorize: impl Fn() -> F + Sync,
        login: impl Future<Output = Result<S, Error>>,
        load_key: impl AsyncFnOnce(PathBuf) -> Result<SecretString, Error>,
    ) -> Result<(), Error>
    where
        S: SecretStoreCreate + SecretStoreMetadata,
        F: Future<Output = Result<Approval, Error>> + Send,
    {
        let approved = authorize().await?;
        let slot = &approved.slot;
        let recheck = || async {
            let current = authorize().await?;
            if current.key_file != approved.key_file || current.slot.identity != slot.identity {
                return Err(Error::Denied);
            }
            Ok(())
        };
        let published = inventory::preflight(context, &self.tenant, &self.reference, &slot.entry()).await?;
        let history = History::open(context.clone(), stream).await?;
        let entry = match history.enrollment(slot).await? {
            Some(active) => active,
            None if published => return Err(Error::Occupied),
            None => {
                recheck().await?;
                let store = login.await?;
                recheck().await?;
                let value = load_key(approved.key_file.clone()).await?;
                recheck().await?;
                history.enroll_checked(slot, &store, value, recheck).await?;
                history.active_entry(slot).await?
            }
        };
        inventory::publish(context, &self.tenant, &self.reference, &entry, async {
            history.active_entry(slot).await?;
            recheck().await
        })
        .await
    }
}

pub(super) async fn enroll(
    config: &ServiceConfig,
    access: &Path,
    context: &Context,
    tenant: &TenantAccount,
    person: &str,
    project: &str,
    reference: &str,
) -> Result<(), Error> {
    let request = Request {
        tenant: tenant.clone(),
        person: person.to_owned(),
        project: project.to_owned(),
        reference: reference.to_owned(),
    };
    let authorize = || {
        let request = request.clone();
        let config = config.clone();
        let access = access.to_owned();
        async move {
            tokio::task::spawn_blocking(move || request.authorize(Access::load(&access)?, &config, &SystemFs))
                .await
                .map_err(|_| Error::Configuration)?
        }
    };
    request
        .run(
            context,
            config.credential_stream.as_str(),
            authorize,
            super::login_writer(config),
            mounted_key,
        )
        .await
}

async fn mounted_key(path: PathBuf) -> Result<SecretString, Error> {
    tokio::task::spawn_blocking(move || {
        if !path.is_file() {
            return Err(Error::Input);
        }
        read_key(File::open(path).map_err(|_| Error::Input)?)
    })
    .await
    .map_err(|_| Error::Input)?
}
