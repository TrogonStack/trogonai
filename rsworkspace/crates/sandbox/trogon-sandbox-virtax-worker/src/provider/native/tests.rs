#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use serde_json::{Value, json};
use trogon_sandbox_contract::{LeaseRequest, RunCommandRequest};

use super::{Provisioning, TenantProfiles};
use crate::VirtaxConfig;
use crate::provider::validation;

fn config() -> anyhow::Result<VirtaxConfig> {
    Ok(VirtaxConfig {
        api: "https://api.virtax.example".to_owned(),
        profiles: serde_json::from_value(json!({"tenant": {"build": {
            "credentials": "cre_1", "on": "node-1",
            "services": ["logs"], "config": {"logs": {"mode": "stdout"}},
            "blocks": ["data=dsk_5:/data"], "nets": ["eth0=net_2"],
            "known_as": ["eth0=builder"], "egress": ["eth0=deny 0.0.0.0/0 tcp 25", "eth0=allow 0.0.0.0/0"],
            "env_secret": {"VAR": "sto_1/var"}, "env_from": ["sto_2"], "files": ["/run/ref=sto_2/ref:0400"]
        }}}))?,
        vx_path: "/bin/false".into(),
        image: "example.org/tools:stable".to_owned(),
        cpus: 4,
        memory_mib: 2048,
        state_dir: Default::default(),
        max_leases: 1,
        worker_id: None,
    })
}

fn request() -> Value {
    json!({
        "tenant":"tenant", "provider_pref":["virtax"], "ttl_seconds":60, "idempotency_key":"test",
        "spec": {
            "image": {"kind":"registry", "reference":{"registry":"example.org", "repository":"tools", "tag":"stable"}},
            "workspace":{"empty":{}}, "env":{"A":"--two words=value"}, "user":"1000:1000", "working_dir":"/work",
            "cpu_seconds":60, "memory_mib":512, "vcpu_millis":2000, "network_policy":"deny_all"
        }
    })
}

fn plan(input: Value) -> anyhow::Result<Provisioning> {
    let lease: LeaseRequest = serde_json::from_value(input)?;
    Ok(Provisioning::new(&config()?, &lease)?)
}

#[test]
fn rejects_ungranted_resources_unknown_options_and_ambiguous_overrides() {
    for options in [
        json!({"nets":["eth0=net_2"]}),
        json!({"credentials":"cre_1"}),
        json!({"env_from":["sto_1"]}),
        json!({"profile":"unknown"}),
        json!({"profile":"build"}),
        json!({"when_it_ends":"always"}),
        json!({"most_cpus":1}),
        json!({"most_cpus":5}),
        json!({"most_memory_mib":256}),
        json!({"most_memory_mib":3000}),
        json!({"most_memory_mib":513}),
        json!({"name":null}),
        json!({"labels":{"trogon-attempt":"other"}}),
        json!({"disk_labels":{"trogon-attempt":"other"}}),
        json!({"labels":{"trogon-attempt=other":"other"}}),
        json!({"command":[""]}),
        json!({"args":["a\0b"]}),
    ] {
        let mut input = request();
        input["native"] = json!({"virtax":options});
        assert!(plan(input).is_err());
    }
    for (key, value) in [
        ("vcpu_millis", json!(1500)),
        ("vcpu_millis", json!(5000)),
        ("memory_mib", json!(2049)),
        ("working_dir", json!("relative")),
        ("env", json!({"X=Y":"Z"})),
        ("network_policy", json!("allow_all")),
    ] {
        let mut input = request();
        input["spec"][key] = value;
        assert!(plan(input).is_err());
    }
}

#[test]
fn profiles_are_scoped_to_one_tenant_and_require_explicit_network_permission() -> anyhow::Result<()> {
    let mut input = request();
    input["native"] = json!({"virtax":{"profile":"build"}});
    input["spec"]["network_policy"] = Value::Null;
    assert!(plan(input.clone()).is_err());
    input["spec"]["network_policy"] = json!("allow_all");
    plan(input.clone())?;
    input["tenant"] = json!("other");
    assert!(plan(input.clone()).is_err());
    input["tenant"] = json!("tenant");
    input["spec"]["env"] = json!({"VAR":"overridden"});
    assert!(plan(input).is_err());
    Ok(())
}

#[test]
fn invalid_profile_config_fails_without_echoing_it() {
    for profile in [
        json!({"username":"operator"}),
        json!({"password_ref":"not-a-reference","username":"operator"}),
        json!({"env_secret":{"VAR":"not-a-reference"}}),
        json!({"files":["/local/file"]}),
        json!({"config":{"logs":{}}}),
        json!({"egress":["eth0=all"]}),
        json!({"unexpected":true}),
    ] {
        let input = json!({"tenant":{"build":profile}}).to_string();
        assert!(matches!(
            input.parse::<TenantProfiles>(),
            Err("invalid Virtax tenant profiles")
        ));
    }
}

