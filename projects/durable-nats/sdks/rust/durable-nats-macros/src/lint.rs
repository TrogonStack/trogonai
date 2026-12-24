use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finding {
    pub(crate) span: SpanKey,
    pub(crate) call: String,
    pub(crate) replacement: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SpanKey(pub(crate) Span);

impl PartialEq for SpanKey {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for SpanKey {}

impl Finding {
    pub(crate) fn message(&self) -> String {
        format!(
            "nondeterministic call `{}` in a durable function; use {} instead, or opt out with #[function(allow_nondeterminism)]",
            self.call, self.replacement
        )
    }
}

const CLOCK: &str = "ctx.now()";
const RANDOM: &str = "ctx.random()";
const UUID: &str = "ctx.uuid()";
const SLEEP: &str = "ctx.sleep(duration)";
const STEP: &str = "a ctx.step(..) that performs it, so the result is recorded";
const ENV: &str = "a value passed as an argument or read inside a ctx.step(..)";
const ATTEMPT: &str = "a recorded value or a step argument";

pub(crate) fn find(tokens: TokenStream) -> Vec<Finding> {
    let mut findings = Vec::new();
    walk(tokens, &mut findings);
    findings
}

fn walk(tokens: TokenStream, findings: &mut Vec<Finding>) {
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    let mut i = 0;
    while i < trees.len() {
        match &trees[i] {
            TokenTree::Group(group) => {
                walk(group.stream(), findings);
                i += 1;
            }
            TokenTree::Ident(_) => {
                let (segments, next) = read_path(&trees, i);
                let names: Vec<String> = segments.iter().map(|(n, _)| n.clone()).collect();
                if let Some((method, span)) = read_method_call(&trees, i) {
                    if let Some(replacement) = classify_method(&names[0], &method) {
                        findings.push(Finding {
                            span: SpanKey(span),
                            call: format!("{}.{}", names[0], method),
                            replacement,
                        });
                    }
                }
                if let Some(replacement) = classify(&names) {
                    findings.push(Finding {
                        span: SpanKey(segments[0].1),
                        call: names.join("::"),
                        replacement,
                    });
                }
                i = next;
            }
            _ => i += 1,
        }
    }
}

fn read_method_call(trees: &[TokenTree], start: usize) -> Option<(String, Span)> {
    let TokenTree::Ident(_) = trees.get(start)? else {
        return None;
    };
    if !matches!(trees.get(start + 1), Some(TokenTree::Punct(p)) if p.as_char() == '.') {
        return None;
    }
    let TokenTree::Ident(method) = trees.get(start + 2)? else {
        return None;
    };
    if !matches!(trees.get(start + 3), Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis)
    {
        return None;
    }
    Some((method.to_string(), method.span()))
}

fn classify_method(receiver: &str, method: &str) -> Option<&'static str> {
    match method {
        "retry_attempt" => Some(ATTEMPT),
        "attempt" if receiver == "ctx" => Some(ATTEMPT),
        _ => None,
    }
}

fn read_path(trees: &[TokenTree], start: usize) -> (Vec<(String, Span)>, usize) {
    let mut segments = Vec::new();
    let mut i = start;
    while let Some(TokenTree::Ident(id)) = trees.get(i) {
        segments.push((id.to_string(), id.span()));
        i += 1;
        if is_path_sep(trees, i) && matches!(trees.get(i + 2), Some(TokenTree::Ident(_))) {
            i += 2;
        } else {
            break;
        }
    }
    (segments, i)
}

fn is_path_sep(trees: &[TokenTree], i: usize) -> bool {
    matches!(
        (trees.get(i), trees.get(i + 1)),
        (Some(TokenTree::Punct(a)), Some(TokenTree::Punct(b))) if a.as_char() == ':' && b.as_char() == ':'
    )
}

fn classify(segments: &[String]) -> Option<&'static str> {
    let s: Vec<&str> = segments.iter().map(String::as_str).collect();
    let n = s.len();
    let tail = |k: usize| if n >= k { &s[n - k..] } else { &s[..] };

    if n >= 2 {
        match tail(2) {
            ["SystemTime", "now"] | ["Instant", "now"] | ["Utc", "now"] | ["Local", "now"] => {
                return Some(CLOCK)
            }
            ["Uuid", "new_v4"] | ["Uuid", "now_v7"] | ["Uuid", "new_v1"] | ["Uuid", "now_v1"] => {
                return Some(RANDOM)
            }
            ["Uuid", "sample"] => return Some(UUID),
            ["UnitInterval", "sample"] => return Some(RANDOM),
            ["EpochMillis", "now"] => return Some(CLOCK),
            ["Context", "attempt"] | ["Context", "retry_attempt"] => return Some(ATTEMPT),
            ["env", "var"] | ["env", "var_os"] | ["env", "vars"] | ["env", "vars_os"] => {
                return Some(ENV)
            }
            ["thread", "sleep"] | ["time", "sleep"] | ["time", "sleep_until"] => {
                return Some(SLEEP)
            }
            _ => {}
        }
        if matches!(s[0], "rand" | "fastrand") {
            return Some(RANDOM);
        }
        if s[0] == "reqwest" {
            return Some(STEP);
        }
        if s.windows(2)
            .any(|w| matches!(w[0], "std" | "tokio") && w[1] == "fs")
        {
            return Some(STEP);
        }
        if s[0] == "fs" {
            return Some(STEP);
        }
    }
    if n == 1 && s[0] == "thread_rng" {
        return Some(RANDOM);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calls(src: &str) -> Vec<(String, &'static str)> {
        find(src.parse().expect("tokens"))
            .into_iter()
            .map(|f| (f.call, f.replacement))
            .collect()
    }

    fn names(src: &str) -> Vec<String> {
        calls(src).into_iter().map(|(c, _)| c).collect()
    }

    #[test]
    fn detects_clocks() {
        assert_eq!(
            names("{ let a = std::time::SystemTime::now(); let b = Instant::now(); let c = chrono::Utc::now(); let d = Local::now(); }"),
            vec![
                "std::time::SystemTime::now",
                "Instant::now",
                "chrono::Utc::now",
                "Local::now"
            ]
        );
        assert!(calls("{ Utc::now() }").iter().all(|(_, r)| *r == CLOCK));
    }

    #[test]
    fn detects_random_and_uuid() {
        assert_eq!(
            names("{ let a = rand::random::<f64>(); let b = rand::thread_rng(); let c = thread_rng(); let d = uuid::Uuid::new_v4(); }"),
            vec!["rand::random", "rand::thread_rng", "thread_rng", "uuid::Uuid::new_v4"]
        );
        assert!(calls("{ Uuid::new_v4() }")
            .iter()
            .all(|(_, r)| *r == RANDOM));
    }

    #[test]
    fn detects_env_fs_and_network() {
        assert_eq!(
            names("{ std::env::var(\"A\"); env::vars(); std::fs::read(p); tokio::fs::write(p, b); fs::read_to_string(p); reqwest::get(u); reqwest::Client::new(); }"),
            vec![
                "std::env::var",
                "env::vars",
                "std::fs::read",
                "tokio::fs::write",
                "fs::read_to_string",
                "reqwest::get",
                "reqwest::Client::new"
            ]
        );
    }

    #[test]
    fn detects_sleeping() {
        let found =
            calls("{ std::thread::sleep(d); tokio::time::sleep(d).await; time::sleep_until(t); }");
        assert_eq!(found.len(), 3);
        assert!(found.iter().all(|(_, r)| *r == SLEEP));
    }

    #[test]
    fn detects_attempt_accessors() {
        assert_eq!(
            names("{ let a = ctx.retry_attempt(); let b = ctx.attempt(); let c = Context::attempt(&ctx); }"),
            vec!["ctx.retry_attempt", "ctx.attempt", "Context::attempt"]
        );
        assert!(calls("{ ctx.retry_attempt() }")
            .iter()
            .all(|(_, r)| *r == ATTEMPT));
        assert!(calls("{ ctx.attempt() }")
            .iter()
            .all(|(_, r)| *r == ATTEMPT));
    }

    #[test]
    fn detects_recorded_value_samplers() {
        assert_eq!(
            names("{ let a = Uuid::sample(); let b = UnitInterval::sample(); let c = EpochMillis::now(); }"),
            vec!["Uuid::sample", "UnitInterval::sample", "EpochMillis::now"]
        );
        assert_eq!(calls("{ Uuid::sample() }")[0].1, UUID);
        assert_eq!(calls("{ UnitInterval::sample() }")[0].1, RANDOM);
        assert_eq!(calls("{ EpochMillis::now() }")[0].1, CLOCK);
    }

    #[test]
    fn leaves_unrelated_attempt_and_sample_calls_alone() {
        assert!(
            names("{ foo.attempt(); sample(); other::sample(); sampler.sample(); }").is_empty()
        );
    }

    #[test]
    fn looks_inside_nested_groups_and_macros() {
        assert_eq!(
            names("{ if x { println!(\"{}\", std::env::var(\"A\").unwrap()); } }"),
            vec!["std::env::var"]
        );
    }

    #[test]
    fn leaves_deterministic_code_alone() {
        assert!(names("{ let t = ctx.now().await?; ctx.sleep(d).await?; let x = foo.now(); let y = my::now(); Duration::from_secs(1); }").is_empty());
    }

    #[test]
    fn message_names_the_replacement_and_the_opt_out() {
        let f = find("{ SystemTime::now() }".parse().unwrap()).remove(0);
        let m = f.message();
        assert!(m.contains("SystemTime::now"));
        assert!(m.contains("ctx.now()"));
        assert!(m.contains("allow_nondeterminism"));
    }
}
