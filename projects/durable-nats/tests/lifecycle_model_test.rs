#[path = "simulation/engine.rs"]
#[expect(
    dead_code,
    reason = "the shared driver also supplies broker-only helpers"
)]
mod engine;
pub mod lifecycle_model;
#[path = "simulation/storage.rs"]
#[expect(dead_code, reason = "only the simulator injects storage faults")]
mod storage;

use engine::{Engine, Published, SimEngine, ORIGIN};
use lifecycle_model::model::{retained, Effect, Operation::*, Origin, Phase, State};
use lifecycle_model::{check, Event};
use serde_json::{from_value, json, Value};

fn request(kind: &str, data: Value) -> Value {
    json!({"kind":kind,"head":{"workflow:origin":ORIGIN,"corrId":"c","version":"2026-04-01"},"data":data})
}

fn response(kind: &str, status: u16, data: Value) -> Value {
    json!({"kind":kind,"head":{"corrId":"c","status":status},"data":data})
}

fn promise(id: &str, timeout: i64) -> lifecycle_model::model::Create {
    from_value(json!({"id":id,"timeoutAt":timeout,"tags":{"workflow:external":"true"}})).unwrap()
}

fn root() -> lifecycle_model::model::Create {
    let mut root = promise("root", 100);
    root.tags
        .insert("workflow:target".into(), "nats://workers".into());
    root
}

fn worker(pid: &str) -> lifecycle_model::model::Worker {
    from_value(json!({"pid":pid,"ttl":10})).unwrap()
}

fn fence(version: i32) -> lifecycle_model::model::Fence {
    from_value(json!({"id":"root","version":version})).unwrap()
}

fn outcome(id: &str) -> lifecycle_model::model::Settlement {
    from_value(json!({"id":id,"state":"resolved","value":{"data":"winner"}})).unwrap()
}

fn acquired() -> Origin {
    let mut origin = Origin::default();
    let reply = origin.step(&Start(root(), worker("A")), 10).unwrap();
    assert_eq!(reply.task.unwrap().version, 1);
    assert_eq!(origin.alarm("root"), Some(20));
    origin
}

#[test]
fn every_retained_settlement_field_and_legacy_absence_are_immutable() {
    let mut m = Origin::default();
    m.step(&Create(promise("old", 20)), 1);
    m.step(&Settle(outcome("old")), 2);
    let mut legacy = m.promises["old"].clone();
    legacy.id = "legacy".into();
    legacy.settlement_seq = None;
    m.promises.insert(legacy.id.clone(), legacy);
    let before = m.promises.clone();
    m.step(&Create(promise("old", 4)), 3);
    m.step(&Settle(outcome("legacy")), 4);
    m.step(&Create(promise("new", 5)), 6);
    retained(&before, &m.promises).unwrap();
    assert_eq!(m.promises["new"].settlement_seq, Some(2));
    for id in ["old", "legacy"] {
        for field in ["state", "value", "headers", "time", "sequence", "absence"] {
            let mut broken = m.promises.clone();
            let p = broken.get_mut(id).unwrap();
            match field {
                "state" => p.state = State::Pending,
                "value" => p.value.data = None,
                "headers" => {
                    p.value.headers = Some(Default::default());
                }
                "time" => p.settled_at = Some(9),
                "sequence" => p.settlement_seq = Some(42),
                _ => {
                    broken.remove(id);
                }
            }
            assert!(retained(&before, &broken).is_err(), "{id} {field}");
        }
    }
}

