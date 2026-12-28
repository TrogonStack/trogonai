use std::error::Error;
use std::io::{self, BufRead, Write};

use checkout_verification::{Command, Event, InvalidEnvelope, Payment, State};
use serde::de::value::{Error as TokenError, StrDeserializer};
use serde::{Deserialize, Serialize};
use trogon_decider::{
    DecisionError, EventData, EventDecode, EventEncode, EventType, Evolve, evaluate_decision,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    order: String,
    given: Vec<String>,
    when: String,
}

#[derive(Serialize)]
struct Outcome {
    event: Option<Event>,
    state: State,
}

fn round_trip(event: Event) -> Result<Event> {
    let payload = event.encode()?;
    let envelope = EventData::new(event.event_type()?, &payload);
    let decoded = Event::decode(envelope)?
        .into_decoded()
        .ok_or(InvalidEnvelope)?;
    if decoded != event {
        return Err("stored event differs from the decision".into());
    }
    Ok(decoded)
}

fn evaluate(state: State, payment: Payment) -> Result<Outcome> {
    match evaluate_decision(state, &payment) {
        Ok((next, events)) => {
            let [event] = events.as_slice() else {
                return Err("expected a single payment event".into());
            };
            let event = round_trip(*event)?;
            if state.evolve(&event)? != next {
                return Err("replay differs from the decision".into());
            }
            Ok(Outcome {
                event: Some(event),
                state: next,
            })
        }
        Err(DecisionError::Decide(_)) => Ok(Outcome { event: None, state }),
        Err(DecisionError::Evolve(error)) => Err(error.into()),
    }
}

fn scenario(line: &str) -> Result<Outcome> {
    let Scenario { order, given, when } = serde_json::from_str(line)?;
    if !line.trim_start().starts_with('{')
        || order.is_empty()
        || order.len() > 128
        || !order
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err("expected a scenario object with an order token".into());
    }
    let mut state = State::default();
    for token in given {
        let event = Event::deserialize(StrDeserializer::<TokenError>::new(&token))?;
        state = state.evolve(&round_trip(event)?)?;
    }
    evaluate(
        state,
        Payment {
            order,
            command: Command::deserialize(StrDeserializer::<TokenError>::new(&when))?,
        },
    )
}

#[derive(Serialize)]
struct Inventory {
    decide: Vec<(State, Command, Option<Event>)>,
    evolve: Vec<(State, Event, Option<State>)>,
    encode: Vec<(Event, Vec<u8>)>,
}

fn inventory() -> Result<Inventory> {
    let states = [
        State::New,
        State::Pending,
        State::Uncertain,
        State::Authorized,
        State::Declined,
        State::Captured,
    ];
    let commands = [
        Command::Request,
        Command::Authorize,
        Command::Decline,
        Command::Timeout,
        Command::Capture,
    ];
    let events = [
        Event::Requested,
        Event::Authorized,
        Event::Declined,
        Event::TimedOut,
        Event::Captured,
    ];
    let mut decide = Vec::new();
    let mut evolve = Vec::new();
    let mut encode = Vec::new();
    for state in states {
        for command in commands {
            let outcome = evaluate(
                state,
                Payment {
                    order: "inventory".to_owned(),
                    command,
                },
            )?;
            decide.push((state, command, outcome.event));
        }
        for event in events {
            evolve.push((state, event, state.evolve(&event).ok()));
        }
    }
    for event in events {
        encode.push((event, round_trip(event)?.encode()?));
    }
    Ok(Inventory {
        decide,
        evolve,
        encode,
    })
}

fn main() -> Result<()> {
    let mut output = io::stdout().lock();
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [flag] if flag == "--inventory" => {
            writeln!(output, "{}", serde_json::to_string(&inventory()?)?)?
        }
        [] => {
            let mut lines = io::stdin().lock().lines().peekable();
            if lines.peek().is_none() {
                return Err("expected at least one scenario".into());
            }
            for line in lines {
                writeln!(output, "{}", serde_json::to_string(&scenario(&line?)?)?)?;
            }
        }
        _ => return Err("usage: checkout-verification [--inventory]".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_commands_preserve_the_replayed_state() {
        let result =
            scenario(r#"{"order":"order-1","given":["Requested","TimedOut"],"when":"Capture"}"#)
                .unwrap();
        assert_eq!(result.event, None);
        assert_eq!(result.state, State::Uncertain);
    }

    #[test]
    fn reject_each_illegal_extension_of_every_legal_history() {
        use Event::{Authorized, Captured, Declined, Requested, TimedOut};
        let histories: &[&[Event]] = &[
            &[],
            &[Requested],
            &[Requested, TimedOut],
            &[Requested, Declined],
            &[Requested, TimedOut, Declined],
            &[Requested, Authorized],
            &[Requested, TimedOut, Authorized],
            &[Requested, Authorized, Captured],
            &[Requested, TimedOut, Authorized, Captured],
        ];
        for history in histories {
            for event in [Requested, TimedOut, Declined, Authorized, Captured] {
                let mut given = history.to_vec();
                given.push(event);
                let case = serde_json::json!({"order":"order-1","given":given,"when":"Request"});
                let result = scenario(&case.to_string());
                if histories.contains(&given.as_slice()) {
                    assert!(result.is_ok(), "{case}");
                } else {
                    assert!(
                        matches!(result, Err(e) if e.is::<checkout_verification::InvalidHistory>()),
                        "{case}"
                    );
                }
            }
        }
    }

    #[test]
    fn invalid_input_cannot_be_reported_as_a_refusal() {
        for line in [
            r#"{"order":"order-1","given":["Authorized"],"when":"Capture"}"#,
            r#"{"order":"order-1","given":["Requested","Requested"],"when":"Capture"}"#,
            r#"{"order":"order-1","given":["Requested"],"when":"Capture","amount":90}"#,
            r#"{"order":"order-1","given":[{"Requested":null}],"when":"Authorize"}"#,
            r#"{"order":"order-1","given":[],"when":{"Request":null}}"#,
            r#"{"order":"order-1","given":[],"when":"Request","when":"Authorize"}"#,
            r#"{"order":"order-1","given":[],"when":"Unrecognized"}"#,
            r#"{"order":"order.>","given":[],"when":"Request"}"#,
            r#"{"order":"","given":[],"when":"Request"}"#,
            r#"["order-1",[],"Request"]"#,
        ] {
            assert!(scenario(line).is_err(), "{line}");
        }
    }
}
