use super::*;
use tokio::io::AsyncWriteExt;

fn state(cpu: u32) -> Shared {
    state_with(vec![crate::lane::lane(&format!("slots=slots:{cpu}"))], vec![None])
}

fn state_with(lanes: Vec<Lane>, pools: Vec<Option<Pool>>) -> Shared {
    Arc::new(Mutex::new(State {
        ledger: Ledger::new(lanes, 32_000, 0).unwrap(),
        track: HashMap::new(),
        available_mb: Some(5_000),
        pressure: None,
        max_pressure: 10.0,
        pools,
        isolation: Isolation::default(),
        scope_prefix: String::new(),
        memory_high: false,
        exit_dir: None,
        grace: None,
        log: None,
    }))
}

async fn request(socket: &mut UnixStream, key: &str, mem_mb: u64) {
    protocol::send(
        socket,
        &ClientMsg::Acquire(Request {
            cpu: 1,
            mem_mb,
            key: Some(key.into()),
            cwd: std::env::current_dir().unwrap(),
            target_dir: None,
            label: key.into(),
            fit: false,
        }),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_request_fitted_into_a_pool_lane_gets_its_jobserver() {
    let lanes = ["big=slots:2,min-cpu=4", "small=pool:2"]
        .map(crate::lane::lane)
        .to_vec();
    let state = state_with(lanes, vec![None, Some(Pool::new(2).unwrap())]);
    let (mut client, server) = UnixStream::pair().unwrap();
    let req = Request {
        cpu: 8,
        mem_mb: 0,
        key: None,
        cwd: std::env::current_dir().unwrap(),
        target_dir: None,
        label: "cold build".into(),
        fit: true,
    };
    protocol::send(&mut client, &ClientMsg::Acquire(req)).await.unwrap();
    let task = tokio::spawn(handle(server, state.clone()));
    let (mut read, write) = protocol::split(client);
    let reply: ServerMsg = protocol::recv(&mut read).await.unwrap().unwrap();
    let ServerMsg::Granted { cpu, jobserver, .. } = reply else {
        panic!("{reply:?}")
    };
    assert_eq!(cpu, 2);
    let pool = lock(&state).pools[1].as_ref().map(Pool::makeflags);
    assert_eq!(
        jobserver, pool,
        "a lease charged to the pool runs without its jobserver"
    );
    drop((read, write));
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn failed_queue_reply_returns_the_work_key() {
    let state = state(1);
    let (mut holder, server) = UnixStream::pair().unwrap();
    request(&mut holder, "holder", 0).await;
    let running = tokio::spawn(handle(server, state.clone()));
    let (mut holder_read, holder_write) = protocol::split(holder);
    let reply: ServerMsg = protocol::recv(&mut holder_read).await.unwrap().unwrap();
    assert!(matches!(reply, ServerMsg::Granted { .. }));

    let (mut gone, mut server) = UnixStream::pair().unwrap();
    request(&mut gone, "canceled", 0).await;
    // Keep the request readable and deterministically fail the daemon's reply.
    server.shutdown().await.unwrap();
    let error = handle(server, state.clone()).await.unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().map(std::io::Error::kind),
        Some(std::io::ErrorKind::BrokenPipe)
    );
    assert_eq!(
        lock(&state).ledger.queued().count(),
        0,
        "abandoned request kept its key"
    );
    drop((holder_read, holder_write));
    running.await.unwrap().unwrap();
}

#[tokio::test]
async fn arrivals_share_the_same_memory_sample() {
    let state = state(4);
    let mut clients = Vec::new();
    for key in ["first", "second"] {
        let (mut client, server) = UnixStream::pair().unwrap();
        request(&mut client, key, 3000).await;
        let task = tokio::spawn(handle(server, state.clone()));
        let (mut read, write) = protocol::split(client);
        let reply: ServerMsg = protocol::recv(&mut read).await.unwrap().unwrap();
        if key == "first" {
            assert!(matches!(reply, ServerMsg::Granted { .. }));
        } else {
            assert!(
                matches!(reply, ServerMsg::Queued { .. }),
                "both arrivals spent the same 5000 MB"
            );
        }
        clients.push((read, write, task));
    }
}

#[test]
fn a_lease_holds_its_declared_memory_until_it_uses_it() {
    let state = state(4);
    let mut st = lock(&state);
    let id = running_build(&mut st, 3000);
    assert_eq!(st.remaining_mb(), Some(2000));
    // Several samples later the build has used 1 GB of its 3: 2 GB is still held.
    st.record_sample(Some(4000), None, &HashMap::from([(id, 1000)]));
    st.record_sample(Some(4000), None, &HashMap::from([(id, 1000)]));
    assert_eq!(st.remaining_mb(), Some(2000));
    // Using more than it declared holds nothing extra; the OS reading already shows it.
    st.record_sample(Some(1500), None, &HashMap::from([(id, 3500)]));
    st.record_sample(Some(1500), None, &HashMap::from([(id, 3500)]));
    assert_eq!(st.remaining_mb(), Some(1500));
}

#[test]
fn memory_a_lease_takes_between_readings_is_not_counted_free() {
    let state = state(4);
    let mut st = lock(&state);
    let id = running_build(&mut st, 3000);
    // The host has 5 GB free with the build at 1 GB, so 3 GB remain once it grows to 3.
    st.record_sample(Some(5000), None, &HashMap::from([(id, 1000)]));
    st.record_sample(Some(5000), None, &HashMap::from([(id, 1000)]));
    assert_eq!(st.remaining_mb(), Some(3000));
    // Free memory is read, then the build takes another 1 GB before its use is read:
    // the free reading still counts that GB, so the build must not be credited with it.
    st.record_sample(Some(5000), None, &HashMap::from([(id, 2000)]));
    assert_eq!(st.remaining_mb(), Some(3000));
    // Next tick both readings agree again.
    st.record_sample(Some(4000), None, &HashMap::from([(id, 2000)]));
    assert_eq!(st.remaining_mb(), Some(3000));
    // A tick that cannot read its use credits nothing: the free reading may already
    // count memory the build gave back since its last reading.
    st.record_sample(Some(4000), None, &HashMap::new());
    assert_eq!(st.remaining_mb(), Some(1000));
}

/// A granted lease declaring `mem_mb`, as the daemon tracks it.
fn running_build(st: &mut State, mem_mb: u64) -> LeaseId {
    let Admit::Queued { id, .. } = st.ledger.submit(Request {
        cpu: 1,
        mem_mb,
        key: None,
        cwd: "/w".into(),
        target_dir: None,
        label: "build".into(),
        fit: false,
    }) else {
        panic!()
    };
    st.track.insert(id, Track::default());
    st.pump();
    id
}

#[tokio::test]
async fn only_a_retained_lease_can_be_force_released() {
    let state = state(1);
    {
        let mut st = lock(&state);
        let Admit::Queued { id, .. } = st.ledger.submit(Request {
            cpu: 1,
            mem_mb: 0,
            key: None,
            cwd: "/w".into(),
            target_dir: None,
            label: "stuck".into(),
            fit: false,
        }) else {
            panic!()
        };
        st.track.insert(id, Track::default());
        st.pump();
    }
    let mut lease = Lease {
        id: 1,
        state: state.clone(),
        can_release: true,
        clean: false,
    };
    lease.retain_on_failure();
    drop(lease);
    assert_eq!(lock(&state).ledger.lane_use(0).used, 1, "retained lease kept its cpu");

    let ask = |lease| {
        let state = state.clone();
        async move {
            let (mut client, server) = UnixStream::pair().unwrap();
            protocol::send(&mut client, &ClientMsg::ForceRelease { lease })
                .await
                .unwrap();
            handle(server, state).await.unwrap();
            let (mut read, _w) = protocol::split(client);
            protocol::recv::<ServerMsg>(&mut read).await.unwrap().unwrap()
        }
    };
    assert!(matches!(ask(7).await, ServerMsg::Refused { .. }));
    assert!(matches!(ask(1).await, ServerMsg::Released));
    assert_eq!(lock(&state).ledger.lane_use(0).used, 0);
}
