use super::*;
use std::collections::VecDeque;
use std::future::Future;
use std::marker::PhantomPinned;

enum Step {
    Data(Bytes),
    Trailers(http::HeaderMap),
    Error,
    Pending,
}

#[derive(Default)]
struct Probe {
    polls: AtomicUsize,
    dropped: AtomicBool,
    dropped_unfenced: AtomicBool,
}

struct ScriptedBody {
    steps: Mutex<VecDeque<Step>>,
    probe: Arc<Probe>,
    fence_state: Arc<Counters>,
    hint: u64,
    _pinned: PhantomPinned,
}

impl Body for ScriptedBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.as_ref().get_ref();
        this.probe.polls.fetch_add(1, Ordering::SeqCst);
        let mut steps = this.steps.lock().unwrap();
        match steps.pop_front() {
            Some(Step::Data(data)) => Poll::Ready(Some(Ok(Frame::data(data)))),
            Some(Step::Trailers(headers)) => Poll::Ready(Some(Ok(Frame::trailers(headers)))),
            Some(Step::Error) => Poll::Ready(Some(Err(io::Error::other("controlled body error")))),
            Some(Step::Pending) => {
                steps.push_front(Step::Pending);
                Poll::Pending
            }
            None => Poll::Ready(None),
        }
    }

    fn size_hint(&self) -> SizeHint {
        let mut hint = SizeHint::new();
        hint.set_exact(self.hint);
        hint
    }

    fn is_end_stream(&self) -> bool {
        false
    }
}

impl Drop for ScriptedBody {
    fn drop(&mut self) {
        if !self.fence_state.fenced.load(Ordering::SeqCst) {
            self.probe.dropped_unfenced.store(true, Ordering::SeqCst);
        }
        self.probe.dropped.store(true, Ordering::SeqCst);
    }
}

fn scripted(steps: Vec<Step>, hint: u64) -> (ScriptedBody, Arc<Probe>, Arc<Counters>, Arc<dyn ReadFence>) {
    let probe = Arc::new(Probe::default());
    let counters = Arc::new(Counters::default());
    let fence: Arc<dyn ReadFence> = Arc::new(ReadControl(Arc::new(AtomicBool::new(false)), counters.clone()));
    (
        ScriptedBody {
            steps: Mutex::new(steps.into()),
            probe: probe.clone(),
            fence_state: counters.clone(),
            hint,
            _pinned: PhantomPinned,
        },
        probe,
        counters,
        fence,
    )
}

fn request<B>(body: B, verifier: &Verifier, method: &str, media: &[&str]) -> Request<B> {
    let mut request = Request::builder()
        .method(method)
        .uri("/rap/callback")
        .header("authorization", verifier.credential.expose_text());
    for value in media {
        request = request.header("content-type", *value);
    }
    request.body(body).unwrap()
}

fn assert_fenced_drop(probe: &Probe, counters: &Counters) {
    assert!(counters.fenced.load(Ordering::SeqCst));
    assert!(probe.dropped.load(Ordering::SeqCst));
    assert!(!probe.dropped_unfenced.load(Ordering::SeqCst));
}

#[test]
fn synchronous_authentication_and_unpolled_cancellation_preserve_body_ownership() {
    let store = Arc::new(NoAccessStore::default());
    let verifier = verifier();
    let (body, probe, counters, fence) = scripted(vec![Step::Pending], u64::MAX);
    let pending = {
        let adapter = CallbackHttp::new(host(store.clone(), verifier.clone()));
        adapter.handle(request(body, &verifier, "POST", &["application/json"]), fence)
    };
    assert_eq!(
        verifier.calls.load(Ordering::SeqCst),
        1,
        "authentication must happen before the returned future is ever polled"
    );
    assert_eq!(probe.polls.load(Ordering::SeqCst), 0);
    assert_eq!(store.0.load(Ordering::SeqCst), 0);
    drop(pending);
    assert_fenced_drop(&probe, &counters);
    assert_eq!(probe.polls.load(Ordering::SeqCst), 0);
}

