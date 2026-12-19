use super::*;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

fn parse(args: &[&str]) -> Option<PromptCommand> {
    PromptCommand::parse(args.iter().map(|arg| (*arg).to_owned()))
}

#[test]
fn parses_only_leading_flags_and_keeps_the_prompt_literal() {
    let ordinary = parse(&["a", "prompt", "--resume"]).unwrap();
    assert_eq!(ordinary.prompt, "a prompt --resume");
    assert!(ordinary.resume.is_none());
    assert!(!ordinary.print_session_id);
    let literal = parse(&["--", "--print-session-id", "--resume"]).unwrap();
    assert_eq!(literal.prompt, "--print-session-id --resume");
    assert!(literal.resume.is_none());
    assert!(!literal.print_session_id);
    let command = parse(&["--resume", "-sample._", "--print-session-id", "--", " next "]).unwrap();
    assert_eq!(command.prompt, " next ");
    assert_eq!(command.resume.unwrap().as_str(), "-sample._");
    assert!(command.print_session_id);
}

#[test]
fn rejects_missing_or_unsafe_ids_duplicate_flags_and_empty_prompts() {
    for args in [
        &[][..],
        &["  "],
        &["--print-session-id", "--"],
        &["--resume"],
        &["--resume", "--", "prompt"],
        &["--resume", "--print-session-id", "prompt"],
        &["--resume", "../other", "prompt"],
        &["--resume", "..", "prompt"],
        &["--resume", "first", "--resume", "second", "prompt"],
        &["--print-session-id", "--print-session-id", "prompt"],
        &["--unknown", "prompt"],
    ] {
        assert!(parse(args).is_none(), "{args:?}");
    }
}

#[test]
fn only_the_original_style_and_workspace_can_resume_a_marked_session() {
    block_on(async {
        let store = PrivateStore::new(MemoryPrivateDir::new());
        let profile = store.child(&store.profile_directory()).await.unwrap();
        let sessions = profile.child(&SESSIONS).await.unwrap();
        let id = SessionId::new("example").unwrap();
        let directory = sessions.child(&LeafName::new(id.as_str()).unwrap()).await.unwrap();
        let workspace = Path::new("/work");
        let binding = Binding::new(&store, &id, "Pi", workspace).await.unwrap();
        assert!(binding.check().await.is_err());
        binding.save().await.unwrap();
        binding.check().await.unwrap();
        let other_style = Binding::new(&store, &id, "FreeHand", workspace).await.unwrap();
        assert!(other_style.check().await.is_err());
        let elsewhere = Binding::new(&store, &id, "Pi", Path::new("/other")).await.unwrap();
        assert!(elsewhere.check().await.is_err());
        let absent = SessionId::new("absent").unwrap();
        assert!(Binding::new(&store, &absent, "Pi", workspace).await.is_err());
        assert!(
            sessions
                .existing_child(&LeafName::new("absent").unwrap())
                .await
                .unwrap()
                .is_none()
        );
        directory.replace(&MARKER, b"broken").await.unwrap();
        assert!(binding.check().await.is_err());
    });
}
