use super::Engine;
use anyhow::Result;
use rusqlite::params;
use std::fs::File;
use trogon_workflows::{
    journal::{Dispatch, DispatchError},
    runtime::Request,
};

pub(super) struct Sessions<'a> {
    pub engine: &'a Engine,
    pub run: &'a str,
}

impl Sessions<'_> {
    fn record(&self, request: &Request, status: &str, session: &str, output: &str) -> Result<()> {
        self.engine.catalog.lock()?.execute(
            "INSERT INTO sessions(run,occurrence,status,session,output) VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(run,occurrence) DO UPDATE SET status=excluded.status,session=excluded.session,output=excluded.output",
             params![self.run,request.key,status,session,output])?;
        Ok(())
    }
}

impl Dispatch for Sessions<'_> {
    fn dispatch(&self, request: &Request, stdout: File) -> Result<String, DispatchError> {
        self.record(request, "running", "", "")
            .map_err(DispatchError::NotStarted)?;
        let catalog = &self.engine.catalog;
        let result = catalog
            .host
            .session(request, stdout, &catalog.home.join("agent"), &self.engine.binary);
        match result {
            Ok(receipt) => {
                self.record(request, "completed", &receipt.session_id, &receipt.final_output)
                    .map_err(DispatchError::Uncertain)?;
                Ok(receipt.final_output)
            }
            Err(error) => {
                let status = match error {
                    DispatchError::Uncertain(_) => "uncertain",
                    DispatchError::NotStarted(_) => "failed",
                };
                self.record(request, status, "", "").map_err(DispatchError::Uncertain)?;
                Err(error)
            }
        }
    }
}
