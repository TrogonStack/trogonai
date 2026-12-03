use super::*;
use serde_json::json;
use trogon_sandbox_contract::{DispatchTarget, LeaseEpoch, LeaseId, ProviderKind};

#[test]
fn only_matching_pinned_clones_get_a_claim_and_only_the_exact_owner_can_retire_it() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let state = root.join("state");
    fs::create_dir(&state)?;
    let journal = state.join("claims");
    let config_file = root.join("slots.json");
    let pool_config = json!({
        "root": root.join("pool"), "slot_count": 1,
        "repositories": {"fixture": root.join("upstream")},
    });
    fs::write(&config_file, serde_json::to_vec(&pool_config)?)?;
    SlotPool::initialize(serde_json::from_value(pool_config)?)?;
    let tenant = TenantId::new("workspace-fixture")?;
    let slots = WorkspaceSlots::open(
        journal.clone(),
        Some(WorkspaceSlotsConfig {
            pool: &config_file,
            tenant: tenant.clone(),
            shared_objects: false,
        }),
        &root.join("scratch"),
    )?
    .context("managed workspaces must open")?;
    let owner = LeaseAttemptIdentity {
        lease_id: LeaseId::new("lease"),
        provider: ProviderKind::Subprocess,
        target: DispatchTarget {
            worker_id: "worker".parse()?,
            attempt_id: "attempt".parse()?,
            epoch: Some(LeaseEpoch::FIRST),
        },
    };
    let commit = "1111111111111111111111111111111111111111";
    let request = |tenant: &str, url: &Path, revision: &str, auth: serde_json::Value| -> Result<LeaseRequest> {
        Ok(serde_json::from_value(json!({
            "tenant": tenant, "provider_pref": ["subprocess"], "ttl_seconds": 180, "idempotency_key": "fixture",
            "persistent": false, "spec": {
                "image": {"kind":"registry","reference":{"registry":"","repository":"/usr/bin/true","tag":"latest"}},
                "workspace": {"clone":{"url":url,"sha":revision,"auth":auth}},
                "cpu_seconds": 30, "memory_mib": 64
            }
        }))?)
    };
    let remote = root.join("upstream");
    let anonymous = || json!({"none":{}});
    let credential = json!({"bearer_token":{"token_ref":{"nats_kv":{"bucket":"fixture","key":"credential"}}}});
    assert!(
        slots
            .match_checkout(&owner, &request("other", &remote, commit, anonymous())?)?
            .is_none()
    );
    assert!(
        slots
            .match_checkout(&owner, &request(tenant.as_str(), &remote, "main", anonymous())?)?
            .is_none()
    );
    assert!(
        slots
            .match_checkout(
                &owner,
                &request(tenant.as_str(), &root.join("other"), commit, anonymous())?
            )?
            .is_none()
    );
    assert!(
        slots
            .match_checkout(&owner, &request(tenant.as_str(), &remote, commit, credential)?)?
            .is_none()
    );
    let checkout = slots
        .match_checkout(&owner, &request(tenant.as_str(), &remote, commit, anonymous())?)?
        .context("pinned match")?;
    slots.persist(&checkout.claim)?;
    assert!(WorkspaceSlots::open(journal, None, &root.join("scratch")).is_err());
    assert!(slots.require_unclaimed(&owner).is_err());
    let mut wrong = owner.clone();
    wrong.target.epoch = Some(LeaseEpoch::new(2)?);
    assert!(slots.release(&wrong, Some(&tenant)).is_err());
    assert!(slots.release(&owner, None).is_err());
    assert!(slots.require_drained().is_err());
    slots.release(&owner, Some(&tenant))?;
    slots.require_drained()?;
    Ok(())
}
