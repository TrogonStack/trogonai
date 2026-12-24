use super::*;
use futures_util::StreamExt;
use trogonai_harness_host::handoff::HandoffError;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TakeoverAt {
    DiscoveryHead,
    DiscoveryChunk,
    PostHead,
}

struct TakeoverHttp {
    service: Arc<ControlledService>,
    at: TakeoverAt,
    request: Mutex<Option<ClaimRequest>>,
    successor: Arc<Mutex<Option<WorkerClaim>>>,
}

impl TakeoverHttp {
    fn new(fixture: &Fixture, at: TakeoverAt) -> Arc<Self> {
        Arc::new(Self {
            service: fixture.service.clone(),
            at,
            request: Mutex::new(Some(ClaimRequest {
                journal_id: group(),
                worker: WorkerId::new("outgoing-successor").unwrap(),
                predecessor: Some(fixture.claim.epoch()),
                deadline: UnixMillis::new(1000),
                recovery_limit: RecoveryLimit::new(4).unwrap(),
            })),
            successor: Arc::default(),
        })
    }

    async fn take_over(&self) {
        let request = self.request.lock().unwrap().take();
        if let Some(request) = request {
            let claim = self.service.store.claim(request).await.unwrap();
            *self.successor.lock().unwrap() = Some(claim);
        }
    }

    fn successor(&self) -> WorkerClaim {
        self.successor
            .lock()
            .unwrap()
            .clone()
            .expect("transport callback acquired the successor claim")
    }

    fn driver(self: &Arc<Self>) -> RapOutbound {
        RapOutbound::new(
            OutboundBinding::new(
                producer(),
                group(),
                AdmittedRapEndpoint::admitted(BASE.to_owned(), INVOKE.to_owned()),
                CallbackDestination::admitted(CALLBACK.to_owned()),
                ReadOnlyTool::admitted(tool()),
                credential(),
            ),
            self.clone(),
            Some(self.service.clone()),
        )
    }
}

#[async_trait]
impl HttpTransport for TakeoverHttp {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let method = request.method;
        let mut response = self.service.send(request).await?;
        if (method == Method::Get && self.at == TakeoverAt::DiscoveryHead)
            || (method == Method::Post && self.at == TakeoverAt::PostHead)
        {
            self.take_over().await;
        } else if method == Method::Get && self.at == TakeoverAt::DiscoveryChunk {
            let request = self.request.lock().unwrap().take();
            if let Some(request) = request {
                let store = self.service.store.clone();
                let successor = self.successor.clone();
                let callback = stream::once(async move {
                    let claim = store.claim(request).await.unwrap();
                    *successor.lock().unwrap() = Some(claim);
                    Ok(Vec::new().into())
                });
                response.body = Box::pin(callback.chain(response.body));
            }
        }
        Ok(response)
    }
}

async fn takeover_during_discovery_refuses_post(at: TakeoverAt) {
    let fixture = Fixture::seeded().await;
    let http = TakeoverHttp::new(&fixture, at);
    let driver = http.driver();
    let result = fixture.dispatch(&driver).await;
    let successor = http.successor();
    assert_ne!(successor.epoch(), fixture.claim.epoch());
    assert!(matches!(
        result,
        Err(ExternalWorkError::Authority(HandoffError::Fenced))
    ));
    assert_eq!(
        fixture
            .service
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|request| request.method == Method::Get)
            .count(),
        1,
        "the real admitted discovery GET must be observed"
    );
    assert_eq!(
        fixture.service.posts(),
        0,
        "a ready discovery callback revoked the original admission before POST"
    );
    assert_eq!(fixture.service.effects(), 0);
    assert_eq!(
        fixture.inbox.dispatch_status(&operation().id).await.unwrap(),
        DispatchState::Attempted
    );
    assert_eq!(
        fixture.inbox.dispatch(&successor, &operation().id, &driver).await,
        Err(ExternalWorkError::NeedsReconciliation)
    );
    assert_eq!(fixture.service.posts(), 0);
    assert_eq!(
        fixture
            .inbox
            .reconcile(&successor, &operation().id, &driver)
            .await
            .unwrap(),
        DispatchState::ReconciledAbsent
    );
    assert_eq!(
        fixture.service.posts(),
        0,
        "a controlled absence query cannot itself retry"
    );
    assert!(matches!(
        fixture
            .inbox
            .dispatch(&successor, &operation().id, &driver)
            .await
            .unwrap(),
        DispatchState::Accepted(_)
    ));
    fixture.assert_post(WIRE);
    assert_eq!(fixture.service.effects(), 1);
}

#[test]
fn takeover_in_ready_discovery_headers_prevents_the_same_outer_poll_from_posting() {
    block_on(takeover_during_discovery_refuses_post(TakeoverAt::DiscoveryHead));
}

#[test]
fn takeover_in_a_ready_discovery_chunk_prevents_the_same_outer_poll_from_posting() {
    block_on(takeover_during_discovery_refuses_post(TakeoverAt::DiscoveryChunk));
}

#[test]
fn takeover_after_the_post_effect_retains_uncertainty_until_controlled_successor_lookup() {
    block_on(async {
        let fixture = Fixture::seeded().await;
        let http = TakeoverHttp::new(&fixture, TakeoverAt::PostHead);
        let driver = http.driver();
        let result = fixture.dispatch(&driver).await;
        let successor = http.successor();
        assert!(matches!(
            result,
            Err(ExternalWorkError::Authority(HandoffError::Fenced))
        ));
        fixture.assert_post(WIRE);
        assert_eq!(
            fixture.service.effects(),
            1,
            "the POST was admitted and sent before takeover"
        );
        assert_eq!(
            fixture.inbox.dispatch_status(&operation().id).await.unwrap(),
            DispatchState::Attempted
        );
        assert_eq!(
            fixture.inbox.dispatch(&successor, &operation().id, &driver).await,
            Err(ExternalWorkError::NeedsReconciliation)
        );
        assert_eq!(fixture.service.posts(), 1);
        assert!(matches!(
            fixture
                .inbox
                .reconcile(&successor, &operation().id, &driver)
                .await
                .unwrap(),
            DispatchState::Accepted(_)
        ));
        assert_eq!(
            fixture.service.posts(),
            1,
            "successor reconciliation cannot repeat the original effect"
        );
        assert_eq!(fixture.service.effects(), 1);
    });
}
