#![allow(clippy::expect_used, clippy::panic)]

//! What a vision call is judged against, asked about, and authorized for.

use futures_executor::block_on;
use trogonai_harness_contracts::permission::DenialReason;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, RoleTarget, TargetRole};
use trogonai_harness_tooling::command_admission::{
    HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority, VisionPathExecutionAuthority,
    VisionPathExecutionTarget,
};
use trogonai_harness_tooling::vision_path::{canonical_vision_path_call, vision_path_execution_authority};
use trogonai_harness_tooling::{bound_to_vision_paths, vision_path_permission_label, vision_path_permission_targets};
use trogonai_harness_types::{FileIdentity, FileKind, ToolCall, ToolCallId, ToolName};

fn call(name: &str, arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments.to_owned(),
    )
}

fn images(paths: &[&str]) -> CallTargets {
    let mut named = paths
        .iter()
        .map(|path| RoleTarget::new(TargetRole::Image, CallTarget::new(*path)));
    let primary = named.next().expect("at least one image");
    CallTargets::of(primary, named.collect())
}

fn seen_at(path: &str, inode: u64) -> VisionPathExecutionTarget {
    VisionPathExecutionTarget {
        canonical_path: path.to_owned(),
        identity: FileIdentity {
            birth: trogonai_harness_types::FileBirth::Unreported,
            device: 1,
            inode,
            kind: FileKind::File,
        },
    }
}

fn authority(paths: &[&str]) -> VisionPathExecutionAuthority {
    VisionPathExecutionAuthority {
        targets: paths
            .iter()
            .enumerate()
            .map(|(index, path)| seen_at(path, index as u64 + 1))
            .collect(),
    }
}

#[test]
fn every_image_is_judged_in_the_order_it_was_asked_for() {
    let targets =
        vision_path_permission_targets(&authority(&["/work/first.png", "/work/second.png", "/work/third.png"]))
            .expect("a vision call names at least one file");

    assert_eq!(targets.count(), 3);
    let named: Vec<&str> = targets.iter().map(|target| target.target.as_str()).collect();
    assert_eq!(named, ["/work/first.png", "/work/second.png", "/work/third.png"]);
}

#[test]
fn an_image_is_judged_as_an_image() {
    let targets = vision_path_permission_targets(&authority(&["/work/only.png"])).expect("one file");

    assert_eq!(targets.primary().role, TargetRole::Image);
    assert!(targets.iter().all(|target| target.role == TargetRole::Image));
}

#[test]
fn an_authority_naming_nothing_is_judged_against_nothing() {
    let empty = VisionPathExecutionAuthority { targets: Vec::new() };

    assert!(vision_path_permission_targets(&empty).is_none());
}

#[test]
fn a_person_is_asked_about_every_file_at_once() {
    let label = vision_path_permission_label(&authority(&["/work/a.png", "/work/b.png"]));

    assert_eq!(label, "vision /work/a.png, /work/b.png");
}

#[test]
fn a_single_file_is_asked_about_without_a_separator() {
    let label = vision_path_permission_label(&authority(&["/work/a.png"]));

    assert_eq!(label, "vision /work/a.png");
}

#[test]
fn an_ordinary_call_becomes_authorized_for_its_files() {
    let outcome = bound_to_vision_paths(
        PermissionOutcome::admitted(ToolExecutionAuthority::Ordinary),
        Some(authority(&["/work/a.png"])),
    );

    let Some(ToolExecutionAuthority::VisionPaths(bound)) = outcome.execution_authority() else {
        panic!("an ordinary authority narrows to the files");
    };
    assert_eq!(bound.targets.len(), 1);
    assert_eq!(bound.targets[0].canonical_path, "/work/a.png");
}

#[test]
fn what_the_person_answered_survives_the_binding() {
    let allowed = PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::Ordinary,
        human_approval: HumanApprovalProvenance::Always,
        feedback: Some("go ahead".to_owned()),
        auto_review: None,
    };

    let outcome = bound_to_vision_paths(allowed, Some(authority(&["/work/a.png"])));

    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Always);
    assert_eq!(outcome.feedback(), Some("go ahead"));
}

#[test]
fn a_call_with_nothing_to_bind_is_left_alone() {
    let outcome = bound_to_vision_paths(PermissionOutcome::admitted(ToolExecutionAuthority::Ordinary), None);

    assert!(matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::Ordinary)
    ));
}

