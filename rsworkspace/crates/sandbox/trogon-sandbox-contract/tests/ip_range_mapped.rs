use std::net::IpAddr;

use trogon_sandbox_contract::IpRange;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn an_ipv4_mapped_range_is_the_ipv4_range_it_spells() -> TestResult {
    let mapped = IpRange::new("::ffff:203.0.113.0/120")?;
    assert_eq!(mapped.address(), "203.0.113.0".parse::<IpAddr>()?);
    assert_eq!(mapped.prefix_len(), 24);
    assert_eq!(mapped.canonical(), "203.0.113.0/24");
    assert_eq!(mapped.as_str(), "::ffff:203.0.113.0/120");
    assert_eq!(serde_json::to_string(&mapped)?, r#""::ffff:203.0.113.0/120""#);
    Ok(())
}

#[test]
fn other_ranges_keep_their_family() -> TestResult {
    for (text, canonical) in [
        ("10.0.0.0/8", "10.0.0.0/8"),
        ("2001:DB8::/32", "2001:db8::/32"),
        ("::/0", "::/0"),
        ("::ffff:0.0.0.0/80", "::ffff:0.0.0.0/80"),
    ] {
        assert_eq!(IpRange::new(text)?.canonical(), canonical, "{text}");
    }
    Ok(())
}
