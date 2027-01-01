use crate::{
    Family, Store,
    caller::{AccessError, Caller},
};
use anyhow::Result;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{AccessContext, BoardAction, ChannelPath, Permission, Permissions},
    thread::{ThreadError, ThreadState},
};
use sha2::{Digest, Sha256};
use trogon_decider_nats::{StreamSubject, subject_current_position};
use trogon_decider_runtime::{ConflictRetryLimit, Headers};

impl Store {
    /// Cache keys include every input to the precedence resolver, including the
    /// board stream revision and the freshly checked SpiceDB memberships.
    pub async fn channel_access(
        &self,
        board: &str,
        caller: &AccessContext,
        channel: &ChannelPath,
    ) -> Result<board_domain::board::AccessDecision> {
        crate::board_id(board)?;
        let subject = StreamSubject::new(format!("trogonai.board.v1.events.{board}.board.{board}"))?;
        let position = subject_current_position(self.stream(), &subject)
            .await?
            .map(|p| p.as_u64())
            .unwrap_or_default();
        let inputs = serde_json::to_vec(&(
            board,
            position,
            channel,
            &caller.principal,
            &caller.github,
            &caller.groups,
            &caller.role_cap,
            &caller.delegated_cap,
        ))?;
        let key = URL_SAFE_NO_PAD.encode(Sha256::digest(inputs));
        if let Ok(Some(bytes)) = self.access_cache.get(&key).await
            && let Ok(decision) = serde_json::from_slice(&bytes)
        {
            return Ok(decision);
        }
        let decision = self.board_state(board).await?.resolve(caller, channel);
        // Losing a cache write may add a replay, and cannot grant access.
        let _ = self.access_cache.put(key, serde_json::to_vec(&decision)?.into()).await;
        Ok(decision)
    }

    pub async fn read_thread(&self, board: &str, caller: &Caller, thread: &str) -> Result<ThreadState> {
        let (state, _) = self.read_thread_with_permissions(board, caller, thread).await?;
        Ok(state)
    }

    pub async fn read_thread_with_permissions(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
    ) -> Result<(ThreadState, Permissions)> {
        let state = self.thread_state(board, thread).await?;
        let channel: ChannelPath = state.channel.as_ref().ok_or(ThreadError::NoThread)?.parse()?;
        let permissions = self.channel_access(board, &caller.access, &channel).await?.permissions;
        if !permissions.contains(&Permission::Read) {
            return Err(AccessError::Denied.into());
        }
        Ok((state, permissions))
    }

    pub(crate) async fn record_channel(&self, board: &str, path: ChannelPath, actor: &str) -> Result<()> {
        let action = BoardAction::CreateChannel { path: path.clone() };
        let command = board_domain::board::BoardCommand::new(board, &action)?;
        let adapter = self.aggregate(board, Family::Board)?;
        let snapshots = self.snapshot(board);
        let runtime = snapshots
            .runtime(&adapter)
            .with_conflict_retry(ConflictRetryLimit::try_new(3)?);
        let result = Box::pin(
            runtime
                .execute(&command)
                .with_headers(Headers::from_entries([("actor", actor)])?)
                .into_future(),
        )
        .await;
        if let Err(error) = result
            && !self.board_state(board).await?.channels().contains(&path)
        {
            return Err(error.into());
        }
        Ok(())
    }
}
