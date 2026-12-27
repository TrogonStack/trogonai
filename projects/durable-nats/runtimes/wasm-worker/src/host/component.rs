use super::*;
use serde::{de::DeserializeOwned, Serialize};
use wasmtime::component::{Component, HasSelf, Linker};

wasmtime::component::bindgen!({
    path: "wit",
    world: "replay-patch",
    imports: { default: async | trappable },
    exports: { default: async },
});

use self::durable::nats::{byte_checkpoint, diagnostics, workflow};
use crate::checkpoint::ByteCheckpoint;

pub(super) async fn execute(
    store: &mut Store<HostState>,
    module: &Component,
    input: i64,
) -> Result<i64> {
    let limits = store.data().limits;
    let mut linker = Linker::new(store.engine());
    let wrap = |e: wasmtime::Error| ClientError::from(WasmError::Instantiate(e.to_string()));
    workflow::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state).map_err(wrap)?;
    byte_checkpoint::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state).map_err(wrap)?;
    if store.data().playback.as_ref().is_some_and(|p| p.patched) {
        diagnostics::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state).map_err(wrap)?;
    }
    let guest = ReplayPatch::instantiate_async(&mut *store, module, &linker)
        .await
        .map_err(|e| classify(store, e, limits, true))?;
    guest
        .call_run(&mut *store, input)
        .await
        .map_err(|e| classify(store, e, limits, false))
}

impl diagnostics::Host for HostState {
    async fn debug(&mut self, text: String) -> wasmtime::Result<()> {
        if let Some(playback) = &self.playback {
            if let Some(n) = playback.debug_budget(text.len() as i32) {
                playback.debug(&text[..text.floor_char_boundary(n as usize)]);
            }
        }
        Ok(())
    }
}

impl byte_checkpoint::Host for HostState {
    async fn restore(&mut self) -> wasmtime::Result<Option<byte_checkpoint::State>> {
        let stored = restore_state::<serde_json::Value>(self)
            .await
            .and_then(|stored| stored.map(ByteCheckpoint::decode).transpose())
            .map_err(|e| self.fail(e))?;
        Ok(stored.map(|state| {
            let (schema_version, data) = state.into_parts();
            byte_checkpoint::State {
                schema_version,
                data,
            }
        }))
    }

    async fn save(&mut self, state: byte_checkpoint::State) -> wasmtime::Result<()> {
        let stored = ByteCheckpoint::new(state.schema_version, state.data)
            .and_then(|state| state.encode())
            .map_err(|e| self.fail(e))?;
        save_state(self, "byte-checkpoint", &stored)
            .await
            .map_err(|e| self.fail(e))
    }
}

async fn restore_state<T: DeserializeOwned>(state: &mut HostState) -> Result<Option<T>> {
    if !state.trace.is_empty() {
        return Err(ClientError::Terminal(
            "restore-checkpoint must precede other workflow calls".into(),
        ));
    }
    state.ctx.restore_checkpoint().await
}

async fn save_state<T: Serialize>(state: &mut HostState, operation: &str, value: &T) -> Result<()> {
    coarse(
        state,
        ChildIdentity::Function(durable_nats_sdk::context::CHECKPOINT_FUNCTION.into()),
        operation,
        |ctx, headers| async move { ctx.checkpoint_with_headers(value, &headers).await },
    )
    .await
    .and_then(|(_, outcome)| outcome)
}

pub(super) use workflow::Host;

impl workflow::Host for HostState {
    async fn now(&mut self) -> wasmtime::Result<i64> {
        let entry = fine(self, FineKind::Now).await.map_err(|e| self.fail(e))?;
        let BatchEntry::Now(now) = entry else {
            unreachable!("kind was checked")
        };
        self.trace.push(HostValue::Now(now.as_i64()));
        Ok(now.as_i64())
    }

    async fn random(&mut self) -> wasmtime::Result<f64> {
        let entry = fine(self, FineKind::Random)
            .await
            .map_err(|e| self.fail(e))?;
        let BatchEntry::Random(random) = entry else {
            unreachable!("kind was checked")
        };
        self.trace.push(HostValue::Random(random.as_f64()));
        Ok(random.as_f64())
    }

    async fn sleep(&mut self, millis: i64) -> wasmtime::Result<()> {
        let duration = Duration::from_millis(millis.max(0) as u64);
        coarse(
            self,
            ChildIdentity::Timer,
            &format!("sleep({millis})"),
            |ctx, headers| async move { ctx.sleep_with(duration, &headers).await },
        )
        .await
        .and_then(|(_, outcome)| outcome)
        .map_err(|e| self.fail(e))?;
        self.trace.push(HostValue::Slept(millis));
        Ok(())
    }

    async fn version(&mut self, change_id: String, latest: u32) -> wasmtime::Result<u32> {
        let result = async {
            if let Some(playback) = &self.playback {
                playback.version(&change_id)?;
            }
            self.ctx.version(&change_id, latest).await
        }
        .await;
        let version = result.map_err(|e| self.fail(e))?;
        self.trace.push(HostValue::Version { change_id, version });
        Ok(version)
    }

    async fn restore_checkpoint(&mut self) -> wasmtime::Result<Option<i64>> {
        restore_state(self).await.map_err(|e| self.fail(e))
    }

