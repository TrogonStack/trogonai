use anyhow::{Result, ensure};

use crate::{
    Store,
    access::{AccessError, Caller, SlackRootImport, WriteReceipt},
    connector_change::ConnectorChangeInput,
    connector_import::ConnectorPostInput,
    connector_intake::{intake_thread, verify_intake_origin},
};

pub use crate::connector_intake::{ConnectorAdmission, ConnectorIntake};

impl Store {
    pub async fn import_admitted_connector_root(
        &self,
        board: &str,
        caller: &Caller,
        intake: &ConnectorIntake,
        request: ConnectorPostInput<'_>,
    ) -> Result<WriteReceipt> {
        self.refresh_connector_intake(board, caller, intake).await?;
        ensure!(
            request.key == intake.key().as_str() && request.channel == intake.channel(),
            AccessError::Denied
        );
        verify_intake_origin(intake, request.origin.as_ref())?;
        Box::pin(self.post_connector(
            board,
            caller,
            None,
            request,
            Some(intake),
            crate::connector_write::ConnectorWriteIds::default(),
        ))
        .await
    }

    pub async fn import_admitted_connector_reply(
        &self,
        board: &str,
        caller: &Caller,
        intake: &ConnectorIntake,
        thread: &str,
        request: ConnectorPostInput<'_>,
    ) -> Result<WriteReceipt> {
        self.refresh_connector_intake(board, caller, intake).await?;
        ensure!(
            request.key == intake.key().as_str() && request.channel == intake.channel(),
            AccessError::Denied
        );
        verify_intake_origin(intake, request.origin.as_ref())?;
        Box::pin(self.post_connector(
            board,
            caller,
            Some(thread),
            request,
            Some(intake),
            crate::connector_write::ConnectorWriteIds::default(),
        ))
        .await
    }

    pub async fn change_admitted_connector_message(
        &self,
        board: &str,
        caller: &Caller,
        intake: &ConnectorIntake,
        request: ConnectorChangeInput<'_>,
    ) -> Result<Option<String>> {
        self.refresh_connector_intake(board, caller, intake).await?;
        ensure!(request.key == intake.key().as_str(), AccessError::Denied);
        match &request.target {
            crate::connector_change::ConnectorTargetInput::Origin { thread, .. }
            | crate::connector_change::ConnectorTargetInput::RootOrigin(thread) => {
                ensure!(intake_thread(intake, thread), AccessError::Denied);
            }
            crate::connector_change::ConnectorTargetInput::Message(_)
            | crate::connector_change::ConnectorTargetInput::NativeMessage { .. } => {}
        }
        Box::pin(self.change_connector_message_scoped(
            board,
            caller,
            request,
            Some(intake),
            crate::connector_write::ConnectorWriteIds::default(),
            None,
        ))
        .await
    }

    pub async fn import_admitted_slack_root(
        &self,
        board: &str,
        caller: &Caller,
        admission: &ConnectorAdmission,
        request: SlackRootImport<'_>,
    ) -> Result<WriteReceipt> {
        ensure!(
            admission.board() == board
                && admission.owner() == &caller.access.principal
                && admission.key().as_str() == request.key
                && admission.external_thread() == request.external_thread
                && admission.channel() == request.channel
                && request.origin.as_ref().is_some_and(|origin| {
                    origin.channel == admission.source().as_str() && origin.thread == admission.external_thread()
                }),
            AccessError::Denied
        );
        let current = self
            .admit_connector_source(
                board,
                caller,
                request.key,
                admission.source().as_str(),
                request.external_thread,
            )
            .await?;
        ensure!(current.channel() == admission.channel(), AccessError::Denied);
        self.import_slack_root(board, caller, request).await
    }
}