#[test]
fn authenticated_method_and_media_refusals_precede_body_collection() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        for (method, media, status) in [
            ("PUT", vec!["application/json"], StatusCode::METHOD_NOT_ALLOWED),
            ("PATCH", vec!["application/json"], StatusCode::METHOD_NOT_ALLOWED),
            ("POST", vec!["text/plain"], StatusCode::UNSUPPORTED_MEDIA_TYPE),
            ("POST", Vec::new(), StatusCode::UNSUPPORTED_MEDIA_TYPE),
            (
                "POST",
                vec!["application/json", "application/json"],
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
        ] {
            let store = Arc::new(NoAccessStore::default());
            let verifier = verifier();
            let (body, probe, counters, fence) = scripted(vec![Step::Error, Step::Pending], 0);
            let adapter = CallbackHttp::new(host(store.clone(), verifier.clone()));
            let pending = adapter.handle(request(body, &verifier, method, &media), fence);
            assert!(
                verifier.calls.load(Ordering::SeqCst) >= 1,
                "authenticate before metadata refusal"
            );
            let response = pending.await.expect("finite adapter result");
            assert_fenced_drop(&probe, &counters);
            assert_eq!(store.0.load(Ordering::SeqCst), 0);
            assert_eq!(
                probe.polls.load(Ordering::SeqCst),
                0,
                "authenticated method/media refusal must not start body collection"
            );
            assert_eq!(response.status(), status);
        }
    });
}

struct Revoker {
    credential: SecretBytes,
    allowed: AtomicBool,
    calls: AtomicUsize,
}

impl CallbackVerifier for Revoker {
    fn verify(&self, p: &ProducerId, authorization: Option<&SecretBytes>) -> Result<(), AuthenticationRejectedError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if p == &producer() && self.allowed.load(Ordering::SeqCst) && authorization == Some(&self.credential) {
            Ok(())
        } else {
            Err(AuthenticationRejectedError)
        }
    }
}

#[test]
fn revocation_after_service_call_is_rechecked_before_storage() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        let store = Arc::new(NoAccessStore::default());
        let verifier = Arc::new(Revoker {
            credential: fresh_credential(),
            allowed: AtomicBool::new(true),
            calls: AtomicUsize::new(0),
        });
        let host = Arc::new(RapHost::new(
            ProducerBinding::new(
                store.clone(),
                producer(),
                journal_id(),
                ReadOnlyTool::admitted(operation().call.name),
                verifier.clone(),
            ),
            operation(),
        ));
        let (body, probe, counters, fence) = scripted(vec![Step::Data(Bytes::from(exact_body()))], u64::MAX);
        let request = Request::builder()
            .method("POST")
            .header("content-type", "application/json")
            .header("authorization", verifier.credential.expose_text())
            .body(body)
            .unwrap();
        let adapter = CallbackHttp::new(host);
        let pending = adapter.handle(request, fence);
        assert_eq!(verifier.calls.load(Ordering::SeqCst), 1);
        verifier.allowed.store(false, Ordering::SeqCst);
        assert_eq!(pending.await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(verifier.calls.load(Ordering::SeqCst), 2);
        assert_eq!(store.0.load(Ordering::SeqCst), 0);
        assert_fenced_drop(&probe, &counters);
    });
}

#[test]
fn counted_frames_override_size_hint_without_cleanup_drain() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        let store = Arc::new(NoAccessStore::default());
        let verifier = verifier();
        let (body, probe, counters, fence) = scripted(
            vec![
                Step::Data(Bytes::from(vec![b' '; MAX_CALLBACK_BODY_BYTES + 1])),
                Step::Pending,
            ],
            0,
        );
        let adapter = CallbackHttp::new(host(store.clone(), verifier.clone()));
        let response = adapter
            .handle(request(body, &verifier, "POST", &["application/json"]), fence)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(probe.polls.load(Ordering::SeqCst), 1);
        assert_eq!(verifier.calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.0.load(Ordering::SeqCst), 0);
        assert_fenced_drop(&probe, &counters);
    });
}

#[test]
fn body_error_and_mid_body_cancellation_fence_before_body_drop() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        let store = Arc::new(NoAccessStore::default());
        let verifier = verifier();
        let (body, probe, counters, fence) = scripted(vec![Step::Error, Step::Pending], u64::MAX);
        let adapter = CallbackHttp::new(host(store.clone(), verifier.clone()));
        assert_eq!(
            adapter
                .handle(request(body, &verifier, "POST", &["application/json"]), fence)
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(probe.polls.load(Ordering::SeqCst), 1);
        assert_eq!(store.0.load(Ordering::SeqCst), 0);
        assert_fenced_drop(&probe, &counters);

        let (body, probe, counters, fence) =
            scripted(vec![Step::Data(Bytes::from_static(b"{")), Step::Pending], u64::MAX);
        let mut pending = Box::pin(adapter.handle(request(body, &verifier, "POST", &["application/json"]), fence));
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        assert!(matches!(pending.as_mut().poll(&mut cx), Poll::Pending));
        assert_eq!(probe.polls.load(Ordering::SeqCst), 2);
        assert_eq!(store.0.load(Ordering::SeqCst), 0);
        drop(pending);
        assert_fenced_drop(&probe, &counters);
    });
}