#[test]
fn expiry_precedes_dispatch_and_orders_ties_only_inside_each_origin() {
    let mut m = Origin::default();
    for (id, deadline) in [("z", 12), ("b", 15), ("a", 15)] {
        let mut input = promise(id, deadline);
        if id == "b" {
            input.tags.insert("workflow:timer".into(), "true".into());
        }
        m.step(&Create(input), 1);
    }
    for deadline in [11, 12] {
        m.step(
            &PromiseWake {
                id: "z".into(),
                deadline,
            },
            11,
        );
        assert_eq!(m.promises["z"].state, State::Pending);
        assert_eq!(m.rearmed, deadline == 12);
    }
    let reply = m.step(&Settle(outcome("a")), 15).unwrap();
    assert_eq!(reply.promise.unwrap().state, State::RejectedTimedout);
    for (id, seq) in [("z", 1), ("a", 2), ("b", 3)] {
        let p = &m.promises[id];
        assert_eq!(p.settlement_seq, Some(seq));
        assert_eq!(p.settled_at, Some(p.timeout_at));
    }
    assert_eq!(m.promises["b"].state, State::Resolved);
    let mut other = Origin::default();
    other.step(&Create(promise("b", 4)), 6);
    assert_eq!(other.promises["b"].settlement_seq, Some(1));
    assert_eq!(other.promises["b"].state, State::RejectedTimedout);
}

