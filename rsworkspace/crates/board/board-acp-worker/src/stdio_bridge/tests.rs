use std::io::{Cursor, Read, Write};
use std::net::{Shutdown, TcpListener};

use super::*;

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn the_bridge_is_recognised_by_its_first_argument() {
    assert!(is_bridge_invocation(&args(&[
        "board-acp-worker",
        STDIO_BRIDGE_FLAG,
        "127.0.0.1:1"
    ])));
    assert!(!is_bridge_invocation(&args(&["board-acp-worker", "--board", "b"])));
    assert!(!is_bridge_invocation(&args(&["board-acp-worker"])));
}

#[test]
fn a_bridge_without_an_endpoint_is_a_usage_error() {
    assert_eq!(run_bridge(&args(&["board-acp-worker", STDIO_BRIDGE_FLAG])), 2);
}

#[test]
fn input_reaches_the_agent_and_its_replies_after_input_ends_still_arrive() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let agent = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut received = String::new();
        stream.read_to_string(&mut received).unwrap();
        // The input has ended; the agent still answers before it closes.
        stream.write_all(format!("got {received}").as_bytes()).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        received
    });
    let stream = TcpStream::connect(address).unwrap();
    let mut output = Vec::new();
    bridge(stream, Cursor::new(b"{\"id\":1}\n".to_vec()), &mut output).unwrap();
    assert_eq!(agent.join().unwrap(), "{\"id\":1}\n");
    assert_eq!(String::from_utf8(output).unwrap(), "got {\"id\":1}\n");
}
