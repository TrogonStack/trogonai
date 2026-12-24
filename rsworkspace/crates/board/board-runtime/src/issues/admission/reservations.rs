use crate::{
    Store,
    reservation::{Claimed, Exclusive, message_identity, thread_identity},
};
use anyhow::{Result, ensure};
use board_domain::thread::ThreadError;

impl Store {
    pub(crate) async fn reserve_native_root(&self, board: &str, thread: &str, fingerprint: [u8; 32]) -> Result<()> {
        let identity = thread_identity(thread)?;
        let home = self
            .issue_storage_home(board, &crate::issues::issue_for_thread(thread)?)
            .await?;
        let owner = format!("{home}/{thread}");
        ensure!(
            self.reserve_fingerprinted(board, &identity, &owner, Some(fingerprint))
                .await?
                .is_owned(),
            ThreadError::ThreadExists
        );
        self.reserve_message_id(board, thread, thread, Some(fingerprint)).await
    }

    /// Reserves an explicit message id for `thread`, failing with `MessageExists` when another thread
    /// holds it.
    pub(crate) async fn reserve_message_id(
        &self,
        board: &str,
        thread: &str,
        id: &str,
        fingerprint: Option<[u8; 32]>,
    ) -> Result<()> {
        let identity = message_identity(id)?;
        ensure!(
            self.reserve_fingerprinted(board, &identity, thread, fingerprint)
                .await?
                .is_owned(),
            ThreadError::MessageExists
        );
        Ok(())
    }

    /// Claims an explicit message id for `thread` so the claim can be given back, reusing `prior`
    /// when an earlier attempt of the same write acquired it.
    pub(crate) async fn claim_message_id(
        &self,
        board: &str,
        thread: &str,
        id: &str,
        prior: Option<&Exclusive>,
    ) -> Result<Claimed> {
        let identity = message_identity(id)?;
        self.claim(board, &identity, thread, prior).await
    }
}
