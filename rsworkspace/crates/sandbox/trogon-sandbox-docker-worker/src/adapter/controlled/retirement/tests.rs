use super::*;

fn probe(exit_code: i32, stdout: &str, stderr: &str) -> CommandOutput {
    CommandOutput {
        exit_code,
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
        timed_out: CommandTimeoutStatus::WithinDeadline,
        truncated: OutputTruncation::Complete,
    }
}

/// Only the probe's two exact words on a clean exit conclude anything. These are the negative regressions for
/// every failure mode the probe can produce: each must stay `Unknown`, which keeps a destroyed-custody
/// retirement pending instead of authorizing a takeover without proof.
#[test]
fn a_pinned_identity_is_proven_only_by_the_probe_s_exact_clean_words() {
    assert_eq!(classify_pinned_identity(&probe(0, "alive", "")), PinnedIdentity::Alive);
    assert_eq!(classify_pinned_identity(&probe(0, "gone", "")), PinnedIdentity::Gone);
    // Abnormal exits: the probe's own refusal codes, a missing shell or reader, a killed probe.
    for exit_code in [1, 2, 43, 126, 127, 128 + 9] {
        assert_eq!(
            classify_pinned_identity(&probe(exit_code, "gone", "")),
            PinnedIdentity::Unknown,
            "exit {exit_code} with a gone word must not prove anything"
        );
        assert_eq!(
            classify_pinned_identity(&probe(exit_code, "alive", "")),
            PinnedIdentity::Unknown,
            "exit {exit_code} with an alive word must not prove anything"
        );
    }
    // Anything on stderr is the probe reporting why it could not read or parse the identity.
    for word in ["alive", "gone"] {
        assert_eq!(
            classify_pinned_identity(&probe(0, word, "unreadable")),
            PinnedIdentity::Unknown,
            "stderr must disqualify the {word} word"
        );
    }
    // Foreign, empty, partial or padded words prove nothing.
    for stdout in ["", "alive ", " Alive", "GONE", "gone\ngone", "untrusted", "alivealive"] {
        assert_eq!(
            classify_pinned_identity(&probe(0, stdout, "")),
            PinnedIdentity::Unknown,
            "{stdout:?} must not prove anything"
        );
    }
    // A truncated or timed-out probe run never concluded.
    let mut truncated = probe(0, "gone", "");
    truncated.truncated = OutputTruncation::Truncated;
    assert_eq!(classify_pinned_identity(&truncated), PinnedIdentity::Unknown);
    let mut timed_out = probe(0, "gone", "");
    timed_out.timed_out = CommandTimeoutStatus::TimedOut;
    assert_eq!(classify_pinned_identity(&timed_out), PinnedIdentity::Unknown);
}
