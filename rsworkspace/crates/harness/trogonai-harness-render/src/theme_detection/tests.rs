use std::sync::Mutex;
use std::time::SystemTime;

use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::terminal_input::{NoTerminalInput, ScriptedTerminalInput};
use trogonai_harness_host::terminal_output::{CapturingTerminalOutput, NoTerminalOutput};

use super::*;

/// A clock that moves on every reading.
///
/// `FixedClock` never moves on its own, so a deadline loop against it
/// runs forever unless something advances it, and the thing that would
/// advance it against a real terminal is that terminal taking real time
/// to answer. This stands in for that: each reading is `step` later than
/// the last, so a terminal that says nothing runs the deadline down in a
/// known number of polls rather than in real time.
struct TickingClock {
    elapsed: Mutex<Duration>,
    step: Duration,
}

impl TickingClock {
    fn new(step: Duration) -> Self {
        Self {
            elapsed: Mutex::new(Duration::ZERO),
            step,
        }
    }
}

impl Clock for TickingClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + self.elapsed()
    }

    fn elapsed(&self) -> Duration {
        let mut elapsed = self.elapsed.lock().expect("clock poisoned");
        let reading = *elapsed;
        *elapsed += self.step;
        reading
    }
}

fn environment(bindings: &[(&str, &str)]) -> MapEnvironment {
    bindings.iter().copied().collect()
}

/// A clock that does not move, for the cases that never reach a
/// deadline.
struct StoppedClock;

impl Clock for StoppedClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH
    }

    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}

#[test]
fn what_the_person_said_settles_it_without_asking_the_terminal() {
    for (value, light) in [
        ("light", true),
        ("LIGHT", true),
        ("Light", true),
        ("dark", false),
        ("DARK", false),
    ] {
        assert_eq!(
            explicit_theme_override(&environment(&[("TROGONAI_AGENT_THEME", value)])),
            Some(light),
            "TROGONAI_AGENT_THEME={value}"
        );
    }
}

#[test]
fn an_override_naming_no_theme_anyone_knows_is_not_an_answer() {
    assert_eq!(
        explicit_theme_override(&environment(&[("TROGONAI_AGENT_THEME", "solarized")])),
        None
    );
    assert_eq!(explicit_theme_override(&environment(&[])), None);
}

#[test]
fn a_custom_theme_name_is_not_a_light_or_dark_override() {
    let env = environment(&[("TROGONAI_AGENT_THEME", "cursor-dark")]);
    assert_eq!(explicit_theme_override(&env), None);
    assert_eq!(explicit_theme_name(&env), Some("cursor-dark".to_owned()));
}

#[test]
fn an_override_is_taken_at_its_word_and_the_terminal_is_never_asked() {
    let output = CapturingTerminalOutput::new();
    let detection = ThemeProbe {
        environment: &environment(&[("TROGONAI_AGENT_THEME", "light"), ("COLORFGBG", "15;0")]),
        clock: &StoppedClock,
        input: &ScriptedTerminalInput::new(b"\x1b]11;rgb:0000/0000/0000\x1b\\"),
        output: &output,
    }
    .detect_theme();

    assert!(detection.is_light());
    assert_eq!(detection.rgb(), None);
    assert!(
        output.written().is_empty(),
        "an override answers before anything is sent"
    );
}

#[test]
fn a_terminal_that_names_its_background_is_believed_over_colorfgbg() {
    let output = CapturingTerminalOutput::new();
    let detection = ThemeProbe {
        // `COLORFGBG` here says light; the terminal says black.
        environment: &environment(&[("COLORFGBG", "0;15")]),
        clock: &StoppedClock,
        input: &ScriptedTerminalInput::new(b"\x1b]11;rgb:0000/0000/0000\x1b\\"),
        output: &output,
    }
    .detect_theme();

    assert!(!detection.is_light());
    assert_eq!(detection.rgb(), Some(Rgb::new(0, 0, 0)));
    assert_eq!(
        output.written(),
        THEME_BACKGROUND_QUERY_WITH_FENCE.as_bytes(),
        "the query that was sent carries its fence"
    );
}

