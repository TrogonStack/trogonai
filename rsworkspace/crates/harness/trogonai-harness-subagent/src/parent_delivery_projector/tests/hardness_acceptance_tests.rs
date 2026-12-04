use super::*;

#[test]
fn structured_wake_content_reassembles_without_slicing_its_json() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "child"]));
    let source = serde_json::to_string(&(0..900).map(|i| format!("item-{i}-\"-\\-雪")).collect::<Vec<_>>()).unwrap();
    assert!(source.len() > 600);
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        adopt(&sessions, &host, "parent", "child").await;
        say(&sessions, &host, "child", "parent", "structured-wake", &source).await;
        let mut reconstructed = String::new();
        let mut pages = 0;
        loop {
            let reopened = world.store().await;
            let projector = Projector::new(&reopened);
            let Some(turn) = projector.prepare(&host, &session("parent")).await else {
                break;
            };
            pages += 1;
            assert!(pages < 20);
            assert!(turn.content.len() <= MAX_TRUSTED_CONTEXT_BYTES);
            for line in turn.content.lines().filter_map(|line| line.strip_prefix("- ")) {
                let value: serde_json::Value =
                    serde_json::from_str(line).expect("each wake part is complete canonical JSON");
                let part = &value["payload"]["message"];
                if part.is_null() {
                    continue;
                }
                assert_eq!(part["offset"].as_u64().unwrap() as usize, reconstructed.len());
                reconstructed.push_str(part["content"].as_str().unwrap());
                assert_eq!(part["end_offset"].as_u64().unwrap() as usize, reconstructed.len());
                assert_eq!(part["total_bytes"].as_u64().unwrap() as usize, source.len());
            }
            projector.acknowledge(&host, &turn.acknowledgements).await;
        }
        assert!(pages > 1, "the fixture must force the continuation boundary");
        assert_eq!(reconstructed, source);
        let decoded: Vec<String> = serde_json::from_str(&reconstructed).unwrap();
        assert_eq!(decoded.len(), 900);
    });
}
