use super::*;

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_workspace::WorkspaceRoot;

use crate::mutation::FileTargetPreparer;

fn tool(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

fn write(path: &str) -> MutationInput {
    MutationInput::Write {
        path: path.to_owned(),
        content: String::new(),
    }
}

fn edit(path: &str) -> MutationInput {
    MutationInput::Edit {
        path: path.to_owned(),
        old_string: String::new(),
        new_string: String::new(),
    }
}

fn proof(files: MemoryFileSystem, root: &str, input: &MutationInput) -> PolicyEvaluatedFileTargets {
    let prepared = block_on(
        FileTargetPreparer::new(Arc::new(files)).prepare(&WorkspaceRoot::new(root).expect("an absolute root"), input),
    )
    .expect("the target resolves");
    crate::authorize_prepared(prepared)
}

fn offered(offer: &FileGrantOffer) -> Vec<(String, String)> {
    offer
        .grants()
        .iter()
        .map(|grant| (grant.permission.as_str().to_owned(), grant.pattern.as_str().to_owned()))
        .collect()
}

#[test]
fn a_mutation_inside_the_workspace_is_offered_as_the_whole_workspace_once() {
    let files = MemoryFileSystem::new().with_directory("/ws/src");
    let targets = proof(files, "/ws", &write("src/main.rs"));
    let offer = structured_file_grant_offer(Some(Path::new("/ws")), &tool("write_file"), &targets)
        .expect("the workspace covers every target");

    assert_eq!(offer.scope(), &FileApprovalScope::WorkspaceFiles);
    assert_eq!(offer.grants().len(), PATH_ALWAYS_PERMISSIONS.len());
    assert!(offer.grants().iter().all(|grant| grant.pattern.as_str() == "/ws/**"));
}

#[test]
fn a_mutation_outside_it_is_offered_as_the_one_directory_holding_it() {
    let files = MemoryFileSystem::new()
        .with_directory("/ws")
        .with_file("/ext/project/file.txt", "outside");
    let targets = proof(files, "/ws", &edit("/ext/project/file.txt"));
    let offer = structured_file_grant_offer(Some(Path::new("/ws")), &tool("edit_file"), &targets)
        .expect("one directory holds every target");

    assert_eq!(
        offer.scope(),
        &FileApprovalScope::ExternalTree("/ext/project".to_owned())
    );
    assert_eq!(offered(&offer), vec![("edit".to_owned(), "/ext/project/**".to_owned())]);
}

#[test]
fn directories_that_would_be_created_collapse_into_the_shallowest_of_them() {
    let files = MemoryFileSystem::new().with_directory("/ws").with_directory("/ext");
    let targets = proof(files, "/ws", &write("/ext/new/deep/file.txt"));
    let offer = structured_file_grant_offer(Some(Path::new("/ws")), &tool("write_file"), &targets)
        .expect("the outermost new directory covers the rest");

    assert_eq!(offered(&offer), vec![("edit".to_owned(), "/ext/**".to_owned())]);
    assert_eq!(offer.scope(), &FileApprovalScope::ExternalTree("/ext".to_owned()));
}

#[test]
fn an_offer_is_refused_rather_than_described_by_a_scope_it_reaches_past() {
    let files = MemoryFileSystem::new().with_directory("/ws/src");
    let targets = proof(files, "/ws", &write("src/main.rs"));
    let error = structured_file_grant_offer(Some(Path::new("/elsewhere")), &tool("write_file"), &targets)
        .expect_err("the grants do not name /elsewhere");

    assert_eq!(error, FileGrantOfferError::GrantsReachPastTheScope);
}

#[test]
fn a_workspace_whose_name_holds_a_wildcard_cannot_be_named_by_an_approval() {
    let files = MemoryFileSystem::new().with_directory("/ws*literal");
    let targets = proof(files, "/ws*literal", &write("write.txt"));
    let error = structured_file_grant_offer(Some(Path::new("/ws*literal")), &tool("write_file"), &targets)
        .expect_err("the root reads as a glob");

    assert_eq!(error, FileGrantOfferError::ScopeIsNotOneDirectory);
}

#[test]
fn an_external_directory_whose_name_holds_a_wildcard_cannot_be_named_either() {
    let files = MemoryFileSystem::new()
        .with_directory("/ws")
        .with_file("/ext?literal/edit.txt", "outside");
    let targets = proof(files, "/ws", &edit("/ext?literal/edit.txt"));
    let error = structured_file_grant_offer(Some(Path::new("/ws")), &tool("edit_file"), &targets)
        .expect_err("the holding directory reads as a glob");

    assert_eq!(error, FileGrantOfferError::ScopeIsNotOneDirectory);
}

#[test]
fn the_filesystem_root_is_refused_because_a_prompt_could_not_name_it() {
    let files = MemoryFileSystem::new()
        .with_directory("/ws")
        .with_file("/file.txt", "outside");
    let targets = proof(files, "/ws", &edit("/file.txt"));
    let error = structured_file_grant_offer(Some(Path::new("/ws")), &tool("edit_file"), &targets)
        .expect_err("the root has no basename");

    assert_eq!(error, FileGrantOfferError::ScopeHasNoName);
}

#[test]
fn a_call_that_is_not_a_mutation_has_no_proof_to_be_offered_against() {
    let files = MemoryFileSystem::new().with_directory("/ws/src");
    let targets = proof(files, "/ws", &write("src/main.rs"));
    let error = structured_file_grant_offer(Some(Path::new("/ws")), &tool("read_file"), &targets)
        .expect_err("only a mutation carries this proof");

    assert_eq!(error, FileGrantOfferError::NotAMutationTool);
}

#[test]
fn a_session_with_no_root_offers_the_directory_rather_than_everything() {
    let files = MemoryFileSystem::new().with_directory("/ws/src");
    let targets = proof(files, "/ws", &write("src/main.rs"));
    let error = structured_file_grant_offer(None, &tool("write_file"), &targets)
        .expect_err("an unrooted session cannot be described as its workspace");

    assert_eq!(error, FileGrantOfferError::GrantsReachPastTheScope);
}
