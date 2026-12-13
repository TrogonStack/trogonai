//! Public catalog assembly retains duplicate rejection across accepted pages.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::json;
use trogonai_harness_mcp::features::tools::{CatalogBuilder, Error, Limits, Protocol, parse_list_page};

fn page(names: &[String], next: Option<&str>) -> trogonai_harness_mcp::features::tools::Page {
    let mut response = json!({"jsonrpc":"2.0","id":1,"result":{
        "tools":names.iter().map(|name| json!({"name":name,"inputSchema":{"type":"object"}})).collect::<Vec<_>>(),
    }});
    if let Some(next) = next {
        response["result"]["nextCursor"] = json!(next);
    }
    parse_list_page(&response.to_string(), Protocol::Legacy, &Limits::default()).unwrap()
}

#[test]
fn rejected_page_names_do_not_poison_a_corrected_page_retry() {
    let limits = Limits::default();
    let mut catalog = CatalogBuilder::new(Protocol::Legacy);
    catalog
        .append_page(page(&["accepted".into()], Some("second")), 10, &limits)
        .unwrap();
    assert_eq!(
        catalog.append_page(page(&["fresh".into(), "accepted".into()], Some("third")), 11, &limits),
        Err(Error::DuplicateTool)
    );
    assert_eq!(
        catalog.append_page(page(&["within".into(), "within".into()], Some("third")), 12, &limits),
        Err(Error::DuplicateTool)
    );
    catalog
        .append_page(page(&["fresh".into(), "within".into()], None), 13, &limits)
        .unwrap();
    assert_eq!(
        catalog
            .finish()
            .unwrap()
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["accepted", "fresh", "within"]
    );
}

#[test]
fn finishing_a_catalog_releases_its_tool_name_membership() {
    let mut catalog = CatalogBuilder::new(Protocol::Legacy);
    catalog
        .append_page(page(&["again".into()], None), 10, &Limits::default())
        .unwrap();
    assert_eq!(catalog.finish().unwrap().tools.len(), 1);
    catalog
        .append_page(page(&["again".into()], None), 20, &Limits::default())
        .unwrap();
    assert_eq!(catalog.finish().unwrap().tools[0].name, "again");
}

#[test]
fn public_catalog_assembly_scaling_samples_preserve_all_unique_tools() {
    for count in [256, 512, 1024, 2048] {
        let mut samples = Vec::new();
        for _ in 0..9 {
            let mut pages = Vec::new();
            for start in (0..count).step_by(32) {
                let names: Vec<_> = (start..start + 32).map(|index| format!("tool_{index:05}")).collect();
                let next = (start + 32 < count).then(|| format!("next_{start}"));
                pages.push(page(&names, next.as_deref()));
            }
            let mut catalog = CatalogBuilder::new(Protocol::Legacy);
            let started = std::time::Instant::now();
            for page in pages {
                catalog.append_page(page, 10, &Limits::default()).unwrap();
            }
            samples.push(started.elapsed().as_nanos());
            let finished = catalog.finish().unwrap();
            assert_eq!(finished.tools.len(), count);
            assert!(finished.tools.windows(2).all(|pair| pair[0].name < pair[1].name));
        }
        samples.sort_unstable();
        println!(
            "catalog_tools={count} append_median_ns={} samples_ns={samples:?}",
            samples[4]
        );
    }
}
