//! Account-scoped Console view of the same grants managed by the local owner.
use super::*;
use crate::constants::{BAD, DENIED, DOWN};
use trogon_connector_control::connection_permissions::ConnectionPermissionRead;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum Assignment {
    Off,
    Models,
    Responses,
    Both,
    Elsewhere,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Row<'a> {
    agent: &'a str,
    revision: String,
    access: Assignment,
}

impl Assignment {
    fn local(policy: &v1::ConnectionPermissionPolicy, id: &str) -> Result<Self, Code> {
        match (admits_route(policy, id, true), admits_route(policy, id, false)) {
            (true, true) => Ok(Self::Both),
            (true, false) => Ok(Self::Models),
            (false, true) => Ok(Self::Responses),
            (false, false) => Err(DOWN),
        }
    }

    async fn read(admin: Admin<'_>, current: &ConnectionPermissionRead, id: &str) -> Result<Self, Code> {
        let Some(policy) = current.policy() else {
            return Ok(Self::Off);
        };
        let target = exact_target(policy).map_err(|_| DOWN)?;
        if target == id {
            return Self::local(policy, id);
        }
        // A disconnected account can no longer withdraw its grant. Only a
        // verified terminal revocation frees the agent for a new explicit grant.
        let facts = admin.facts(target, None).await.map_err(|_| DOWN)?;
        Ok(Self::other(facts.map(|c| c.lifecycle)))
    }

    fn other(lifecycle: Option<ConnectionLifecycle>) -> Self {
        if lifecycle == Some(ConnectionLifecycle::Revoked) {
            Self::Off
        } else {
            Self::Elsewhere
        }
    }

    fn row(self, agent: &str, revision: u64) -> Value {
        let visible = if self == Self::Elsewhere { 0 } else { revision };
        serde_json::to_value(Row {
            agent,
            revision: visible.to_string(),
            access: self,
        })
        .expect("worker access row is serializable")
    }
}

// The caller holds the shared policy lock and the authorized account's slot lock.
pub async fn workers(host: &Host, index: usize, id: &str, deployment: &Binding) -> Result<Vec<Value>, Code> {
    let storage = host.storage.as_ref().ok_or(DOWN)?;
    storage.identities.verify_gateway().await.map_err(|_| DOWN)?;
    let admin = Admin { host, storage };
    admin
        .facts(id, Some((index, deployment)))
        .await
        .map_err(|_| DOWN)?
        .ok_or(DENIED)?;
    let mut rows = Vec::with_capacity(constants::AGENTS.len());
    for agent in constants::AGENTS {
        if !storage.identities.registered(&host.tenant, agent) {
            return Err(DOWN);
        }
        let current = storage.permissions.load(agent).await?;
        let access = Assignment::read(admin, &current, id).await?;
        let mut row = access.row(agent, current.stream_revision);
        if matches!(access, Assignment::Responses | Assignment::Both) {
            let pin = storage.models.pin(agent).await.map_err(|_| DOWN)?;
            row["model"] = Value::String(pin.as_str().to_owned());
        }
        rows.push(row);
    }
    Ok(rows)
}

pub(super) struct Expected<'a> {
    id: &'a str,
    revision: u64,
}

impl Expected<'_> {
    fn require(self, actual: u64, assignment: Assignment) -> Result<(), Code> {
        if self.revision != actual || assignment == Assignment::Elsewhere {
            return Err(Code::PRECONDITION_FAILED);
        }
        Ok(())
    }

    pub(super) async fn check(self, admin: Admin<'_>, current: &ConnectionPermissionRead) -> Result<(), Code> {
        let assignment = Assignment::read(admin, current, self.id).await?;
        self.require(current.stream_revision, assignment)
    }
}

struct Change<'a> {
    agent: &'a str,
    revision: u64,
    access: Option<Access>,
}

impl<'a> Change<'a> {
    fn parse(form: &'a Form) -> Result<Self, Code> {
        form.only(&["slot", "connectionId", "agent", "revision", "access", "model"])?;
        let agent = form.get("agent").ok_or(BAD)?;
        let raw = form.get("revision").ok_or(BAD)?;
        let revision = raw.parse::<u64>().map_err(|_| BAD)?;
        if revision.to_string() != raw {
            return Err(BAD);
        }
        let access = match (form.get("access").ok_or(BAD)?, form.get("model")) {
            ("off", None) => None,
            (access, model) => Some(Access::parse(access, model)?),
        };
        Ok(Self {
            agent,
            revision,
            access,
        })
    }
}

