//! The Console's registration of this installation and the accounts derived from it.
use super::*;

pub(super) async fn metadata(
    home: &Path,
    index: usize,
    save: Option<(&str, &Registration)>,
) -> Result<Installation, ()> {
    let mut process = Command::new("node")
        .current_dir(console())
        .arg("src/server/integration-registration.ts")
        .env("HOME", home)
        .env("TROGONAI_CHATGPT_SLOT", constants::NAMES[index])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| ())?;
    process
        .stdin
        .take()
        .ok_or(())?
        .write_all(&serde_json::to_vec(&save).map_err(|_| ())?)
        .await
        .map_err(|_| ())?;
    let output = process.wait_with_output().await.map_err(|_| ())?;
    if !output.status.success() {
        return Err(());
    }
    let data: Installation = serde_json::from_slice(&output.stdout).map_err(|_| ())?;
    if data.slot != constants::NAMES[index] {
        return Err(());
    }
    Ok(data)
}

impl Host {
    pub async fn installation(&self, index: usize) -> Result<Installation, ()> {
        let current = metadata(&self.home, index, None).await?;
        let i = &self.installation;
        if current.organization != i.organization
            || current.environment != i.environment
            || current.display_name != i.display_name
            || current.host_id != i.host_id
        {
            return Err(());
        }
        Ok(current)
    }

    pub(super) async fn enrollment(&self, index: usize) -> Result<(Installation, Account), ()> {
        let i = self.installation(index).await?;
        let account = self.account(index, &i)?;
        if let Some(existing) = &i.registration {
            account.pin(existing).await.map_err(|_| ())?;
        }
        if account.registration().await.map_err(|_| ())? != i.registration {
            return Err(());
        }
        Ok((i, account))
    }

    pub fn account(&self, index: usize, i: &Installation) -> Result<Account, ()> {
        let account = Account::new(
            self.store.clone(),
            AccountScope {
                organization: &i.organization,
                environment: &i.environment,
                tenant: self.tenant.as_str(),
                project: "project",
                owner: self.person.principal_id().as_str(),
                slot: ["default", "work"][index],
            },
            self.provider.clone(),
            i.host_id.clone(),
            i.display_name.clone(),
            self.origin.clone(),
        )
        .map_err(|_| ())?;
        let account = if compose() {
            let key = ["PROVIDER_PERSONAL_CALLBACK_PORT", "PROVIDER_WORK_CALLBACK_PORT"][index];
            account
                .published_loopback(
                    trogon_std::env::SystemEnv
                        .var(key)
                        .map_err(|_| ())?
                        .parse()
                        .map_err(|_| ())?,
                )
                .map_err(|_| ())?
        } else {
            account
        };
        Ok(account)
    }

    pub fn matches_deployment(&self, form: &Form) -> bool {
        let i = &self.installation;
        form.get("deployment") == Some(format!("{}.{}", i.organization, i.environment).as_str())
    }

    pub async fn intent(&self, index: usize) -> Result<&'static str, ()> {
        let (i, _) = self.enrollment(index).await?;
        Ok(if i.registration.is_some() {
            "reconnect"
        } else {
            "register"
        })
    }
}
