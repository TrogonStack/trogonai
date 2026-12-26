use trogon_sandbox_wasmkernel_protocol::{
    Capacities, Frame, GuestPath, HostMessage, RequestId, RunRequest, Who, WorkerMessage,
};
use wasmkernel_sandbox::Sandbox;

use crate::in_flight::InFlight;
use crate::private_dir::PrivateDir;
use crate::request_error::RequestError;
use crate::run::run;
use crate::saved_state::SavedState;
use crate::switch::Switch;
use crate::worker_link::WorkerLink;

/// Starts each of the worker's requests on the sandbox. Nothing here waits for the guest.
pub(crate) struct Requests {
    sandbox: Sandbox,
    state_dir: PrivateDir,
    capacities: Capacities,
    in_flight: InFlight,
    link: WorkerLink,
}

impl Requests {
    pub(crate) fn new(sandbox: Sandbox, state_dir: PrivateDir, capacities: Capacities, link: WorkerLink) -> Self {
        Self {
            in_flight: InFlight::new(capacities.max_running_per_sandbox as usize),
            sandbox,
            state_dir,
            capacities,
            link,
        }
    }

    pub(crate) fn start(&self, frame: Frame<WorkerMessage>) {
        let (message, payload) = frame.into_parts();
        match message {
            // The reader keeps every hello for itself.
            WorkerMessage::Hello { .. } => {}
            WorkerMessage::Run(request) => self.run(request, payload),
            WorkerMessage::Kill { id } => self.in_flight.kill(id),
            WorkerMessage::ReadFile { id, path, who } => self.answer(id, move |sandbox| {
                let data = sandbox.read_file(&path.as_operand(), who_of(who))?;
                Ok((HostMessage::File { id }, data))
            }),
            WorkerMessage::WriteFile { id, path, who } => self.write_file(id, path, who, payload),
            WorkerMessage::Save { id } => {
                let state_dir = self.state_dir.clone();
                self.answer(id, move |sandbox| {
                    let SavedState { file, sha256, bytes } = SavedState::save(sandbox, &state_dir)?;
                    let saved = HostMessage::Saved {
                        id,
                        file,
                        sha256,
                        bytes,
                    };
                    Ok((saved, Vec::new()))
                });
            }
        }
    }

    fn run(&self, request: RunRequest, stdin: Vec<u8>) {
        let (sandbox, capacities, link) = (self.sandbox.clone(), self.capacities, self.link.clone());
        self.begin(request.id, move |kill| {
            let exited = run(&sandbox, request, stdin, &capacities, kill, &link)?;
            Ok((HostMessage::Exited(exited), Vec::new()))
        });
    }

    fn write_file(&self, id: RequestId, path: GuestPath, who: Who, data: Vec<u8>) {
        self.answer(id, move |sandbox| {
            sandbox.write_file(&path.as_operand(), &data, who_of(who))?;
            Ok((HostMessage::Written { id }, Vec::new()))
        });
    }

    fn answer(
        &self,
        id: RequestId,
        work: impl FnOnce(&Sandbox) -> Result<(HostMessage, Vec<u8>), RequestError> + Send + 'static,
    ) {
        let sandbox = self.sandbox.clone();
        self.begin(id, move |_| work(&sandbox));
    }

    fn begin(
        &self,
        id: RequestId,
        work: impl FnOnce(&Switch) -> Result<(HostMessage, Vec<u8>), RequestError> + Send + 'static,
    ) {
        let link = self.link.clone();
        let reply = move |done| match done {
            Ok((message, payload)) => link.send_with(message, payload),
            Err(e) => refuse(&link, id, &e),
        };
        if let Err(e) = self.in_flight.start(id, work, reply) {
            refuse(&self.link, id, &e);
        }
    }
}

fn refuse(link: &WorkerLink, id: RequestId, error: &RequestError) {
    link.send_error(Some(id), error.code(), error.to_string());
}

fn who_of(who: Who) -> wasmkernel_sandbox::Who {
    match who {
        Who::User => wasmkernel_sandbox::Who::User,
        Who::Root => wasmkernel_sandbox::Who::Root,
    }
}