    async fn checkpoint(&mut self, state: i64) -> wasmtime::Result<()> {
        save_state(self, "checkpoint", &state)
            .await
            .map_err(|e| self.fail(e))
    }

    async fn call(&mut self, function: String, arg: i64) -> wasmtime::Result<i64> {
        let result = call_child(self, &function, arg, "call")
            .await
            .and_then(|(_, outcome)| outcome)
            .map_err(|e| self.fail(e))?;
        self.trace.push(HostValue::Call { function, result });
        Ok(result)
    }

    async fn try_call(
        &mut self,
        function: String,
        arg: i64,
    ) -> wasmtime::Result<std::result::Result<i64, String>> {
        let (child_id, outcome) = call_child(self, &function, arg, "try_call")
            .await
            .map_err(|e| self.fail(e))?;
        let result = match outcome {
            Ok(value) => Ok(value),
            Err(error) => Err(recorded_rejection(self, &child_id, error)
                .await
                .map_err(|e| self.fail(e))?),
        };
        self.trace.push(HostValue::TryCall {
            function,
            result: result.clone(),
        });
        Ok(result)
    }

    async fn rpc(
        &mut self,
        name: String,
        args: String,
    ) -> wasmtime::Result<std::result::Result<String, String>> {
        let args = self.json_args(&args)?;
        let function = FunctionName::new(name);
        let (child_id, outcome) = rpc_child(self, &function, args)
            .await
            .map_err(|e| self.fail(e))?;
        let outcome = child_outcome(self, &child_id, outcome)
            .await
            .map_err(|e| self.fail(e))?;
        self.trace.push(HostValue::Rpc {
            function,
            outcome: outcome.clone(),
        });
        Ok(outcome)
    }

    async fn detached(&mut self, name: String, args: String) -> wasmtime::Result<String> {
        let args = self.json_args(&args)?;
        let function = FunctionName::new(name);
        let handle = detached_child(self, &function, args)
            .await
            .map_err(|e| self.fail(e))?;
        let id = handle.to_string();
        self.trace.push(HostValue::Detached { function, handle });
        Ok(id)
    }

    async fn await_child(
        &mut self,
        handle: String,
    ) -> wasmtime::Result<std::result::Result<String, String>> {
        let handle = PromiseId::new(handle);
        let outcome = wait_for(self, &handle, false)
            .await
            .map_err(|e| self.fail(e))?;
        self.trace.push(HostValue::Awaited {
            handle,
            outcome: outcome.clone(),
        });
        Ok(outcome)
    }

    async fn external(
        &mut self,
        id: String,
    ) -> wasmtime::Result<std::result::Result<String, String>> {
        let id = PromiseId::new(id);
        let outcome = wait_for(self, &id, true).await.map_err(|e| self.fail(e))?;
        self.trace.push(HostValue::External {
            id,
            outcome: outcome.clone(),
        });
        Ok(outcome)
    }

    async fn timed_wait_until(
        &mut self,
        id: String,
        deadline: i64,
    ) -> wasmtime::Result<std::result::Result<String, String>> {
        let id = PromiseId::new(id);
        let outcome = timed_wait_for(self, &id, deadline)
            .await
            .map_err(|e| self.fail(e))?;
        self.trace.push(HostValue::TimedWaitUntil {
            id,
            deadline,
            outcome: outcome.clone(),
        });
        Ok(outcome)
    }

    async fn is_canceled(&mut self) -> wasmtime::Result<bool> {
        Ok(self.ctx.is_canceled())
    }

    async fn next_provider_key(&mut self) -> wasmtime::Result<String> {
        let child = self.ctx.peek_next().await;
        Ok(self.ctx.provider_key_for_step(child.id).to_string())
    }

    async fn http(
        &mut self,
        method: String,
        url: String,
        body: Vec<u8>,
    ) -> wasmtime::Result<std::result::Result<workflow::HttpResponse, workflow::HttpError>> {
        let request = HttpRequest {
            method: HttpMethod::new(method),
            url: HttpUrl::new(url),
            body: Body::new(body),
        };
        let outcome = match http_effect(self, &request).await {
            Ok(HttpOutcome::Response(response)) => Ok(workflow::HttpResponse {
                status: response.status.get(),
                body: response.body.into_bytes(),
            }),
            Ok(HttpOutcome::Failure { message }) => {
                Err(workflow::HttpError::Transport(message.message().into()))
            }
            Ok(HttpOutcome::Denied {
                reason: crate::HttpDenial::ResponseTooLarge,
            }) => Err(workflow::HttpError::ResponseTooLarge),
            Ok(HttpOutcome::Denied { reason }) => {
                Err(workflow::HttpError::Denied(reason.to_string()))
            }
            Err(ClientError::Interrupted { child_id }) => {
                Err(workflow::HttpError::Interrupted(child_id))
            }
            Err(e) => return Err(self.fail(e)),
        };
        self.trace.push(HostValue::Http {
            status: outcome.as_ref().ok().map(|r| r.status),
        });
        Ok(outcome)
    }
}

impl HostState {
    fn json_args(&mut self, args: &str) -> wasmtime::Result<JsonArgs> {
        check_args_size(self.request_cap, args.len())
            .and_then(|()| JsonArgs::parse(args.as_bytes()))
            .map_err(|e| self.fail(e))
    }
}
