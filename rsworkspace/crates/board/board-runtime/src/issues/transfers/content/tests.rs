use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Barrier, Semaphore, mpsc};
use tokio::task::JoinSet;

use super::*;

#[cfg(feature = "test-support")]
use crate::test_support;
#[cfg(not(feature = "test-support"))]
#[path = "../../../test_support.rs"]
mod test_support;

const A: &str = "brd-01jd0000000000000000000062";
const B: &str = "brd-01jd0000000000000000000063";
const ISSUE: &str = "thr-01jd0000000000000000000062";
const RETRY_ISSUE: &str = "thr-01jd0000000000000000000063";
const UPLOAD_ISSUE: &str = "thr-01jd0000000000000000000064";

struct ResetHook;

impl Drop for ResetHook {
    fn drop(&mut self) {
        state_write_test_hook::set(None);
    }
}

#[tokio::test]
async fn state_write_cas_uses_the_observed_record() -> Result<()> {
    let server = test_support::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let (arrived, mut arrivals) = mpsc::unbounded_channel();
    let hook = Arc::new(state_write_test_hook::Hook {
        issue: ISSUE.to_owned(),
        observed: Barrier::new(2),
        release: Semaphore::new(0),
        arrived,
    });
    state_write_test_hook::set(Some(hook.clone()));
    let _reset = ResetHook;

    let mut tasks = JoinSet::new();
    for transfer_id in ["11".repeat(32), "22".repeat(32)] {
        let store = store.clone();
        tasks.spawn(async move {
            store
                .prepare_transfer_content(&store, A, B, ISSUE, &transfer_id, 1)
                .await
        });
    }
    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(10), arrivals.recv())
            .await?
            .context("state write did not reach the observation barrier")?;
    }

    hook.release.add_permits(1);
    let first = tokio::time::timeout(Duration::from_secs(10), tasks.join_next())
        .await?
        .context("first state writer did not finish")??;
    hook.release.add_permits(1);
    let second = tokio::time::timeout(Duration::from_secs(10), tasks.join_next())
        .await?
        .context("second state writer did not finish")??;

    let successes = [&first, &second].into_iter().filter(|result| result.is_ok()).count();
    assert_eq!(successes, 1, "first={first:?} second={second:?}");
    Ok(())
}

#[tokio::test]
async fn a_terminal_attempt_can_be_replaced_without_reopening_it() -> Result<()> {
    let server = test_support::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let first = "33".repeat(32);
    let second = "44".repeat(32);

    store
        .prepare_transfer_content(&store, A, B, RETRY_ISSUE, &first, 1)
        .await?;
    store.discard_transfer_content(B, RETRY_ISSUE, &first).await?;
    store
        .prepare_transfer_content(&store, A, B, RETRY_ISSUE, &second, 1)
        .await?;
    store.discard_transfer_content(B, RETRY_ISSUE, &first).await?;

    let state = content_state(store.stream(), B, RETRY_ISSUE)
        .await?
        .context("replacement content state is missing")?;
    assert_eq!(state.transfer_id, second);
    assert_eq!(state.phase, ContentPhase::Prepared);
    Ok(())
}

#[tokio::test]
async fn stale_upload_records_do_not_displace_the_current_attempt() -> Result<()> {
    let server = test_support::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let first = "55".repeat(32);
    let second = "66".repeat(32);
    let first_state = TransferContentState {
        transfer_id: first.clone(),
        revision: 1,
        phase: ContentPhase::Active,
    };
    let second_state = TransferContentState {
        transfer_id: second.clone(),
        revision: 2,
        phase: ContentPhase::Active,
    };
    write_state_if(&store, B, UPLOAD_ISSUE, |_| Ok(true), &first_state).await?;
    write_state_if(
        &store,
        B,
        UPLOAD_ISSUE,
        |current| Ok(current == Some(&first_state)),
        &second_state,
    )
    .await?;

    let expected = Upload {
        name: "current.bin".into(),
        content: vec![0x80, 0x81, 0x82],
    };
    let stale = Upload {
        name: "stale.bin".into(),
        content: vec![0xff; 32],
    };
    for (state, upload) in [(&second_state, &expected), (&first_state, &stale)] {
        let record = v1::TransferContentUploads {
            transfer_id: state.transfer_id.clone(),
            revision: state.revision,
            uploads: vec![upload_to_proto(upload)],
        };
        publish_at_subject(
            &store,
            &attachments_subject(B, UPLOAD_ISSUE, &state.transfer_id),
            encode_record(&record, ATTACHMENT_CONTENT_EVENT)?,
        )
        .await?;
    }

    assert_eq!(
        local_issue_uploads(store.stream(), B, UPLOAD_ISSUE).await?,
        Some(vec![expected])
    );
    Ok(())
}
