use super::*;

#[test]
fn guest_dns_identities_keep_their_order_on_restore() -> Result<(), Fault> {
    let mut net = NetDevice {
        names: vec![String::from("pkg.example"), String::from("build-2.example")],
        ..Default::default()
    };
    let restored = NetDevice::restore(&net.snapshot())?;
    assert_eq!(restored.names, net.names);
    net.names.push(String::from("PKG.example"));
    assert!(NetDevice::restore(&net.snapshot()).is_err());
    assert!(!valid_hostname("-invalid.example"));
    assert!(!valid_hostname(&format!("{}.test", "x".repeat(64))));
    Ok(())
}