#[test]
fn trailers_cannot_replace_head_authentication_or_callback_bytes() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        let store = seeded().await;
        let verifier = verifier();
        let mut trailers = http::HeaderMap::new();
        trailers.insert(
            "authorization",
            http::HeaderValue::from_static("untrusted-trailer-value"),
        );
        let (body, probe, counters, fence) = scripted(
            vec![Step::Data(Bytes::from(exact_body())), Step::Trailers(trailers)],
            u64::MAX,
        );
        let adapter = CallbackHttp::new(host(store.clone(), verifier.clone()));
        assert_eq!(
            adapter
                .handle(request(body, &verifier, "POST", &["application/json"]), fence)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(verifier.calls.load(Ordering::SeqCst), 2);
        assert_fenced_drop(&probe, &counters);
        let pending = ExternalInbox::new(store, journal_id(), producer())
            .pending()
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].result.output, "sample is ready");
    });
}

#[test]
fn real_tls_wrong_credentials_refuse_before_withheld_body_or_storage() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        let store = Arc::new(NoAccessStore::default());
        let admitted = verifier();
        let presented = verifier();
        let result = exchange(
            host(store.clone(), admitted.clone()),
            presented,
            BodyCase::Withheld,
            true,
        )
        .await;
        assert_eq!(result.public_result, Ok(StatusCode::UNAUTHORIZED));
        assert_eq!(result.wire_status.unwrap(), 401);
        assert_eq!(admitted.calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.0.load(Ordering::SeqCst), 0);
        assert_eq!(result.counters.body_polls.load(Ordering::SeqCst), 0);
        assert!(result.counters.fenced.load(Ordering::SeqCst));
        assert_eq!(
            result.counters.socket_read_polls.load(Ordering::SeqCst),
            result.counters.reads_at_close.load(Ordering::SeqCst)
        );
    });
}

#[test]
fn real_tls_duplicate_authorization_never_selects_or_concatenates_credentials() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        let store = Arc::new(NoAccessStore::default());
        let admitted = verifier();
        let mut bytes = admitted.credential.expose().to_vec();
        bytes.extend_from_slice(b"\r\nAuthorization: ");
        bytes.extend_from_slice(admitted.credential.expose());
        let presented = Arc::new(Verifier {
            producer: producer(),
            credential: SecretBytes::new(bytes),
            calls: AtomicUsize::new(0),
        });
        let result = exchange(
            host(store.clone(), admitted.clone()),
            presented,
            BodyCase::Withheld,
            true,
        )
        .await;
        assert_eq!(result.public_result, Ok(StatusCode::UNAUTHORIZED));
        assert_eq!(result.wire_status.unwrap(), 401);
        assert_eq!(admitted.calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.0.load(Ordering::SeqCst), 0);
        assert_eq!(result.counters.body_polls.load(Ordering::SeqCst), 0);
        assert!(result.counters.fenced.load(Ordering::SeqCst));
        assert_eq!(
            result.counters.socket_read_polls.load(Ordering::SeqCst),
            result.counters.reads_at_close.load(Ordering::SeqCst)
        );
    });
}

#[test]
fn bad_credentials_keep_priority_over_bad_method_and_media() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        let store = Arc::new(NoAccessStore::default());
        let admitted = verifier();
        let presented = verifier();
        let (body, probe, counters, fence) = scripted(vec![Step::Error, Step::Pending], 0);
        let adapter = CallbackHttp::new(host(store.clone(), admitted.clone()));
        let pending = adapter.handle(request(body, &presented, "PUT", &[]), fence);
        assert_eq!(admitted.calls.load(Ordering::SeqCst), 1);
        assert_eq!(probe.polls.load(Ordering::SeqCst), 0);
        assert_eq!(pending.await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(store.0.load(Ordering::SeqCst), 0);
        assert_fenced_drop(&probe, &counters);
    });
}
