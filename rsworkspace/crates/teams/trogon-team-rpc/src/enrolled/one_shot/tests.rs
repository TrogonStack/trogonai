use std::future::pending;

use tokio::sync::oneshot;

use super::{confirmed_reply, invoke_once};

#[tokio::test]
async fn unrelated_acp_text_cannot_replace_or_extend_the_sealed_reply() {
    for observed in ["different", "sealed plus another message", "seal"] {
        let result = confirmed_reply(async { Ok("sealed".into()) }, async { Ok(observed.into()) }).await;
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn expired_or_cancelled_request_never_enters_the_owner() {
    for expired in [true, false] {
        let (send, receive) = oneshot::channel();
        let (reply, mut result) = oneshot::channel();
        assert!(send.send("reserved".into()).is_ok());
        if !expired {
            result.close();
        }
        let mut invoked = false;
        let outcome = invoke_once(receive, reply, expired.then_some(1), async |_| {
            invoked = true;
            Ok("unexpected".to_owned())
        })
        .await;
        assert!(outcome.is_err());
        assert!(!invoked);
        assert!(result.await.is_err());
    }
}

#[tokio::test]
async fn cancellation_drops_an_in_flight_owner_turn() {
    let (send, receive) = oneshot::channel();
    let (reply, result) = oneshot::channel();
    let (entered, started) = oneshot::channel();
    let (finished, dropped) = oneshot::channel::<()>();
    assert!(send.send("reserved".into()).is_ok());
    let owner = invoke_once(receive, reply, None, async move |frame| {
        assert_eq!(frame, "reserved");
        let _on_drop = finished;
        assert!(entered.send(()).is_ok());
        pending().await
    });
    let cancel = async {
        assert!(started.await.is_ok());
        drop(result);
    };
    let (outcome, ()) = tokio::join!(owner, cancel);
    assert!(outcome.is_err());
    assert!(dropped.await.is_err());
}

#[tokio::test]
async fn one_shot_delivery_separates_responder_cleanup_from_confirmed_answers() -> anyhow::Result<()> {
    let failed_flush = async || Err(anyhow::anyhow!("flush failed"));
    let (answer, shutdown) = super::finish_responder(Ok("sealed".to_owned()), failed_flush()).await?;
    assert_eq!(answer, "sealed");
    assert_eq!(shutdown, Err(super::TrustedPeerRunError::ResponderShutdown));
    for flush in [Ok(()), failed_flush().await] {
        let mismatch = Err(anyhow::anyhow!("unconfirmed"));
        assert!(super::finish_responder(mismatch, async { flush }).await.is_err());
    }
    Ok(())
}
