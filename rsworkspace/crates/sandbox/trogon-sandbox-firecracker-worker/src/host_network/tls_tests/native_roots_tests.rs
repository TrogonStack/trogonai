use super::*;

async fn native_root_alias_case(case: &str) -> Result<(), Box<dyn std::error::Error>> {
    install_default_crypto_provider();
    let roots = SandboxCa::generate(permitted_domains_for(&NetworkPolicy::AllowAll)?)?.root_cert_pem();
    let (agent, guest, _socket) = guest(roots.as_bytes(), false).await?;
    let native = guest.path(ROOTS);
    let directory = guest.path("/run/sandbox-egress-proxy");
    std::fs::create_dir_all(directory.parent().ok_or("path has no parent")?)?;
    match case {
        "proxy" => {
            std::fs::create_dir(&directory)?;
            symlink(&native, directory.join("proxy-ca.pem"))?;
        }
        "bundle" => {
            std::fs::create_dir(&directory)?;
            symlink(&native, directory.join("ca-bundle.pem"))?;
        }
        "parent-proxy" | "parent-bundle" => {
            let basename = if case == "parent-proxy" {
                "proxy-ca.pem"
            } else {
                "ca-bundle.pem"
            };
            let actual_roots = native.parent().ok_or("path has no parent")?.join(basename);
            std::fs::rename(&native, &actual_roots)?;
            symlink(&actual_roots, &native)?;
            symlink(native.parent().ok_or("path has no parent")?, &directory)?;
        }
        _ => return Err("unexpected variant".into()),
    }
    let lease = LeaseId::new(format!("tls-alias-{case}"));
    bind_guest(&agent, &lease).await?;
    let mut network = network().await?;
    let _result = network.configure_guest(&agent, &lease).await;
    network
        .proxy
        .take()
        .ok_or("value missing")?
        .shutdown(Duration::from_millis(20))
        .await?;
    assert_eq!(
        std::fs::read(&native)?,
        roots.as_bytes(),
        "trust preparation must preserve original roots for {case}"
    );
    Ok(())
}

#[tokio::test]
async fn proxy_ca_file_alias_cannot_overwrite_native_roots() -> Result<(), Box<dyn std::error::Error>> {
    native_root_alias_case("proxy").await?;
    Ok(())
}

#[tokio::test]
async fn bundle_file_alias_cannot_overwrite_native_roots() -> Result<(), Box<dyn std::error::Error>> {
    native_root_alias_case("bundle").await?;
    Ok(())
}

#[tokio::test]
async fn proxy_parent_alias_cannot_overwrite_native_roots() -> Result<(), Box<dyn std::error::Error>> {
    native_root_alias_case("parent-proxy").await?;
    Ok(())
}

#[tokio::test]
async fn bundle_parent_alias_cannot_overwrite_native_roots() -> Result<(), Box<dyn std::error::Error>> {
    native_root_alias_case("parent-bundle").await?;
    Ok(())
}

#[tokio::test]
async fn occupied_derived_trust_directory_alias_cannot_overwrite_native_roots() -> Result<(), Box<dyn std::error::Error>>
{
    install_default_crypto_provider();
    let roots = SandboxCa::generate(permitted_domains_for(&NetworkPolicy::AllowAll)?)?.root_cert_pem();
    for case in ["directory-link", "file-link", "existing-directory"] {
        let (agent, guest, _socket) = guest(roots.as_bytes(), false).await?;
        let mut network = network().await?;
        let bundle = guest.path(&network.guest_trust()?.bundle_path());
        let directory = bundle.parent().ok_or("path has no parent")?;
        let native = guest.path(ROOTS);
        match case {
            "directory-link" => symlink(native.parent().ok_or("path has no parent")?, directory)?,
            "file-link" => symlink(&native, directory)?,
            "existing-directory" => {
                std::fs::create_dir(directory)?;
                std::fs::hard_link(&native, &bundle)?;
            }
            _ => return Err("unexpected variant".into()),
        }
        let lease = LeaseId::new(format!("occupied-{case}"));
        bind_guest(&agent, &lease).await?;
        let result = network.configure_guest(&agent, &lease).await;
        network
            .proxy
            .take()
            .ok_or("value missing")?
            .shutdown(Duration::from_millis(20))
            .await?;
        assert!(
            result.is_err(),
            "existing trust entry must be refused before output writes"
        );
        assert!(
            std::fs::read(&native)? == roots.as_bytes(),
            "native roots changed for {case}"
        );
    }
    Ok(())
}
