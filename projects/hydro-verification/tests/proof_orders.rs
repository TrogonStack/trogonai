use std::collections::BTreeSet;
use std::sync::Mutex;

use hydro_lang::prelude::*;

struct ProofJournal;

fn interleave<'a>(
    left: Stream<char, Process<'a, ProofJournal>>,
    right: Stream<char, Process<'a, ProofJournal>>,
) -> Stream<char, Process<'a, ProofJournal>> {
    left.merge_ordered(
        right,
        nondet!(/** Either client may commit next, preserving its own command order. */),
    )
}

#[test]
#[ignore = "local proof-order launcher only"]
fn enumerate_proof_orders() {
    for key in ["CI", "GITHUB_ACTIONS"] {
        assert!(
            std::env::var_os(key).is_none_or(|value| value.is_empty()),
            "Hydro is disabled in CI"
        );
    }
    let mut flow = FlowBuilder::new();
    let project = flow.process::<ProofJournal>();
    let (left, left_commands) = project.sim_input();
    let (right, right_commands) = project.sim_input();
    let output = interleave(left_commands, right_commands).sim_output();
    let orders = Mutex::new(BTreeSet::new());
    let executions = flow.sim().exhaustive(async || {
        left.send_many(['A', 'B']);
        right.send_many(['C', 'D']);
        let result: Vec<char> = output.collect().await;
        assert!(
            orders
                .lock()
                .unwrap()
                .insert(result.into_iter().collect::<String>())
        );
    });
    let orders = orders.into_inner().unwrap();
    assert_eq!(executions, 6);
    assert_eq!(
        orders.iter().map(String::as_str).collect::<Vec<_>>(),
        ["ABCD", "ACBD", "ACDB", "CABD", "CADB", "CDAB"]
    );
    for order in orders {
        println!("proof-order {order}");
    }
}
