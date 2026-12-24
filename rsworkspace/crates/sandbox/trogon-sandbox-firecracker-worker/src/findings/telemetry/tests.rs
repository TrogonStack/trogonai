use super::*;
use crate::findings::finding::Finding;

fn scrape(registry: &Registry) -> Result<String, prometheus::Error> {
    prometheus::TextEncoder::new().encode_to_string(&registry.gather())
}

#[test]
fn spent_time_and_findings_are_exported_and_released_leases_dropped() -> Result<(), Box<dyn std::error::Error>> {
    let registry = Registry::new();
    let metrics = FindingMetrics::register(&registry)?;
    metrics.record(&Observation {
        spent: vec![
            ("lease-a".to_owned(), Shape::CacheBoundPow, 10.0),
            ("lease-b".to_owned(), Shape::MemoryHardPow, 2.5),
        ],
        findings: vec![Finding {
            lease: "lease-a".to_owned(),
            shape: Shape::CacheBoundPow,
            cpu_seconds: 610.0,
        }],
        released: Vec::new(),
    });
    let text = scrape(&registry)?;
    for line in [
        r#"sandbox_firecracker_lease_shape_cpu_seconds_total{lease="lease-a",shape="cache_bound_pow"} 10"#,
        r#"sandbox_firecracker_lease_shape_cpu_seconds_total{lease="lease-b",shape="memory_hard_pow"} 2.5"#,
        r#"sandbox_firecracker_lease_findings_total{shape="cache_bound_pow"} 1"#,
    ] {
        assert!(text.contains(line), "missing {line} in\n{text}");
    }

    metrics.record(&Observation {
        released: vec!["lease-a".to_owned()],
        ..Observation::default()
    });
    let text = scrape(&registry)?;
    assert!(!text.contains(r#"lease="lease-a""#), "{text}");
    assert!(text.contains(r#"lease="lease-b""#), "{text}");
    assert!(
        text.contains(r#"sandbox_firecracker_lease_findings_total{shape="cache_bound_pow"} 1"#),
        "a finding stays counted after its lease is gone\n{text}"
    );
    Ok(())
}
