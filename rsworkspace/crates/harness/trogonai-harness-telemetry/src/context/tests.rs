use std::sync::atomic::{AtomicU8, Ordering};

use super::*;

/// The example the W3C recommendation itself uses.
const EXAMPLE: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

struct Counting(AtomicU8);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        for byte in bytes {
            *byte = self.0.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
    }
}

struct Zeros;

impl Entropy for Zeros {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(0);
    }
}

#[test]
fn the_recommendations_own_example_reads_back_to_the_same_text() {
    let context = SpanContext::from_traceparent(EXAMPLE).expect("the example is valid");

    assert_eq!(context.trace_id.to_string(), "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(context.span_id.to_string(), "00f067aa0ba902b7");
    assert!(context.flags.sampled());
    assert_eq!(context.traceparent(), EXAMPLE);
}

#[test]
fn a_later_version_is_read_for_the_fields_version_00_defines() {
    let newer = "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-future-field";

    let context = SpanContext::from_traceparent(newer).expect("a later version is continued");

    assert_eq!(context.traceparent(), EXAMPLE);
}

#[test]
fn a_later_version_must_still_delimit_its_extra_fields() {
    let glued = "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01x";

    assert_eq!(
        SpanContext::from_traceparent(glued),
        Err(InvalidTraceParentError::Malformed)
    );
}

#[test]
fn version_00_with_trailing_text_is_refused() {
    let trailing = format!("{EXAMPLE}-extra");

    assert_eq!(
        SpanContext::from_traceparent(&trailing),
        Err(InvalidTraceParentError::Malformed)
    );
}

#[test]
fn version_ff_is_refused_even_when_the_rest_is_well_formed() {
    let forbidden = EXAMPLE.replacen("00", "ff", 1);

    assert_eq!(
        SpanContext::from_traceparent(&forbidden),
        Err(InvalidTraceParentError::ForbiddenVersion)
    );
}

#[test]
fn uppercase_hexadecimal_is_refused() {
    let shouting = EXAMPLE.replace("4bf92f", "4BF92F");

    assert_eq!(
        SpanContext::from_traceparent(&shouting),
        Err(InvalidTraceParentError::Malformed)
    );
}

#[test]
fn an_all_zero_trace_id_or_parent_id_is_refused() {
    let zero_trace = "00-00000000000000000000000000000000-00f067aa0ba902b7-01";
    let zero_parent = "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01";

    assert_eq!(
        SpanContext::from_traceparent(zero_trace),
        Err(InvalidTraceParentError::ZeroTraceId)
    );
    assert_eq!(
        SpanContext::from_traceparent(zero_parent),
        Err(InvalidTraceParentError::ZeroParentId)
    );
}

#[test]
fn text_with_a_multibyte_character_is_refused_without_panicking() {
    let accented = EXAMPLE.replacen('4', "é", 1);

    assert_eq!(
        SpanContext::from_traceparent(&accented),
        Err(InvalidTraceParentError::Malformed)
    );
}

#[test]
fn flags_the_recommendation_does_not_define_are_not_passed_on() {
    let unknown_bits = EXAMPLE.replace("-01", "-ff");

    let context = SpanContext::from_traceparent(&unknown_bits).expect("flags never invalidate");

    assert_eq!(context.flags.bits(), 0x03);
    assert!(context.traceparent().ends_with("-03"));
}

#[test]
fn an_overlong_tracestate_loses_whole_members_from_its_end() {
    let member = format!("v={}", "a".repeat(98));
    let value = [member.as_str(); 6].join(",");

    let state = TraceState::new(&value).expect("the leading members fit");

    assert_eq!(state.as_str(), [member.as_str(); 5].join(","));
    assert!(state.as_str().len() <= TraceState::MAX_LEN);
}

#[test]
fn a_tracestate_with_a_control_character_is_not_carried() {
    assert_eq!(TraceState::new("congo=t61rcWkgMzE\n"), None);
    assert_eq!(TraceState::new(" , "), None);
}

#[test]
fn a_child_stays_in_its_parents_trace_with_a_new_span() {
    let entropy = Counting(AtomicU8::new(0));
    let mint = SpanMint::new(&entropy);
    let parent = SpanContext::from_traceparent(EXAMPLE).expect("valid");

    let child = mint.child_of(&parent);

    assert_eq!(child.trace_id, parent.trace_id);
    assert_eq!(child.flags, parent.flags);
    assert_ne!(child.span_id, parent.span_id);
}

#[test]
fn a_root_the_harness_starts_is_sampled_and_marked_random() {
    let entropy = Counting(AtomicU8::new(0));

    let root = SpanMint::new(&entropy).root();

    assert!(root.flags.sampled());
    assert_eq!(root.flags, TraceFlags::LOCAL_ROOT);
    assert!(root.traceparent().ends_with("-03"));
}

#[test]
fn entropy_that_only_answers_zeros_still_yields_valid_ids() {
    let root = SpanMint::new(&Zeros).root();

    let reread = SpanContext::from_traceparent(&root.traceparent());

    assert_eq!(reread, Ok(root));
}
