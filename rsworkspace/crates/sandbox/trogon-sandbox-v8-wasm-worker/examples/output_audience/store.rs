use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub(super) enum Audience {
    Finance,
    Public,
}

impl Audience {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Finance => "Finance",
            Self::Public => "Public",
        }
    }
}

impl FromSql for Audience {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "Finance" => Ok(Self::Finance),
            "Public" => Ok(Self::Public),
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "BEGIN;
         CREATE TABLE artifacts (id TEXT PRIMARY KEY, stdout TEXT NOT NULL, digest BLOB NOT NULL,
                                 audience TEXT CHECK (audience IN ('Finance', 'Public'))) STRICT;
         CREATE TABLE pending (id TEXT PRIMARY KEY, completed INTEGER NOT NULL DEFAULT 0) STRICT;
         CREATE TABLE writes (id TEXT, destination TEXT, body TEXT NOT NULL, PRIMARY KEY (id, destination)) STRICT;
         CREATE TABLE denials (id TEXT, destination TEXT, reason TEXT NOT NULL, PRIMARY KEY (id, destination)) STRICT;
         COMMIT;",
    )
}

pub(super) fn record(db: &Connection, stdout: &str, audience: Audience) -> rusqlite::Result<Uuid> {
    let id = Uuid::new_v4();
    db.execute(
        "INSERT INTO artifacts (id, stdout, digest, audience) VALUES (?1, ?2, ?3, ?4)",
        params![
            id.to_string(),
            stdout,
            Sha256::digest(stdout).as_slice(),
            audience.name()
        ],
    )?;
    Ok(id)
}

pub(super) fn enqueue(db: &mut Connection, ids: &[Uuid]) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    for id in ids {
        tx.execute(
            "INSERT INTO pending (id) VALUES (?1) ON CONFLICT (id) DO NOTHING",
            [id.to_string()],
        )?;
    }
    tx.commit()
}

#[derive(serde::Deserialize)]
pub(super) struct Artifact {
    stdout: String,
    digest: Vec<u8>,
    audience: Option<Audience>,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum DenialError {
    #[error("missing artifact")]
    MissingArtifact,
    #[error("missing audience")]
    MissingAudience,
    #[error("digest mismatch")]
    DigestMismatch,
    #[error("requires Finance audience")]
    RequiresFinance,
}

pub(super) fn authorized_body(artifact: Option<&Artifact>, destination: Audience) -> Result<&str, DenialError> {
    let artifact = artifact.ok_or(DenialError::MissingArtifact)?;
    let source = artifact.audience.ok_or(DenialError::MissingAudience)?;
    if Sha256::digest(&artifact.stdout).as_slice() != artifact.digest {
        return Err(DenialError::DigestMismatch);
    }
    if source == Audience::Finance && destination == Audience::Public {
        return Err(DenialError::RequiresFinance);
    }
    Ok(&artifact.stdout)
}

pub(super) fn deliver_pending(db: &mut Connection) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    let ids = tx
        .prepare("SELECT id FROM pending WHERE completed = 0")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        let artifact = tx
            .query_row(
                "SELECT stdout, digest, audience FROM artifacts WHERE id = ?1",
                [&id],
                |row| {
                    Ok(Artifact {
                        stdout: row.get(0)?,
                        digest: row.get(1)?,
                        audience: row.get(2)?,
                    })
                },
            )
            .optional()?;
        for (destination, audience) in [("ticket", Audience::Finance), ("page", Audience::Public)] {
            match authorized_body(artifact.as_ref(), audience) {
                Ok(body) => tx.execute("INSERT INTO writes VALUES (?1, ?2, ?3)", params![id, destination, body])?,
                Err(reason) => tx.execute(
                    "INSERT INTO denials VALUES (?1, ?2, ?3)",
                    params![id, destination, reason.to_string()],
                )?,
            };
        }
        tx.execute("UPDATE pending SET completed = 1 WHERE id = ?1", [&id])?;
    }
    tx.commit()
}
