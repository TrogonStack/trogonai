//! Unit tests for the `surface::lsp_dispatch` module.

use std::cell::RefCell;
use std::rc::Rc;

use super::*;

#[test]
fn each_verb_reaches_the_trust_seam_with_the_name_and_unknown_ones_print_usage() {
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let mut cfg = fixture.config(&resolver);
    let asked = Rc::new(RefCell::new(Vec::new()));
    let recorded = Rc::clone(&asked);
    cfg.language_server_trust = Rc::new(move |_, request| {
        recorded.borrow_mut().push(request);
        Ok("done\n".to_owned())
    });
    let printed = Rc::new(RefCell::new(Vec::new()));
    let deps = super::super::mcp_dispatch::tests::recording_deps(Rc::clone(&printed));
    let run = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        run_top_level_lsp(&args, &cfg, &deps)
    };

    assert_eq!(run(&["list"]), RunResult::HandledSuccess);
    assert_eq!(run(&["approve", "rust"]), RunResult::HandledSuccess);
    assert_eq!(run(&["reject", "rust"]), RunResult::HandledSuccess);
    assert_eq!(run(&["forget", "rust"]), RunResult::HandledSuccess);
    assert_eq!(run(&["approve"]), RunResult::HandledFailure);
    assert_eq!(run(&["trust", "rust"]), RunResult::HandledFailure);
    let printed = printed.borrow().concat();
    assert_eq!(
        printed.matches("usage: trogonai-agent lsp <command> ...").count(),
        2,
        "{printed}"
    );
    assert_eq!(
        *asked.borrow(),
        vec![
            LanguageServerTrustRequest::List,
            LanguageServerTrustRequest::Approve("rust".to_owned()),
            LanguageServerTrustRequest::Reject("rust".to_owned()),
            LanguageServerTrustRequest::Forget("rust".to_owned()),
        ]
    );
}
