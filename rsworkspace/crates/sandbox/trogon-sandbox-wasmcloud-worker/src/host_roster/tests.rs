use super::*;

fn heartbeat(id: &str, group: &str) -> HostHeartbeat {
    HostHeartbeat {
        id: id.to_string(),
        labels: [("hostgroup".to_string(), group.to_string())].into(),
        ..HostHeartbeat::default()
    }
}

#[tokio::test(start_paused = true)]
async fn ignores_ids_that_cannot_be_subject_tokens() {
    let roster = HostRoster::new("g", Duration::from_secs(30));
    for id in ["a.b", "*", "a b", ">"] {
        roster.record(&heartbeat(id, "g"));
    }
    assert_eq!(roster.pick().await, None);
}

#[tokio::test(start_paused = true)]
async fn picks_a_host_of_the_group_and_ignores_others() {
    let roster = HostRoster::new("g", Duration::from_secs(30));
    roster.record(&heartbeat("other", "x"));
    roster.record(&heartbeat("mine", "g"));
    assert_eq!(roster.pick().await.as_deref(), Some("mine"));
}

#[tokio::test(start_paused = true)]
async fn prefers_the_most_recent_beat() {
    let roster = HostRoster::new("g", Duration::from_secs(30));
    roster.record(&heartbeat("a", "g"));
    tokio::time::advance(Duration::from_secs(5)).await;
    roster.record(&heartbeat("b", "g"));
    assert_eq!(roster.pick().await.as_deref(), Some("b"));
}

#[tokio::test(start_paused = true)]
async fn a_stale_host_is_not_picked_and_the_wait_gives_up() {
    let roster = HostRoster::new("g", Duration::from_secs(30));
    roster.record(&heartbeat("a", "g"));
    tokio::time::advance(Duration::from_secs(31)).await;
    assert_eq!(roster.pick().await, None);
}

#[tokio::test(start_paused = true)]
async fn waits_for_the_first_beat() {
    let roster = std::sync::Arc::new(HostRoster::new("g", Duration::from_secs(30)));
    let late = std::sync::Arc::clone(&roster);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        late.record(&heartbeat("a", "g"));
    });
    assert_eq!(roster.pick().await.as_deref(), Some("a"));
}
