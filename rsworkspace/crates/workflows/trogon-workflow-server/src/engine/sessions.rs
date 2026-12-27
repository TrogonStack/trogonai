use super::Engine;
use anyhow::{Result, ensure};
use rusqlite::params;
use std::{fs::File, io::Read};
use trogon_workflows::{
    host::SessionResult,
    journal::{Dispatch, DispatchError},
    runtime::Request,
};

pub(super) struct Sessions<'a> {
    pub engine: &'a Engine,
    pub run: &'a str,
}

impl Sessions<'_> {
    pub(super) fn restore_reconciled(&self) -> Result<()> {
        let occurrences = {
            let db = self.engine.catalog.lock()?;
            let mut query =
                db.prepare("SELECT occurrence FROM sessions WHERE run=?1 AND status IN ('running','uncertain')")?;
            query
                .query_map([self.run], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for key in occurrences {
            let Some((path, output)) = self.engine.journal.reconciled_result(self.run, &key)? else {
                continue;
            };
            let mut bytes = Vec::new();
            File::open(&path)?.take(1_048_577).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= 1_048_576, "session receipt too large");
            let receipt: SessionResult = serde_json::from_slice(&bytes)?;
            ensure!(
                !receipt.session_id.trim().is_empty() && receipt.final_output == output,
                "receipt does not match reconciled session"
            );
            self.record(&key, "completed", &receipt.session_id, &output)?;
            let _ = std::fs::remove_file(path);
        }
        Ok(())
    }

    fn record(&self, key: &str, status: &str, session: &str, output: &str) -> Result<()> {
        self.engine.catalog.lock()?.execute(
            "INSERT INTO sessions(run,occurrence,status,session,output) VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(run,occurrence) DO UPDATE SET status=excluded.status,session=excluded.session,output=excluded.output",
             params![self.run,key,status,session,output])?;
        Ok(())
    }
}

impl Dispatch for Sessions<'_> {
    fn dispatch(&self, request: &Request, stdout: File) -> Result<String, DispatchError> {
        self.record(&request.key, "running", "", "")
            .map_err(DispatchError::NotStarted)?;
        let catalog = &self.engine.catalog;
        let result = catalog
            .host
            .session(request, stdout, &catalog.home.join("agent"), &self.engine.binary);
        match result {
            Ok(receipt) => {
                self.record(&request.key, "completed", &receipt.session_id, &receipt.final_output)
                    .map_err(DispatchError::Uncertain)?;
                Ok(receipt.final_output)
            }
            Err(error) => {
                let status = match error {
                    DispatchError::Uncertain(_) => "uncertain",
                    DispatchError::NotStarted(_) => "failed",
                };
                self.record(&request.key, status, "", "")
                    .map_err(DispatchError::Uncertain)?;
                Err(error)
            }
        }
    }
}
