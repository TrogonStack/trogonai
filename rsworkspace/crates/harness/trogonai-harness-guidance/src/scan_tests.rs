use super::*;

fn paths(text: &str) -> Vec<String> {
    references(text)
        .into_iter()
        .filter_map(|r| match r {
            Reference::PathMention { path, .. } => Some(path),
            _ => None,
        })
        .collect()
}

#[test]
fn a_code_span_with_a_slash_is_a_path_mention() {
    assert_eq!(
        paths("See `crates/core/agent/src/lib.rs:12` and `./scripts/e2e.sh`."),
        ["crates/core/agent/src/lib.rs", "scripts/e2e.sh"]
    );
}

#[test]
fn globs_urls_rust_paths_and_bare_names_are_not_path_mentions() {
    assert!(paths("`src/**` `https://x.dev/a` `std::fs` `Cargo.toml` `a b/c` `$HOME/x`").is_empty());
}

#[test]
fn a_placeholder_segment_is_not_a_path() {
    assert!(paths("`test/examples/NN-topic.ts` `docs/XXX.md` `src/.../mod.rs`").is_empty());
}

#[test]
fn a_fenced_example_defines_no_links() {
    let text = "```markdown\n[broken](nowhere.md)\n```\n[real](docs/x.md)\n";
    let links: Vec<_> = references(text)
        .into_iter()
        .filter(|r| matches!(r, Reference::Link { .. }))
        .collect();
    assert_eq!(
        links,
        [Reference::Link {
            at: Position { line: 4, column: 8 },
            target: "docs/x.md".into()
        }]
    );
}

#[test]
fn external_links_and_anchors_are_not_local_links() {
    let text = "[a](https://x.dev) [b](#top) [c](mailto:a@b.c) [d](guide.md#setup)\n";
    let targets: Vec<_> = references(text)
        .into_iter()
        .filter_map(|r| match r {
            Reference::Link { target, .. } => Some(target),
            _ => None,
        })
        .collect();
    assert_eq!(targets, ["guide.md"]);
}

#[test]
fn shell_fences_and_code_spans_yield_task_invocations() {
    let text =
        "Run `mise run components` first.\n\n```sh\n$ pnpm run build && cargo test -p trogonai-harness-agent\n```\n";
    let refs = references(text);
    assert!(refs.contains(&Reference::Task {
        at: Position { line: 1, column: 6 },
        runner: Runner::Mise,
        name: "components".into()
    }));
    assert!(refs.iter().any(
        |r| matches!(r, Reference::Task { runner: Runner::Package(PackageManager::Pnpm), name, .. } if name == "build")
    ));
    assert!(
        refs.iter()
            .any(|r| matches!(r, Reference::CargoPackage { name, .. } if name == "trogonai-harness-agent"))
    );
}

#[test]
fn a_rust_fence_is_not_read_as_commands() {
    let text = "```rust\nlet x = \"mise run nope\";\n```\n";
    assert!(references(text).is_empty());
}

#[test]
fn use_prescribes_and_never_forbids_a_package_manager() {
    let refs = references("Always use pnpm. Never use npm, npx or yarn.\n");
    let claims: Vec<_> = refs
        .into_iter()
        .filter_map(|r| match r {
            Reference::PackageManagerClaim { manager, stance, .. } => Some((manager, stance)),
            _ => None,
        })
        .collect();
    assert_eq!(
        claims,
        [
            (PackageManager::Pnpm, Stance::Prescribed),
            (PackageManager::Npm, Stance::Forbidden),
            (PackageManager::Yarn, Stance::Forbidden),
        ]
    );
}

#[test]
fn a_negation_reaches_only_its_own_clause() {
    let refs = references("Don't use npm; use pnpm.\n");
    assert!(refs.iter().any(|r| matches!(
        r,
        Reference::PackageManagerClaim {
            manager: PackageManager::Npm,
            stance: Stance::Forbidden,
            ..
        }
    )));
    assert!(refs.iter().any(|r| matches!(
        r,
        Reference::PackageManagerClaim {
            manager: PackageManager::Pnpm,
            stance: Stance::Prescribed,
            ..
        }
    )));
}

fn claims(text: &str) -> Vec<(PackageManager, Stance)> {
    references(text)
        .into_iter()
        .filter_map(|r| match r {
            Reference::PackageManagerClaim { manager, stance, .. } => Some((manager, stance)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_bare_instead_turns_the_sentence_toward_the_manager_after_it() {
    let expected = [
        (PackageManager::Npm, Stance::Forbidden),
        (PackageManager::Pnpm, Stance::Prescribed),
    ];
    assert_eq!(claims("Don't use npm; instead use pnpm.\n"), expected);
    assert_eq!(claims("Do not use npm instead use pnpm\n"), expected);
}

#[test]
fn instead_of_and_rather_than_forbid_the_manager_after_them() {
    let expected = [
        (PackageManager::Pnpm, Stance::Prescribed),
        (PackageManager::Npm, Stance::Forbidden),
    ];
    assert_eq!(claims("Use pnpm instead of npm.\n"), expected);
    assert_eq!(claims("Use pnpm rather than npm.\n"), expected);
}

#[test]
fn the_bun_runtime_and_variables_are_not_package_manager_claims() {
    assert!(references("Await it instead of `Bun.sleep(25)`, and never set BUN_INSTALL.\n").is_empty());
}

#[test]
fn bun_run_of_a_file_is_not_a_script() {
    assert!(references("`bun run src/index.ts` and `bun run script/test.ts`\n").is_empty());
}

#[test]
fn mentioning_a_package_manager_is_not_a_claim() {
    assert!(references("The npm registry mirrors this package.\n").is_empty());
}
