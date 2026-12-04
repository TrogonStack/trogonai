//! Byte-equality tests for the JSON document `config` prints on failure.

use std::cell::RefCell;
use std::rc::Rc;

use super::{CommandError, write_error};
use crate::surface::parse::WriteFn;

#[test]
fn a_json_error_serializes_to_the_bytes_the_json_macro_produced() {
    let written = Rc::new(RefCell::new(String::new()));
    let sink = Rc::clone(&written);
    let stdout: WriteFn = Rc::new(move |text| {
        sink.borrow_mut().push_str(text);
        Ok(())
    });
    let stderr: WriteFn = Rc::new(|_| Ok(()));

    write_error(CommandError::NoProfile, true, &stdout, &stderr);

    assert_eq!(
        written.borrow().as_str(),
        "{\"kind\":\"error\",\"error\":\"config_error\",\"message\":\"set HOME or TROGONAI_AGENT_HOME before changing profile settings\",\"exit_code\":2}\n"
    );
}
