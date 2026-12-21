use super::{
    Catalog, Definition, DefinitionEvent, DefinitionKind, FieldKind, IssueError, OptionDefinition, Visibility,
};
use std::collections::BTreeSet;

impl Catalog {
    pub fn starter_definitions(&self) -> Result<Vec<DefinitionEvent>, IssueError> {
        let mut catalog = self.clone();
        let mut events = Vec::new();
        let mut types = BTreeSet::new();
        let mut feature = BTreeSet::new();
        for (id, name, color) in [
            ("bug", "Bug", "d73a4a"),
            ("task", "Task", "1a7f37"),
            ("feature", "Feature", "8250df"),
        ] {
            catalog.add_starter(id, name, DefinitionKind::IssueType { color: color.into() }, &mut events)?;
            if let Some(found) = catalog.entries.values().find(|entry| {
                !entry.retired
                    && matches!(entry.kind, DefinitionKind::IssueType { .. })
                    && entry.name.eq_ignore_ascii_case(name)
            }) {
                types.insert(found.id.clone());
                if id == "feature" {
                    feature.insert(found.id.clone());
                }
            }
        }
        let priority = options(&[
            ("p0", "Urgent", "b60205"),
            ("p1", "High", "ff6600"),
            ("p2", "Medium", "bf8700"),
            ("p3", "Low", "2da44e"),
        ]);
        let effort = options(&[
            ("high", "High", "8250df"),
            ("medium", "Medium", "0969da"),
            ("low", "Low", "1a7f37"),
        ]);
        for (id, name, kind, pinned_types, pin_untyped) in [
            ("priority", "Priority", priority, &types, true),
            ("effort", "Effort", effort, &types, false),
            ("start-date", "Start date", FieldKind::Date, &feature, false),
            ("target-date", "Target date", FieldKind::Date, &feature, false),
        ] {
            catalog.add_starter(
                id,
                name,
                DefinitionKind::Field {
                    kind,
                    visibility: Visibility::Restricted,
                    pinned_types: pinned_types.clone(),
                    pin_untyped,
                },
                &mut events,
            )?;
        }
        Ok(events)
    }

    fn add_starter(
        &mut self,
        id: &str,
        name: &str,
        kind: DefinitionKind,
        events: &mut Vec<DefinitionEvent>,
    ) -> Result<(), IssueError> {
        if self.revisions.contains_key(id)
            || self.entries.values().any(|entry| {
                std::mem::discriminant(&entry.kind) == std::mem::discriminant(&kind)
                    && entry.name.eq_ignore_ascii_case(name)
            })
        {
            return Ok(());
        }
        let definition = Definition {
            id: id.into(),
            name: name.into(),
            description: String::new(),
            revision: 0,
            retired: false,
            kind,
        };
        let event = self.edit(id, 0, Some(definition))?;
        self.apply(&event)?;
        events.push(event);
        Ok(())
    }
}

fn options(values: &[(&str, &str, &str)]) -> FieldKind {
    FieldKind::SingleSelect(
        values
            .iter()
            .map(|&(id, name, color)| OptionDefinition {
                id: id.into(),
                name: name.into(),
                description: String::new(),
                color: color.into(),
                retired: false,
            })
            .collect(),
    )
}