#[test]
fn exec_rejects_malformed_overrides_before_launch() -> anyhow::Result<()> {
    for overrides in [
        json!({"env":{"KEY=VALUE":"val"}}),
        json!({"env":{"KEY":"bad\0"}}),
        json!({"cwd":"bad\0"}),
    ] {
        let mut input = overrides;
        input["lease_id"] = json!("lease-virtax");
        input["command"] = json!(["true"]);
        let command: RunCommandRequest = serde_json::from_value(input)?;
        assert!(validation::command(&command).is_err());
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn maps_boot_profile_and_exec_settings_to_distinct_vx_arguments() -> anyhow::Result<()> {
    let mut input = request();
    input["spec"]["network_policy"] = json!("allow_all");
    input["native"] = json!({"virtax":{
        "profile":"build", "command":["sh","-c"], "args":["--json","two words","--"],
        "most_cpus":4, "most_memory_mib":1024, "stop_signal":"TERM", "when_it_ends":"restart-on-failure",
        "name":"--wait", "labels":{"role":"builder"}, "tags":["ci"],
        "disk_name":"disk", "disk_labels":{"role":"root"}, "disk_tags":["cache"]
    }});
    let plan = plan(input)?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("vx");
    fs::write(
        &path,
        r#"#!/bin/sh
set -eu
cd "${0%/*}"
printf '%s\n' "$@" > "$2"
case "$2" in
    from-image) echo '{"id":"dsk_1"}' ;;
    create) echo '{"id":"mch_2"}' ;;
    exec)
        echo '{"output":"YWJj"}'
        echo '{"errors":"YWJjZGVm"}'
        echo '{"output":"ZGVm"}'
        echo '{"exited":{"code":0}}' ;;
    *) exit 2 ;;
esac
"#,
    )?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    let vx = crate::vx::Vx::new(path, config()?.api, "fixture".into())?;
    let disk = vx.create_disk(&config()?.image, "attempt", &plan).await?;
    let machine = vx.create_machine(&disk, "attempt", &plan).await?;
    let argv = |file| fs::read_to_string(dir.path().join(file));
    assert_eq!(
        argv("from-image")?.lines().collect::<Vec<_>>(),
        [
            "disk",
            "from-image",
            "example.org/tools:stable",
            "--label",
            "trogon-attempt=attempt",
            "--name=disk",
            "--label=role=root",
            "--tag=cache",
            "--credentials=cre_1",
            "--json",
        ]
    );
    assert_eq!(
        argv("create")?.lines().collect::<Vec<_>>(),
        [
            "machine",
            "create",
            "dsk_1",
            "--cpus",
            "2",
            "--memory",
            "512MiB",
            "--label",
            "trogon-attempt=attempt",
            "--name=--wait",
            "--label=role=builder",
            "--tag=ci",
            "--most-cpus=4",
            "--most-memory=1024MiB",
            "--workdir=/work",
            "--user=1000:1000",
            "--stop-signal=TERM",
            "--when-it-ends=restart-on-failure",
            "--on=node-1",
            "--command=sh",
            "--command=-c",
            "--service=logs",
            "--block=data=dsk_5:/data",
            "--net=eth0=net_2",
            "--known-as=eth0=builder",
            "--egress=eth0=deny 0.0.0.0/0 tcp 25",
            "--egress=eth0=allow 0.0.0.0/0",
            "--env-from=sto_2",
            "--file=/run/ref=sto_2/ref:0400",
            "--env=A=--two words=value",
            "--env-secret=VAR=sto_1/var",
            r#"--config=logs={"mode":"stdout"}"#,
            "--json",
            "--",
            "--json",
            "two words",
            "--",
        ]
    );
    let mut command: RunCommandRequest = serde_json::from_value(json!({
        "lease_id":"lease-virtax","command":["printf","--help"],"timeout_seconds":3,
        "env":{"FOO":"a b=c"},"cwd":"subdir","redact_values":["abcdef"]
    }))?;
    validation::command(&command)?;
    let output = vx
        .exec_with_defaults(&machine, &command, plan.user.as_deref(), plan.working_dir.as_deref())
        .await?;
    assert_eq!(output.stdout, b"[REDACTED]");
    assert_eq!(output.stderr, b"[REDACTED]");
    assert_eq!(
        argv("exec")?.lines().collect::<Vec<_>>(),
        [
            "machine",
            "exec",
            "mch_2",
            "--json",
            "--no-terminal",
            "--timeout",
            "3s",
            "--user=1000:1000",
            "--cwd=/work/subdir",
            "--env=FOO=a b=c",
            "--",
            "printf",
            "--help",
        ]
    );
    command.run_as_user = Some("guest".parse()?);
    command.cwd = None;
    vx.exec_with_defaults(&machine, &command, plan.user.as_deref(), plan.working_dir.as_deref())
        .await?;
    assert!(argv("exec")?.contains("--user=guest\n--cwd=/home/guest\n"));
    Ok(())
}
