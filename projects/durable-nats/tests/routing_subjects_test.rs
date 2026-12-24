use durable_nats::stream::{publish_subject, worker_subject};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RoutingCase {
    name: String,
    text: String,
    repeat: usize,
    suffix: String,
    request_subject: String,
    worker_subject: String,
}

#[test]
fn request_and_worker_routes_follow_the_shared_vectors() {
    let cases: Vec<RoutingCase> =
        serde_json::from_str(include_str!("../conformance/routing_subjects.json")).unwrap();
    for case in cases {
        let origin = case.text.repeat(case.repeat) + &case.suffix;
        assert_eq!(
            publish_subject(&origin),
            case.request_subject,
            "{}",
            case.name
        );
        assert_eq!(
            worker_subject(&origin),
            case.worker_subject,
            "{}",
            case.name
        );
    }
}
