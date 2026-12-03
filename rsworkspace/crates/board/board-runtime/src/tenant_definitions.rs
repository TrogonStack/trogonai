use crate::{
    Store,
    access::{AccessError, Caller},
    batch::Append,
};
use anyhow::{Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::{
    board::Permission,
    issue::IssueError,
    tenant_definitions::{Catalog, Definition, DefinitionEvent},
};

const SUBJECT: &str = "board.v1.events.tenant.issue_definitions.catalog";
const KIND: &str = "tenant.issue_definition_changed";
const STARTER_SUBJECT: &str = "board.v1.events.tenant.issue_definitions.starter_v1";

fn tenant_access(caller: &Caller, permission: Permission) -> Result<()> {
    ensure!(
        caller.access.role_cap.contains(&permission)
            && (permission != Permission::Manage || caller.access.delegated_cap.is_none())
            && caller
                .access
                .delegated_cap
                .as_ref()
                .is_none_or(|c| c.contains(&permission)),
        AccessError::Denied
    );
    Ok(())
}

impl Store {
    pub async fn provision_starter_definitions(&self) -> Result<()> {
        self.initialize_starter_catalog("board-service").await
    }

    pub async fn initialize_tenant_issue_definitions(&self, caller: &Caller) -> Result<Vec<Definition>> {
        tenant_access(caller, Permission::Manage)?;
        self.initialize_starter_catalog(&caller.actor()).await?;
        self.list_tenant_issue_definitions(caller, false).await
    }

    async fn initialize_starter_catalog(&self, actor: &str) -> Result<()> {
        for _ in 0..10 {
            let head = self.stream.get_info().await?.state.last_sequence;
            match self.stream.get_last_raw_message_by_subject(STARTER_SUBJECT).await {
                Ok(_) => return Ok(()),
                Err(e) if e.kind() == RawMessageErrorKind::NoMessageFound => {}
                Err(e) => return Err(e.into()),
            }
            let catalog = self.tenant_definitions_at(head).await?;
            let mut batch = catalog
                .starter_definitions()?
                .into_iter()
                .map(|event| Append::new(SUBJECT.into(), KIND, &event))
                .collect::<Result<Vec<_>>>()?;
            // The marker shares the commit with ordinary definition events so old journals and readers stay compatible.
            batch.push(Append::new(
                STARTER_SUBJECT.into(),
                "tenant.issue_defaults_initialized",
                &(),
            )?);
            if self.append_batch_at(head, actor, &batch).await? {
                return Ok(());
            }
        }
        Err(IssueError::RevisionConflict.into())
    }

    pub(crate) async fn tenant_definitions_at(&self, head: u64) -> Result<Catalog> {
        self.tenant_projection(
            head,
            SUBJECT,
            "tenant.issue_definitions.v1",
            |mut catalog: Catalog, _, data| {
                ensure!(data.event_type == KIND, IssueError::Invalid("tenant definition event"));
                catalog.apply(&serde_json::from_slice::<DefinitionEvent>(data.payload)?)?;
                Ok(catalog)
            },
        )
        .await
    }
    pub(crate) async fn tenant_definitions(&self) -> Result<Catalog> {
        self.tenant_definitions_at(self.stream.get_info().await?.state.last_sequence)
            .await
    }

    pub async fn list_tenant_issue_definitions(
        &self,
        caller: &Caller,
        include_retired: bool,
    ) -> Result<Vec<Definition>> {
        tenant_access(caller, Permission::Read)?;
        if include_retired {
            tenant_access(caller, Permission::Manage)?;
        }
        Ok(self
            .tenant_definitions()
            .await?
            .entries
            .into_values()
            .filter(|d| include_retired || !d.retired)
            .map(|mut d| {
                if !include_retired
                    && let board_domain::tenant_definitions::DefinitionKind::Field {
                        kind:
                            board_domain::tenant_definitions::FieldKind::SingleSelect(options)
                            | board_domain::tenant_definitions::FieldKind::MultiSelect(options),
                        ..
                    } = &mut d.kind
                {
                    options.retain(|option| !option.retired);
                }
                d
            })
            .collect())
    }

    pub async fn change_tenant_issue_definition(
        &self,
        caller: &Caller,
        id: &str,
        expected: u64,
        definition: Option<Definition>,
    ) -> Result<DefinitionEvent> {
        tenant_access(caller, Permission::Manage)?;
        for _ in 0..10 {
            let head = self.stream.get_info().await?.state.last_sequence;
            let catalog = self.tenant_definitions_at(head).await?;
            let event = catalog.edit(id, expected, definition.clone())?;
            if self
                .append_board_event_at(head, SUBJECT.into(), KIND, &caller.actor(), serde_json::to_vec(&event)?)
                .await?
            {
                return Ok(event);
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}
