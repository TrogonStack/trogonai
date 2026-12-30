#![feature(rustc_private)]

extern crate rustc_ast;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;

mod manual_thiserror_from;

use rustc_lint::LintStore;

#[cfg(not(trogonai_bazel_driver))]
dylint_linting::dylint_library!();

#[cfg(not(trogonai_bazel_driver))]
#[unsafe(no_mangle)]
pub fn register_lints(sess: &rustc_session::Session, lint_store: &mut LintStore) {
    dylint_linting::init_config(sess);
    register(lint_store);
}

pub fn register(lint_store: &mut LintStore) {
    lint_store.register_lints(&[manual_thiserror_from::MANUAL_THISERROR_FROM]);
    let early = manual_thiserror_from::ManualThiserrorFrom::default();
    let late = early.clone();
    lint_store.register_early_pass(move || Box::new(early.clone()));
    lint_store.register_late_pass(move |_| Box::new(late.clone()));
}

#[test]
fn ui() {
    dylint_testing::ui_test_examples(env!("CARGO_PKG_NAME"));
}
