use std::collections::BTreeMap;

use super::{Vx, VxError, checked_id};
use crate::provider::native::Provisioning;

fn metadata(
    args: &mut Vec<String>,
    attempt: &str,
    name: Option<&str>,
    labels: &BTreeMap<String, String>,
    tags: &[String],
) {
    args.push("--label".to_owned());
    args.push(format!("trogon-attempt={attempt}"));
    if let Some(name) = name {
        args.push(format!("--name={name}"));
    }
    args.extend(labels.iter().map(|(key, value)| format!("--label={key}={value}")));
    args.extend(tags.iter().map(|tag| format!("--tag={tag}")));
}

fn disk_args(image: &str, attempt: &str, plan: &Provisioning) -> Vec<String> {
    let options = &plan.options;
    let profile = &plan.profile;
    let mut args = vec!["disk".to_owned(), "from-image".to_owned(), image.to_owned()];
    metadata(
        &mut args,
        attempt,
        options.disk_name.as_deref(),
        &options.disk_labels,
        &options.disk_tags,
    );
    if let Some(credentials) = &profile.credentials {
        args.push(format!("--credentials={credentials}"));
    }
    if let (Some(user), Some(reference)) = (&profile.username, &profile.password_ref) {
        args.push(format!("--username={user}"));
        args.push(format!("--password={reference}"));
    }
    args
}

fn machine_args(disk: &str, attempt: &str, plan: &Provisioning) -> Vec<String> {
    let options = &plan.options;
    let profile = &plan.profile;
    let mut args = vec![
        "machine".to_owned(),
        "create".to_owned(),
        disk.to_owned(),
        "--cpus".to_owned(),
        plan.cpus.to_string(),
        "--memory".to_owned(),
        format!("{}MiB", plan.memory_mib),
    ];
    metadata(
        &mut args,
        attempt,
        options.name.as_deref(),
        &options.labels,
        &options.tags,
    );
    if let Some(cpus) = options.most_cpus {
        args.push(format!("--most-cpus={cpus}"));
    }
    if let Some(memory) = options.most_memory_mib {
        args.push(format!("--most-memory={memory}MiB"));
    }
    for (flag, value) in [
        ("workdir", &plan.working_dir),
        ("user", &plan.user),
        ("stop-signal", &options.stop_signal),
        ("when-it-ends", &options.when_it_ends),
        ("on", &profile.on),
    ] {
        if let Some(value) = value {
            args.push(format!("--{flag}={value}"));
        }
    }
    for (flag, values) in [
        ("command", &options.command),
        ("service", &profile.services),
        ("block", &profile.blocks),
        ("net", &profile.nets),
        ("known-as", &profile.known_as),
        ("egress", &profile.egress),
        ("env-from", &profile.env_from),
        ("file", &profile.files),
    ] {
        args.extend(values.iter().map(|value| format!("--{flag}={value}")));
    }
    args.extend(plan.env.iter().map(|(key, value)| format!("--env={key}={value}")));
    args.extend(
        profile
            .env_secret
            .iter()
            .map(|(key, value)| format!("--env-secret={key}={value}")),
    );
    args.extend(
        profile
            .config
            .iter()
            .map(|(name, config)| format!("--config={name}={config}")),
    );
    if !options.args.is_empty() {
        args.push("--".to_owned());
        args.extend(options.args.iter().cloned());
    }
    args
}

impl Vx {
    pub(crate) async fn create_disk(&self, image: &str, attempt: &str, plan: &Provisioning) -> Result<String, VxError> {
        let args = disk_args(image, attempt, plan);
        self.create(&args.iter().map(String::as_str).collect::<Vec<_>>(), "dsk_")
            .await
    }

    pub(crate) async fn create_machine(
        &self,
        disk: &str,
        attempt: &str,
        plan: &Provisioning,
    ) -> Result<String, VxError> {
        let args = machine_args(checked_id(disk, "dsk_")?, attempt, plan);
        self.create(&args.iter().map(String::as_str).collect::<Vec<_>>(), "mch_")
            .await
    }
}