#[test]
fn lease_wake_requires_all_guards_and_a_current_owner_can_renew_until_revocation() {
    for pid in ["A", "B"] {
        for version in [0, 1, 2] {
            let mut m = acquired();
            m.step(
                &Heartbeat {
                    pid: pid.into(),
                    tasks: vec![fence(version)],
                },
                21,
            );
            let renewed = pid == "A" && version == 1;
            assert_eq!(m.alarm("root"), Some(if renewed { 31 } else { 20 }));
            for lease in [true, false] {
                for wake_version in [0, 1, 2] {
                    for deadline in [19, 20, 21, 31] {
                        for now in [21, 30, 31, 32] {
                            let mut next = m.clone();
                            next.step(
                                &TaskWake {
                                    fence: fence(wake_version),
                                    lease,
                                    deadline,
                                },
                                now,
                            );
                            let matching =
                                lease && wake_version == 1 && Some(deadline) == m.alarm("root");
                            assert_eq!(next.rearmed, matching && now < deadline);
                            let revoke = matching && now >= deadline;
                            let task = next.task("root").unwrap();
                            assert_eq!(
                                task.state,
                                if revoke {
                                    Phase::Pending
                                } else {
                                    Phase::Acquired
                                }
                            );
                            assert_eq!(task.pid.as_deref(), (!revoke).then_some("A"));
                            assert_eq!(task.version, 1);
                            assert_eq!(next.obligations.len(), usize::from(revoke));
                            if !revoke {
                                assert_eq!(next.alarm("root"), m.alarm("root"));
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn both_commit_orders_at_the_lease_boundary_and_fencing_after_takeover() {
    let wake = TaskWake {
        fence: fence(1),
        lease: true,
        deadline: 20,
    };
    let finish = Fulfill(fence(1), outcome("root"));
    for first in [&wake, &finish] {
        let mut m = acquired();
        let revoke_first = matches!(first, TaskWake { .. });
        let second = if revoke_first { &finish } else { &wake };
        let a = m.step(first, 20);
        let b = m.step(second, 20);
        let reply = a.or(b).unwrap();
        if !revoke_first {
            assert_eq!(reply.status, 200);
            assert_eq!(m.promises["root"].state, State::Resolved);
            assert_eq!(m.task("root").unwrap().state, Phase::Fulfilled);
            assert!(m.obligations.is_empty());
        } else {
            assert_eq!(reply.status, 409);
            assert_eq!(
                m.step(&Acquire(fence(0), worker("B")), 21).unwrap().status,
                409
            );
            let task = m
                .step(&Acquire(fence(1), worker("B")), 21)
                .unwrap()
                .task
                .unwrap();
            assert_eq!((task.version, task.attempt), (2, Some(2)));
            m.step(
                &Heartbeat {
                    pid: "A".into(),
                    tasks: vec![fence(2)],
                },
                22,
            );
            assert_eq!(m.alarm("root"), Some(31));
            for stale in [
                &finish,
                &Release(fence(1)),
                &Suspend(fence(1), vec!["x".into()]),
            ] {
                assert_eq!(m.step(stale, 23).unwrap().status, 409);
                assert_eq!(m.task("root"), Some(&task));
            }
            m.step(&wake, 32);
            assert_eq!(
                m.step(&Fulfill(fence(2), outcome("root")), 32)
                    .unwrap()
                    .status,
                200
            );
        }
    }
    let mut expired = acquired();
    assert_eq!(expired.step(&finish, 100).unwrap().status, 409);
    assert_eq!(expired.promises["root"].state, State::RejectedTimedout);
}

#[test]
fn callback_buffers_once_or_resumes_suspended_work_without_starting_an_attempt() {
    let mut base = acquired();
    base.step(&Create(promise("dep", 60)), 11);
    let cb = Callback {
        awaiter: "root".into(),
        awaited: "dep".into(),
    };
    let suspend = Suspend(fence(1), vec!["dep".into()]);
    for suspended in [false, true] {
        for already_settled in [false, true] {
            let mut m = base.clone();
            if already_settled {
                m.step(&Settle(outcome("dep")), 12);
            }
            if suspended {
                let reply = m.step(&suspend, 13).unwrap();
                assert_eq!(reply.status, if already_settled { 300 } else { 200 });
                if already_settled {
                    assert_eq!(m.alarm("root"), Some(20));
                    assert!(m.obligations.is_empty());
                    continue;
                }
            }
            m.step(&cb, 14);
            m.step(&cb, 14);
            if !already_settled {
                assert!(m.task("root").unwrap().resumes.is_empty());
                m.step(&Settle(outcome("dep")), 15);
            }
            assert_eq!(m.task("root").unwrap().resumes, ["dep"]);
            if suspended {
                let execute = Effect::Execute {
                    address: "nats://workers".into(),
                    id: "root".into(),
                    version: 1,
                };
                assert_eq!(m.obligations.as_slice(), std::slice::from_ref(&execute));
                assert!(m.observe(&execute));
                assert!(m.observe(&execute));
                let task = m
                    .step(&Acquire(fence(1), worker("B")), 16)
                    .unwrap()
                    .task
                    .unwrap();
                assert_eq!((task.attempt, task.version), (Some(1), 2));
                assert!(task.resumes.is_empty());
            } else {
                assert_eq!(m.task("root").unwrap().state, Phase::Acquired);
                assert!(m.obligations.is_empty());
            }
        }
    }
}

fn pending() -> Value {
    json!({"id":"p","state":"pending","value":{},"param":{},"tags":{"workflow:external":"true"},"timeoutAt":100,"createdAt":1})
}

fn terminal() -> Value {
    let mut p = pending();
    p["state"] = json!("resolved");
    p["value"] = json!({"data":"winner"});
    p["settledAt"] = json!(5);
    p["settlementSeq"] = json!(1);
    p
}

fn created() -> Event {
    let kind = "promise.create";
    Event::nats(
        1..=2,
        1,
        &request(
            kind,
            json!({"id":"p","tags":{"workflow:external":"true"},"timeoutAt":100}),
        ),
        Some(&response(kind, 200, json!({"promise":pending()}))),
    )
    .unwrap()
}

fn settled(lost: bool) -> Event {
    let kind = "promise.settle";
    Event::nats(
        4..=6,
        5,
        &request(
            kind,
            json!({"id":"p","state":"resolved","value":{"data":"winner"}}),
        ),
        (!lost).then_some(&response(kind, 200, json!({"promise":terminal()}))),
    )
    .unwrap()
}

fn read(start: u64, end: u64, mut p: Value) -> Event {
    for key in ["settlementSeq", "settledAt", "createdAt", "timeoutAt"] {
        if let Some(n) = p[key].as_u64() {
            p[key] = json!(n.to_string());
        }
    }
    Event::connect(
        start..=end,
        5,
        "PromiseService/Get",
        &json!({"origin":ORIGIN,"id":"p"}),
        Some((200, &json!({"promise":p}))),
    )
    .unwrap()
}

#[test]
fn real_time_forbids_transient_regression_but_overlap_allows_either_order() {
    for p in [pending(), terminal()] {
        check(&[created(), settled(false), read(3, 7, p.clone())], None).unwrap();
        check(&[created(), read(3, 7, p), settled(false)], None).unwrap();
    }
    let bad = [
        created(),
        settled(false),
        read(7, 8, pending()),
        read(9, 10, terminal()),
    ];
    assert!(check(&bad, None)
        .unwrap_err()
        .to_string()
        .contains("event 2"));
    let mut reversed = bad;
    reversed.reverse();
    assert!(check(&reversed, None).is_err());
}

#[test]
fn lost_replies_admit_both_outcomes_without_erasing_later_observations() {
    for p in [pending(), terminal()] {
        check(&[created(), settled(true), read(7, 8, p)], None).unwrap();
    }
    assert!(check(
        &[
            created(),
            settled(true),
            read(7, 8, terminal()),
            read(9, 10, pending())
        ],
        None
    )
    .is_err());
    let mut wrong = terminal();
    wrong["settlementSeq"] = json!(2);
    assert!(check(&[created(), settled(true), read(7, 8, wrong)], None).is_err());
}

#[test]
fn connect_write_nats_read_checks_origin_correlation_and_conflicting_retries() {
    let create = Event::connect(
        1..=2,
        1,
        "PromiseService/Create",
        &json!({"origin":ORIGIN,"id":"p","timeoutAt":"100","tags":{"workflow:external":"true"}}),
        Some((200, &json!({"status":200,"promise":pending()}))),
    )
    .unwrap();
    let get = request("promise.get", json!({"id":"p"}));
    let mut ok = response("promise.get", 200, json!({"promise":pending()}));
    let nats = Event::nats(3..=4, 3, &get, Some(&ok)).unwrap();
    let missing = Event::connect(
        5..=6,
        4,
        "PromiseService/Get",
        &json!({"origin":"another","id":"p"}),
        Some((404, &json!({"code":"not_found"}))),
    )
    .unwrap();
    let retry = Event::connect(
        8..=9,
        7,
        "PromiseService/Settle",
        &json!({"origin":ORIGIN,"id":"p","state":"rejected"}),
        Some((200, &json!({"status":200,"promise":terminal()}))),
    )
    .unwrap();
    check(&[create, nats, missing, settled(false), retry], None).unwrap();
    ok["head"]["corrId"] = json!("another");
    assert!(Event::nats(3..=4, 3, &get, Some(&ok)).is_err());
}

#[test]
fn publications_require_commit_and_recovery_cannot_abandon_a_listener() {
    let listen = || {
        Event::connect(
            3..=3,
            2,
            "PromiseService/RegisterListener",
            &json!({"origin":ORIGIN,"awaited":"p","address":"inbox"}),
            Some((200, &json!({"status":200,"promise":pending()}))),
        )
        .unwrap()
    };
    let deliver = |at, address: &str, p: Value| {
        Event::published(
            at,
            ORIGIN,
            address,
            &json!({"kind":"unblock","data":{"promise":p}}),
        )
        .unwrap()
    };
    let prefix = vec![created(), listen(), settled(false)];
    check(&prefix, None).unwrap();
    assert!(check(&prefix, Some(7..=10))
        .unwrap_err()
        .to_string()
        .contains("undelivered"));
    for at in [5, 7, 10] {
        let mut trace = prefix.clone();
        trace.push(deliver(at, "inbox", terminal()));
        trace.push(deliver(10, "inbox", terminal()));
        check(&trace, Some(7..=10)).unwrap();
    }
    for bad in [
        deliver(3, "inbox", terminal()),
        deliver(8, "elsewhere", terminal()),
        deliver(8, "inbox", pending()),
        deliver(11, "inbox", terminal()),
    ] {
        let mut trace = prefix.clone();
        trace.push(bad);
        assert!(check(&trace, Some(7..=10)).is_err());
    }
    let late = deliver(9, "inbox", terminal());
    check(&[created(), listen(), settled(true), late], Some(7..=10)).unwrap();
}

async fn record(engine: &mut SimEngine, history: &mut Vec<Event>, req: &Value) -> Value {
    let now = engine.now();
    let snapshot =
        |e: &SimEngine| from_value(serde_json::to_value(e.state().promises).unwrap()).unwrap();
    let before = snapshot(engine);
    let reply = engine
        .call(&from_value(req.clone()).unwrap())
        .await
        .unwrap();
    retained(&before, &snapshot(engine)).unwrap();
    let at = history.len() as u64;
    history.push(Event::nats(at..=at, now, req, reply.status.map(|_| &reply.body)).unwrap());
    for effect in engine.drain_published() {
        if let Published::Message(msg) = effect {
            let body = serde_json::from_str(msg.message.get()).unwrap();
            history
                .push(Event::published(history.len() as u64, ORIGIN, &msg.address, &body).unwrap());
        }
    }
    reply.body
}

#[tokio::test]
async fn wire_examples_match_the_pipeline_and_the_independent_history() {
    let fixture: Value =
        serde_json::from_str(include_str!("../conformance/wire_scenario.json")).unwrap();
    let mut engine = SimEngine::with_start(fixture["nowBase"].as_i64().unwrap());
    let mut history = vec![];
    for step in fixture["steps"].as_array().unwrap() {
        if !matches!(step["step"].as_u64().unwrap(), 1..=15 | 19 | 20 | 22) {
            continue;
        }
        let mut req = step["request"].clone();
        req["head"]["workflow:origin"] = json!(ORIGIN);
        if req["data"]["action"]["head"]
            .get("workflow:origin")
            .is_some()
        {
            req["data"]["action"]["head"]["workflow:origin"] = json!(ORIGIN);
        }
        let actual = record(&mut engine, &mut history, &req).await;
        assert_eq!(actual, step["response"], "{}", step["description"]);
    }
    engine.recover_outbox().await;
    assert!(engine.state().messages.is_empty());
    check(&history, Some(50..=60)).unwrap();
    let mut missing_resume = history;
    // Drop only the version-one resume, leaving the original dispatch intact.
    let index = missing_resume
        .iter()
        .position(|e| e.is_execute("task-main", 1))
        .unwrap();
    missing_resume.remove(index);
    assert!(check(&missing_resume, Some(50..=60))
        .unwrap_err()
        .to_string()
        .contains("undelivered"));
}

#[tokio::test]
async fn in_memory_pipeline_deadlines_heartbeat_takeover_and_duplicate_wakes() {
    let mut engine = SimEngine::with_start(10);
    let mut history = vec![];
    let create = request(
        "promise.create",
        json!({"id":"root","timeoutAt":100,
        "tags":{"workflow:target":"nats://workers","workflow:delay":"12"}}),
    );
    let retry = request(
        "task.timeout",
        json!({"id":"root","version":0,"timeoutAt":12,"type":0}),
    );
    let acquire = |v, pid: &str| {
        request(
            "task.acquire",
            json!({"id":"root","pid":pid,"ttl":10,"version":v}),
        )
    };
    let heartbeat = |pid: &str| {
        request(
            "task.heartbeat",
            json!({"pid":pid,"tasks":[{"id":"root","version":1}]}),
        )
    };
    let wake = |at| {
        request(
            "task.timeout",
            json!({"id":"root","version":1,"timeoutAt":at,"type":1}),
        )
    };
    let get = request("task.get", json!({"id":"root"}));
    let finish = |version| {
        request(
            "task.fulfill",
            json!({"id":"root","version":version,
        "action":request("promise.settle",json!({"id":"root","state":"resolved","value":{"data":"winner"}}))}),
        )
    };
    for (now, req) in [
        (10, create),
        (11, retry.clone()),
        (12, retry),
        (12, acquire(0, "A")),
        (13, heartbeat("A")),
        (14, heartbeat("B")),
        (22, wake(22)),
        (22, wake(23)),
        (22, get.clone()),
        (23, wake(23)),
        (23, finish(1)),
        (23, acquire(1, "B")),
        (24, wake(23)),
        (24, finish(1)),
        (25, get.clone()),
        (25, finish(2)),
        (26, get),
    ] {
        engine.advance_clock(now - engine.now());
        record(&mut engine, &mut history, &req).await;
    }
    check(&history, Some(40..=50)).unwrap();
}

#[tokio::test]
async fn a_corrupted_intermediate_pipeline_read_fails_despite_a_correct_final_read() {
    let mut engine = SimEngine::with_start(1);
    let mut history = vec![];
    let req = request("promise.get", json!({"id":"p"}));
    record(
        &mut engine,
        &mut history,
        &request(
            "promise.create",
            json!({"id":"p","timeoutAt":5,"tags":{"workflow:external":"true"}}),
        ),
    )
    .await;
    record(
        &mut engine,
        &mut history,
        &request(
            "promise.register_listener",
            json!({"awaited":"p","address":"_INBOX.p"}),
        ),
    )
    .await;
    record(
        &mut engine,
        &mut history,
        &request("promise.timeout", json!({"id":"p","timeoutAt":5})),
    )
    .await;
    let stale = record(&mut engine, &mut history, &req).await;
    engine.advance_clock(4);
    let winner = record(&mut engine, &mut history, &req).await;
    let middle = history.len();
    record(&mut engine, &mut history, &req).await;
    let final_read = record(&mut engine, &mut history, &req).await;
    assert_eq!(winner, final_read);
    assert_eq!(winner["data"]["promise"]["settlementSeq"], 1);
    check(&history, Some(20..=30)).unwrap();
    let at = middle as u64;
    history[middle] = Event::nats(at..=at, 5, &req, Some(&stale)).unwrap();
    assert!(check(&history, Some(20..=30))
        .unwrap_err()
        .to_string()
        .contains(&format!("event {middle}")));
}

#[tokio::test]
async fn fenced_child_writes_and_attempt_boundaries_match_the_pipeline() {
    let mut engine = SimEngine::with_start(10);
    let mut history = vec![];
    let start = request(
        "task.create",
        json!({"pid":"A","ttl":10,
        "action":request("promise.create",json!({"id":"root","timeoutAt":100,"tags":{"workflow:target":"nats://workers"}}))}),
    );
    let child = request("promise.create", json!({"id":"child","timeoutAt":50}));
    let finish = request("promise.settle", json!({"id":"child","state":"rejected"}));
    let fenced = |version, action: Value| {
        request(
            "task.fence",
            json!({"id":"root","version":version,"action":action}),
        )
    };
    let acquire = |version| {
        request(
            "task.acquire",
            json!({"id":"root","version":version,"pid":"B","ttl":10}),
        )
    };
    for req in [
        start,
        fenced(1, finish.clone()),
        fenced(1, child),
        request("task.halt", json!({"id":"root"})),
        request("task.continue", json!({"id":"root"})),
        acquire(1),
        request("task.release", json!({"id":"root","version":2})),
        acquire(2),
        fenced(1, finish.clone()),
        fenced(3, finish),
    ] {
        record(&mut engine, &mut history, &req).await;
    }
    check(&history, Some(30..=40)).unwrap();
}

#[tokio::test]
async fn matching_early_wakes_republish_the_exact_armed_deadline_only() {
    let mut engine = SimEngine::with_start(10);
    let mut history = vec![];
    record(&mut engine,&mut history,&request("task.create",json!({"pid":"A","ttl":10,
        "action":request("promise.create",json!({"id":"root","timeoutAt":100,"tags":{"workflow:target":"nats://workers"}}))}))).await;
    let mut model = acquired();
    for (kind, deadline, armed) in [
        ("promise.timeout", 99, 100),
        ("promise.timeout", 100, 100),
        ("task.timeout", 19, 20),
        ("task.timeout", 20, 20),
    ] {
        let (data, op) = if kind == "promise.timeout" {
            (
                json!({"id":"root","timeoutAt":deadline}),
                PromiseWake {
                    id: "root".into(),
                    deadline,
                },
            )
        } else {
            (
                json!({"id":"root","timeoutAt":deadline,"version":1,"type":1}),
                TaskWake {
                    fence: fence(1),
                    lease: true,
                    deadline,
                },
            )
        };
        assert!(model.step(&op, 10).is_none());
        assert_eq!(model.rearmed, deadline == armed);
        let req = request(kind, data.clone());
        assert!(engine
            .call(&from_value(req).unwrap())
            .await
            .unwrap()
            .status
            .is_none());
        let effects = engine.drain_published();
        assert_eq!(effects.len(), usize::from(model.rearmed));
        for effect in effects {
            let Published::Timeout(timer) = effect else {
                panic!("early work")
            };
            assert_eq!(timer.op, "publish");
            let body: Value = serde_json::from_str(timer.message.unwrap().get()).unwrap();
            assert_eq!(body["kind"], kind);
            assert_eq!(body["data"], data);
        }
    }
}

#[test]
fn connect_task_history_rejects_early_revocation_and_stale_success() {
    let root = json!({"id":"root","state":"pending","timeoutAt":"100","createdAt":"10",
        "value":{},"param":{},"tags":{"workflow:target":"nats://workers"}});
    let acquired =
        json!({"id":"root","state":"acquired","version":1,"pid":"A","ttl":"10","attempt":"1"});
    let start = Event::connect(1..=2,10,"TaskService/Create",
        &json!({"origin":ORIGIN,"pid":"A","ttl":"10","action":{"promiseId":"root","promiseTimeoutAt":"100",
            "promiseTags":{"workflow:target":"nats://workers"}}}),
        Some((200,&json!({"status":200,"task":acquired,"promise":root})))).unwrap();
    let wake = |at, now| {
        Event::nats(
            at..=at,
            now,
            &request(
                "task.timeout",
                json!({"id":"root","version":1,"type":1,"timeoutAt":20}),
            ),
            None,
        )
        .unwrap()
    };
    let read = |task: Value| {
        Event::connect(
            4..=4,
            19,
            "TaskService/Get",
            &json!({"origin":ORIGIN,"id":"root"}),
            Some((200, &json!({"task":task}))),
        )
        .unwrap()
    };
    let premature = read(json!({"id":"root","state":"pending","version":1,"attempt":"1"}));
    assert!(check(&[start.clone(), wake(3, 19), premature], None).is_err());
    let mut trace = vec![start, wake(3, 19), read(acquired), wake(5, 20)];
    let finish =
        |http, body: Value| {
            Event::connect(6..=7,21,"TaskService/Fulfill",
        &json!({"origin":ORIGIN,"id":"root","version":1,"action":{"promiseState":"resolved"}}),
        Some((http,&body))).unwrap()
        };
    trace.push(finish(409, json!({"code":"already_exists"})));
    check(&trace, None).unwrap();
    trace.pop();
    let mut forged = root;
    forged["state"] = json!("resolved");
    forged["settledAt"] = json!("21");
    forged["settlementSeq"] = json!("1");
    trace.push(finish(200, json!({"status":200,"promise":forged})));
    assert!(check(&trace, None).is_err());
}
