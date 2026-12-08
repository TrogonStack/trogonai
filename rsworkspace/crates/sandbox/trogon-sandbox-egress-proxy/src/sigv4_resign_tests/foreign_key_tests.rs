//! On a host where the proxy injects an AWS identity, a request signed in its
//! headers with any access key the sandbox was not given is refused.

use super::*;

#[tokio::test]
async fn a_request_signed_with_a_key_the_sandbox_was_not_given_is_denied() -> Result<(), Box<dyn std::error::Error>> {
    let fx = pair(false)?;
    let observer = Arc::new(RecordingObserver::default());
    let substitution = fx.substitution.clone().with_observer(observer.clone());
    let request =
        ClientRequest::new(&["host", "x-amz-date"], "body").render("AKIAUNRELATED0000001", "someOtherSecret")?;

    let outcome = exchange(guard(&substitution, HOST), None, &request).await?;

    refused_with(&outcome.client, "403");
    assert!(outcome.upstream.is_empty());
    assert_eq!(
        *lock(&observer.refused)?,
        vec![(
            HOST.to_string(),
            "aws_akid".to_string(),
            EgressViolationReason::SecretSigv4ForeignKey
        )]
    );
    Ok(())
}

#[tokio::test]
async fn a_foreign_signature_after_a_junk_authorization_is_denied() -> Result<(), Box<dyn std::error::Error>> {
    let fx = pair(false)?;
    let request = ClientRequest::new(&["host", "x-amz-date"], "body")
        .header("Authorization", "Basic anVuazpqdW5r")
        .render("AKIAUNRELATED0000001", "someOtherSecret")?;

    let outcome = exchange(guard(&fx.substitution, HOST), None, &request).await?;

    refused_with(&outcome.client, "403");
    assert!(outcome.upstream.is_empty());
    Ok(())
}