#[test]
fn a_light_terminal_reports_both_the_theme_and_the_color_it_read_it_from() {
    let detection = ThemeProbe {
        environment: &environment(&[]),
        clock: &StoppedClock,
        input: &ScriptedTerminalInput::new(b"\x1b]11;rgb:ffff/ffff/ffff\x07"),
        output: &CapturingTerminalOutput::new(),
    }
    .detect_theme();

    assert!(detection.is_light());
    assert_eq!(detection.rgb(), Some(Rgb::new(0xff, 0xff, 0xff)));
}

#[test]
fn a_terminal_that_says_nothing_falls_back_to_colorfgbg() {
    let detection = ThemeProbe {
        environment: &environment(&[("COLORFGBG", "0;15")]),
        clock: &TickingClock::new(Duration::from_millis(50)),
        input: &ScriptedTerminalInput::new(b""),
        output: &CapturingTerminalOutput::new(),
    }
    .detect_theme();

    assert!(detection.is_light());
    assert_eq!(detection.rgb(), None, "COLORFGBG names no color");
}

#[test]
fn a_terminal_that_says_nothing_and_an_environment_that_says_nothing_is_dark() {
    let detection = ThemeProbe {
        environment: &environment(&[]),
        clock: &TickingClock::new(Duration::from_millis(50)),
        input: &ScriptedTerminalInput::new(b""),
        output: &CapturingTerminalOutput::new(),
    }
    .detect_theme();

    assert!(!detection.is_light());
    assert_eq!(detection.rgb(), None);
}

#[test]
fn a_terminal_that_ignores_the_background_query_still_ends_the_probe_at_its_fence_reply() {
    // The terminal answers only the primary device attributes fence,
    // never the OSC 11 background query it does not understand. The
    // probe must settle as soon as that fence arrives rather than
    // riding out the full deadline waiting for a background reply that
    // is never coming.
    let detection = ThemeProbe {
        environment: &environment(&[("COLORFGBG", "0;15")]),
        clock: &TickingClock::new(Duration::from_millis(50)),
        input: &ScriptedTerminalInput::new(b"\x1b[?62;22c"),
        output: &CapturingTerminalOutput::new(),
    }
    .detect_theme();

    assert!(detection.is_light(), "no background arrived, so COLORFGBG settles it");
    assert_eq!(detection.rgb(), None, "the fence alone names no color");
}

#[test]
fn a_terminal_that_answers_both_queries_is_read_from_the_reply_before_the_fence() {
    let detection = ThemeProbe {
        environment: &environment(&[]),
        clock: &StoppedClock,
        input: &ScriptedTerminalInput::new(b"\x1b]11;rgb:1c1c/1c1c/1c1c\x1b\\\x1b[?62;22c"),
        output: &CapturingTerminalOutput::new(),
    }
    .detect_theme();

    assert!(!detection.is_light());
    assert_eq!(detection.rgb(), Some(Rgb::new(0x1c, 0x1c, 0x1c)));
}

#[test]
fn a_terminal_that_hangs_up_mid_reply_is_read_as_no_reply_at_all() {
    let detection = ThemeProbe {
        environment: &environment(&[]),
        clock: &StoppedClock,
        input: &ScriptedTerminalInput::closing(b"\x1b]11;rgb:ffff/ffff"),
        output: &CapturingTerminalOutput::new(),
    }
    .detect_theme();

    assert!(!detection.is_light());
    assert_eq!(detection.rgb(), None);
}

#[test]
fn a_host_with_no_terminal_to_ask_answers_dark_rather_than_waiting_on_one() {
    let detection = ThemeProbe {
        environment: &environment(&[]),
        clock: &StoppedClock,
        input: &NoTerminalInput,
        output: &NoTerminalOutput,
    }
    .detect_theme();

    assert!(!detection.is_light());
    assert_eq!(detection.rgb(), None);
}

#[test]
fn a_reply_longer_than_trogonai_will_hold_is_not_a_reply() {
    let mut noisy = b"\x1b]11;rgb:".to_vec();
    noisy.extend(std::iter::repeat_n(b'f', REPLY_LIMIT));
    let detection = ThemeProbe {
        environment: &environment(&[]),
        clock: &StoppedClock,
        input: &ScriptedTerminalInput::new(&noisy),
        output: &CapturingTerminalOutput::new(),
    }
    .detect_theme();

    assert!(!detection.is_light());
}