#[test]
fn a_call_that_already_knows_what_it_may_read_keeps_it() {
    let already = PermissionOutcome::admitted(ToolExecutionAuthority::VisionPaths(authority(&["/work/decided.png"])));

    let outcome = bound_to_vision_paths(already, Some(authority(&["/work/later.png"])));

    let Some(ToolExecutionAuthority::VisionPaths(bound)) = outcome.execution_authority() else {
        panic!("the authority is still about files");
    };
    assert_eq!(bound.targets[0].canonical_path, "/work/decided.png");
}

#[test]
fn a_refused_call_has_nothing_to_authorize() {
    let outcome = bound_to_vision_paths(
        PermissionOutcome::refused(DenialReason::UserDenied),
        Some(authority(&["/work/a.png"])),
    );

    assert_eq!(outcome.denial_reason(), Some(DenialReason::UserDenied));
    assert!(outcome.execution_authority().is_none());
}

#[test]
fn a_vision_call_is_authorized_for_the_files_that_are_there_right_now() {
    let files = MemoryFileSystem::new()
        .with_bytes("/w/a.png", b"a".to_vec())
        .with_bytes("/w/b.png", b"b".to_vec());

    let authority = block_on(vision_path_execution_authority(
        &files,
        &call("vision", r#"{"paths":["/w/a.png","/w/b.png"],"focus":"what"}"#),
        &images(&["/w/a.png", "/w/b.png"]),
    ))
    .expect("two readable images")
    .expect("a call judged by its paths");

    let named: Vec<&str> = authority
        .targets
        .iter()
        .map(|target| target.canonical_path.as_str())
        .collect();
    assert_eq!(named, ["/w/a.png", "/w/b.png"]);
    assert!(authority.targets[0].identity != authority.targets[1].identity);
}

#[test]
fn a_call_that_is_not_vision_is_judged_by_its_ordinary_targets() {
    let files = MemoryFileSystem::new().with_bytes("/w/a.png", b"a".to_vec());

    let judged = block_on(vision_path_execution_authority(
        &files,
        &call("read_file", r#"{"path":"/w/a.png"}"#),
        &images(&["/w/a.png"]),
    ))
    .expect("nothing to refuse");

    assert!(judged.is_none());
}

#[test]
fn a_vision_call_naming_a_directory_is_refused_rather_than_described() {
    let files = MemoryFileSystem::new().with_directory("/w/shots");

    let refused = block_on(vision_path_execution_authority(
        &files,
        &call("vision", r#"{"paths":["/w/shots"],"focus":"what"}"#),
        &images(&["/w/shots"]),
    ));

    assert!(refused.is_err());
}

#[test]
fn a_vision_call_naming_a_link_is_refused_rather_than_followed() {
    let files = MemoryFileSystem::new()
        .with_bytes("/w/real.png", b"a".to_vec())
        .with_link("/w/shot.png", "/w/real.png");

    let refused = block_on(vision_path_execution_authority(
        &files,
        &call("vision", r#"{"paths":["/w/shot.png"],"focus":"what"}"#),
        &images(&["/w/shot.png"]),
    ));

    assert!(refused.is_err());
}

#[test]
fn a_vision_call_naming_a_relative_path_is_refused_before_the_host_is_asked() {
    let files = MemoryFileSystem::new().with_bytes("a.png", b"a".to_vec());

    let refused = block_on(vision_path_execution_authority(
        &files,
        &call("vision", r#"{"paths":["a.png"],"focus":"what"}"#),
        &images(&["a.png"]),
    ));

    assert!(refused.is_err());
}

#[test]
fn a_re_read_asks_about_the_paths_permission_was_decided_on() {
    let canonical = canonical_vision_path_call(
        &call("vision", r#"{"paths":["shot.png"],"focus":"read the error"}"#),
        &authority(&["/w/shot.png"]),
    )
    .expect("one path, one authorized file");

    assert_eq!(
        canonical.arguments_json,
        r#"{"paths":["/w/shot.png"],"focus":"read the error"}"#
    );
    assert_eq!(canonical.id, ToolCallId::new("c1").expect("a static id"));
}

#[test]
fn a_re_read_of_a_call_that_names_ids_has_no_paths_to_canonicalize() {
    let refused = canonical_vision_path_call(
        &call("vision", r#"{"image_ids":[1],"focus":"read the error"}"#),
        &authority(&["/w/shot.png"]),
    );

    assert!(refused.is_err());
}
