use super::*;

#[test]
fn a_guest_cannot_change_the_workspace_add_checks_reset_the_baseline_or_reclaim_an_attempt() -> anyhow::Result<()> {
    let check = |name: &str| -> anyhow::Result<AcceptanceCheck> {
        Ok(AcceptanceCheck::new(
            CheckId::new(name)?,
            vec![name.to_owned()],
            Duration::from_secs(1),
        )?)
    };
    let contract = TaskContract::new(
        ContractId::new("bound")?,
        "Check results",
        vec![check("first")?],
        vec![],
        AttemptBudget::new(1)?,
    )?;
    let root = PathBuf::from("/workspace");
    let mut binding = HostContractBinding {
        contract: contract.clone(),
        root: root.clone(),
        baseline: Baseline::default(),
        remaining: 1,
    };
    let appended = contract.with_check(check("second")?)?;
    assert!(appended.tightens(&contract));
    assert!(binding.verify(&appended, &root).is_err());
    assert!(binding.verify(&contract, &root.join("other")).is_err());
    assert!(binding.verify(&contract, &root).is_ok());
    let altered = Baseline::new(vec![("result".to_owned(), ContentHash::of(b"changed"))]);
    assert!(binding.claim(&altered).is_err());
    assert!(binding.claim(&Baseline::default()).is_ok());
    assert!(binding.claim(&Baseline::default()).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn moving_a_workspace_link_cannot_redirect_the_bound_checker() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let link = directory.path().join("workspace");
    let first = directory.path().join("first");
    let second = directory.path().join("second");
    std::fs::create_dir(&first)?;
    std::fs::create_dir(&second)?;
    std::os::unix::fs::symlink(&first, &link)?;
    let pinned = canonical_workspace(&link)?;
    std::fs::remove_file(&link)?;
    assert!(canonical_workspace(&link).is_err());
    std::os::unix::fs::symlink(&second, &link)?;
    assert_ne!(canonical_workspace(&link)?, pinned);
    assert_eq!(pinned, first.canonicalize()?);
    Ok(())
}
