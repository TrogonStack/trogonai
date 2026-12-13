use super::*;
use trogon_nats::DottedNatsToken;

#[test]
fn workload_reply_inboxes_are_typed_and_bound_to_the_registration_bucket() {
    for fence in ["1", &u64::MAX.to_string()] {
        let mut arguments = WORKLOAD_ARGS;
        let at = arguments
            .iter()
            .position(|value| *value == "--registration-fence")
            .expect("fence argument");
        arguments[at + 1] = fence;
        let config = workload_config(&arguments).expect("bounded workload configuration");
        let TlsInput::Workload(workload) = config.tls else {
            panic!("a Workload API configuration cannot become the file profile");
        };
        let prefix: &DottedNatsToken = workload.reply_inbox_prefix();
        assert_eq!(
            prefix.as_str(),
            format!("_INBOX.egress.{}", workload.registration_bucket())
        );
        assert!(prefix.as_str().len() <= 128);
    }
}