// The caller holds the exclusive policy lock and the authorized account's slot lock.
pub async fn change(host: &Host, index: usize, id: &str, deployment: &Binding, form: &Form) -> Result<(), Code> {
    if owner::slot(form)? != index || form.get("connectionId") != Some(id) {
        return Err(DENIED);
    }
    let storage = host.storage.as_ref().ok_or(DOWN)?;
    let Change {
        agent,
        revision,
        access,
    } = Change::parse(form)?;
    let selection = access.map(|access| (index, id.to_owned(), *deployment, access));
    Box::pin(
        storage
            .permissions
            .apply(host, agent, selection, Some(Expected { id, revision })),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_exact_route_grants_can_be_edited() {
        for (models, responses, assignment) in [
            (true, false, Assignment::Models),
            (false, true, Assignment::Responses),
            (true, true, Assignment::Both),
        ] {
            let scope = policy("account", models, responses);
            assert_eq!(Assignment::local(&scope, "account"), Ok(assignment));
            assert!(Assignment::local(&scope, "other").is_err());
        }
        let mut broad = policy("account", true, true);
        broad.permitted[0].ceiling = Default::default();
        assert!(Assignment::local(&broad, "account").is_err());
    }

    #[test]
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            serde_json_macro,
            reason = "test compares a deliberately dynamic worker-access JSON value"
        )
    )]
    fn only_verified_revocation_frees_a_worker_on_another_connection() {
        assert_eq!(Assignment::other(Some(ConnectionLifecycle::Revoked)), Assignment::Off);
        for lifecycle in [
            None,
            Some(ConnectionLifecycle::Pending),
            Some(ConnectionLifecycle::Active),
            Some(ConnectionLifecycle::Suspended),
            Some(ConnectionLifecycle::Degraded),
            Some(ConnectionLifecycle::ReconnectRequired),
        ] {
            assert_eq!(Assignment::other(lifecycle), Assignment::Elsewhere);
        }
    }

    #[test]
    fn foreign_grants_are_redacted_and_all_edits_require_the_current_revision() {
        assert_eq!(
            Assignment::Elsewhere.row("worker-b", 42),
            json!({"agent":"worker-b","revision":"0","access":"elsewhere"})
        );
        let expected = |revision| Expected {
            id: "account",
            revision,
        };
        let stale = Err(Code::PRECONDITION_FAILED);
        assert_eq!(expected(42).require(42, Assignment::Elsewhere), stale);
        assert_eq!(expected(41).require(42, Assignment::Both), stale);
        assert_eq!(expected(0).require(42, Assignment::Off), stale);
        assert_eq!(expected(0).require(0, Assignment::Off), Ok(()));
        assert_eq!(expected(42).require(42, Assignment::Both), Ok(()));
        assert_eq!(
            Assignment::Off.row("worker-a", u64::MAX)["revision"],
            u64::MAX.to_string()
        );
    }

    #[test]
    fn change_requires_canonical_revision_and_access_specific_fields() {
        let valid = |fields: &str| {
            let body = format!("slot=personal&connectionId=account&agent=worker-a&{fields}");
            Form::parse(body.as_bytes()).is_ok_and(|form| Change::parse(&form).is_ok())
        };
        for fields in [
            "revision=0&access=models",
            "revision=18446744073709551615&access=both&model=catalog-a",
            "revision=7&access=responses&model=catalog-b",
            "revision=8&access=off",
        ] {
            assert!(valid(fields));
        }
        for fields in [
            "access=off",
            "revision=18446744073709551616&access=off",
            "revision=00&access=off",
            "revision=%2B3&access=off",
            "revision=1&revision=2&access=off",
            "revision=1&access=off&model=catalog-a",
            "revision=1&access=models&model=catalog-a",
            "revision=1&access=elsewhere",
            "revision=1&access=responses",
            "revision=1&access=both&model=invalid+slug",
            "revision=1&access=models&project=other",
        ] {
            assert!(!valid(fields));
        }
    }
}
