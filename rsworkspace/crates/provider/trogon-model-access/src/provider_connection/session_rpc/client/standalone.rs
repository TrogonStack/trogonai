//! A single approved workload account exposes only its selected native protocol.
use super::*;
use crate::provider_connection::validation::session::oauth::GatewayAccount;

use super::constants::{HISTORY_TIMEOUT, RECHECK};

impl MessagesEndpoint {
    /// Stop the listener and cancel outstanding requests on shutdown,
    /// withdrawal of the approved account, or expiry of the local credential.
    pub async fn serve_standalone(
        self,
        account: GatewayAccount,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), SettingsError> {
        self.serve_standalone_instrumented(account, shutdown, std::convert::identity)
            .await
    }

    /// Install host telemetry once around the authenticated native listener.
    pub async fn serve_standalone_instrumented(
        mut self,
        account: GatewayAccount,
        shutdown: impl Future<Output = ()>,
        instrument: impl FnOnce(Router) -> Router + Send,
    ) -> Result<(), SettingsError> {
        if self.identity.mode != Mode::Native {
            return Err(SettingsError::Policy);
        }
        let key = account
            .selection(&self.identity.caller)
            .map_err(|_| SettingsError::Policy)?;
        self.identity.standalone = Some((account.protocol(), account.connection_digest()));
        let expires = self.identity.expires;
        let (approval, live) = tokio::sync::watch::channel(true);
        let stopped = CancellationToken::new();
        let _guard = stopped.clone().drop_guard();
        let mut turns = Turns {
            slots: BTreeMap::new(),
            stopped,
        };
        turns.register(key, account.clone(), Arc::new(ApprovalLease::acquire(&live, expires)))?;
        let (listener, router) = self.attach(Arc::new(turns));
        let router = instrument(router);
        let monitor = async {
            loop {
                tokio::time::sleep(RECHECK).await;
                timeout(HISTORY_TIMEOUT, account.check())
                    .await
                    .map_err(|_| SettingsError::History)?
                    .map_err(|_| SettingsError::Policy)?;
            }
        };
        let result = tokio::select! {
            biased;
            () = shutdown => Ok(()),
            () = sleep_until(expires.into()) => Ok(()),
            result = monitor => result,
            result = axum::serve(listener, router) => result.map_err(|_| SettingsError::Serve),
        };
        approval.send_replace(false);
        result
    }
}

impl Account for GatewayAccount {
    fn accepts(&self, model: &str) -> bool {
        self.accepts_model(model)
    }

    async fn native(
        &self,
        caller: &Caller,
        target: NativeTarget,
        request: NativeRequest,
    ) -> Result<NativeReply, TurnError> {
        self.dispatch(caller, target, request).await
    }

    async fn count(&self, _: &Caller, _: TurnRequest<'_>) -> Result<u64, TurnError> {
        Err(TurnError::Denied)
    }

    async fn stream(&self, _: &Caller, _: TurnRequest<'_>, _: mpsc::Sender<Update>) -> Result<Update, TurnError> {
        Err(TurnError::Denied)
    }
}
