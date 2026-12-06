use super::*;

fn file(path: &str) -> Candidate<'_> {
    Candidate::new(path, CandidateKind::File).expect("an indexable file")
}

fn directory(path: &str) -> Candidate<'_> {
    Candidate::new(path, CandidateKind::Directory).expect("an indexable directory")
}

fn paths<'i>(results: &[SearchResult<'i>]) -> Vec<&'i str> {
    results.iter().map(|result| result.path).collect()
}

fn first_path(raw: &str, query: &str) -> String {
    let index = FileIndex::from_raw(raw);
    let results = index.search(query, 8);
    assert!(!results.is_empty(), "{query} matched nothing in {raw:?}");
    results[0].path.to_owned()
}

fn matched_text(result: &SearchResult<'_>) -> String {
    let mut text = String::new();
    let mut previous_end = 0;
    for span in &result.matched_spans {
        assert!(span.byte_start < span.byte_end, "a span covers something");
        assert!(span.byte_start >= previous_end, "spans arrive in order");
        assert!(span.byte_end <= result.path.len(), "a span stays in the path");
        text.push_str(&result.path[span.byte_start..span.byte_end]);
        previous_end = span.byte_end;
    }
    text
}

#[test]
fn a_basename_query_scores_and_underlines_like_the_index_does() {
    let matcher = NameQuery::new("al").expect("a short query");
    let alpha = matcher.score("Alpha.txt").expect("a match");
    assert!(matcher.better(alpha, "Alpha.txt", alpha, "space \" file.txt"));
    assert_eq!(
        matcher.match_spans("Alpha.txt"),
        [MatchSpan {
            byte_start: 0,
            byte_end: 2
        }]
    );
}

#[test]
fn a_list_is_split_on_whichever_delimiter_it_uses() {
    let newlines = FileIndex::from_raw("src/main.zig\nsrc/core/shared/io.zig\nREADME.md\n");
    let nuls = FileIndex::from_raw("a/b.zig\0CAMEL.md\0");

    assert_eq!(
        paths(&newlines.search("", 8)),
        ["src/main.zig", "src/core/shared/io.zig", "README.md"]
    );
    assert_eq!(paths(&nuls.search("", 8)), ["a/b.zig", "CAMEL.md"]);
}

#[test]
fn a_path_nobody_could_be_shown_is_left_out_and_its_neighbours_are_not() {
    let trailing_return = FileIndex::from_raw("safe-before\nnewline-path\r\nsafe-after\n");
    let unsafe_bytes = FileIndex::from_raw("safe.txt\0escape-\u{1b}[2J.txt\0cr-path\r\0other.txt\0");

    assert_eq!(
        paths(&trailing_return.search("", 8)),
        ["safe-before", "newline-path", "safe-after"],
        "a carriage return is how the line ended, not part of the name"
    );
    assert_eq!(paths(&unsafe_bytes.search("", 8)), ["safe.txt", "other.txt"]);
}

#[test]
fn a_candidate_the_picker_could_not_write_back_is_not_a_candidate() {
    assert_eq!(Candidate::new("", CandidateKind::File), None);
    assert_eq!(Candidate::new(&"a".repeat(MAX_PATH_LEN + 1), CandidateKind::File), None);
    assert!(Candidate::new("say \"hi\".txt", CandidateKind::File).is_some());
    assert_eq!(Candidate::new("src/", CandidateKind::Directory), None);
    assert!(Candidate::new(&"a".repeat(MAX_PATH_LEN), CandidateKind::File).is_some());
    assert!(Candidate::new("src/", CandidateKind::File).is_some());
}

#[test]
fn the_same_path_under_the_same_kind_is_one_entry_where_it_first_appeared() {
    let index = FileIndex::from_candidates(&[directory("src"), file("src"), directory("src"), file("src/main.zig")]);

    let results = index.search("", 8);
    assert_eq!(paths(&results), ["src", "src", "src/main.zig"]);
    assert_eq!(
        results.iter().map(|result| result.kind).collect::<Vec<_>>(),
        [CandidateKind::Directory, CandidateKind::File, CandidateKind::File],
        "one path can be both a file and a directory and is then two entries"
    );
}

#[test]
fn an_empty_query_is_the_start_of_the_list_rather_than_a_match_of_nothing() {
    let index = FileIndex::from_candidates(&[directory("src"), file("src/main.zig"), directory("docs")]);

    let results = index.search("", 2);

    assert_eq!(paths(&results), ["src", "src/main.zig"]);
    assert!(results[0].matched_spans.is_empty());
}

#[test]
fn the_file_somebody_meant_comes_first() {
    let index = FileIndex::from_raw("src/wasm_term_main.zig\nsrc/main.zig\nREADME.md\nsrc/core/shared/io.zig\n");

    let results = index.search("main", 8);

    assert_eq!(results[0].path, "src/main.zig");
    assert_eq!(results[1].path, "src/wasm_term_main.zig");
}

#[test]
fn every_signal_the_ranking_consults_decides_a_pair_that_agrees_on_the_rest() {
    let cases = [
        (
            "exact full path",
            "other/src/core/main.zig\nsrc/core/main.zig\n",
            "src/core/main.zig",
            "src/core/main.zig",
        ),
        (
            "exact basename",
            "src/main.zig.backup\nsrc/main.zig\n",
            "main.zig",
            "src/main.zig",
        ),
        (
            "basename",
            "core/guide.txt\ndocs/core-guide.txt\n",
            "core",
            "docs/core-guide.txt",
        ),
        (
            "contiguous segment start over spread segment starts",
            "src/core/main.zig\nmisc/scattered/memo.zig\n",
            "scm",
            "misc/scattered/memo.zig",
        ),
        (
            "basename prefix",
            "src/xwidget.zig\nsrc/widgetx.zig\n",
            "wid",
            "src/widgetx.zig",
        ),
        (
            "adjacent segment starts over a wider gap",
            "a/x/b\nx/a/b\n",
            "ab",
            "x/a/b",
        ),
        (
            "earlier position",
            "src/xxidxx.zig\nsrc/xidxxx.zig\n",
            "id",
            "src/xidxxx.zig",
        ),
        (
            "consecutive run",
            "src/axbyc.zig\nsrc/abczz.zig\n",
            "abc",
            "src/abczz.zig",
        ),
        (
            "smaller gaps",
            "src/axxxbxc.zig\nsrc/axbxczz.zig\n",
            "abc",
            "src/axbxczz.zig",
        ),
        (
            "shorter path",
            "src/abc-long-name.txt\nsrc/abc.txt\n",
            "abc",
            "src/abc.txt",
        ),
    ];

    for (signal, raw, query, expected) in cases {
        assert_eq!(first_path(raw, query), expected, "{signal}");
    }
}

#[test]
fn what_a_person_typed_decides_the_order_and_what_a_scan_found_first_does_not() {
    assert_eq!(first_path("src/zeta.txt\nsrc/beta.txt\n", "ta"), "src/beta.txt");
    assert_eq!(first_path("src/beta.txt\nsrc/zeta.txt\n", "ta"), "src/beta.txt");

    for kinds in [
        [CandidateKind::File, CandidateKind::Directory],
        [CandidateKind::Directory, CandidateKind::File],
    ] {
        let index = FileIndex::from_candidates(&[
            Candidate::new("src/zeta.txt", kinds[0]).expect("indexable"),
            Candidate::new("src/beta.txt", kinds[1]).expect("indexable"),
        ]);

        assert_eq!(
            paths(&index.search("ta", 8)),
            ["src/beta.txt", "src/zeta.txt"],
            "a directory is not worth more than a file"
        );
    }
}

#[test]
fn a_query_of_initials_finds_the_file_and_says_which_letters_it_read() {
    let index = FileIndex::from_candidates(&[
        directory("src/core/workspace"),
        file("src/core/workspace/file_index.zig"),
        file("src/core/workspace/workspace_files.zig"),
    ]);

    let results = index.search("FIIDX", 4);

    assert_eq!(paths(&results), ["src/core/workspace/file_index.zig"]);
    assert_eq!(results[0].kind, CandidateKind::File);
    assert_eq!(matched_text(&results[0]), "fiidx");
}

#[test]
fn case_and_punctuation_are_read_the_way_they_were_typed_or_not_at_all() {
    let index = FileIndex::from_raw("src/API-route.ts\nsrc/api_handler.ts\n");

    let punctuated = index.search("api-rt", 4);
    let mixed_case = FileIndex::from_raw("README.md\nsrc/Main.zig\n");

    assert_eq!(paths(&punctuated), ["src/API-route.ts"]);
    assert_eq!(matched_text(&punctuated[0]), "API-rt");
    assert_eq!(paths(&mixed_case.search("readme", 4)), ["README.md"]);
    assert_eq!(paths(&mixed_case.search("MAIN", 4)), ["src/Main.zig"]);
}

#[test]
fn a_query_is_folded_the_simple_way_and_the_path_keeps_its_own_spelling() {
    let index = FileIndex::from_raw(
        "docs/Ärger-file.txt\0docs/Σigma.txt\0docs/ςigma-final.txt\0docs/Kelvin.txt\0docs/kettle.txt\0",
    );

    assert_eq!(paths(&index.search("ärger", 8)), ["docs/Ärger-file.txt"]);
    assert_eq!(
        index.search("σigma", 8)[0].path,
        "docs/Σigma.txt",
        "a final sigma and a capital sigma fold to the same letter"
    );
    assert_eq!(index.search("kelvin", 8)[0].path, "docs/Kelvin.txt");
    assert!(
        paths(&index.search("k", 8)).contains(&"docs/Kelvin.txt"),
        "an ASCII query still reaches an ASCII path beside the folded ones"
    );
}

#[test]
fn folding_stops_where_simple_folding_stops() {
    let index = FileIndex::from_raw("Ärger.txt\0Fuß.txt\0");

    assert!(
        index.search("A\u{0308}rger", 4).is_empty(),
        "a decomposed spelling is a different sequence, not a different case"
    );
    assert!(
        index.search("Fuss", 4).is_empty(),
        "a fold that changes the length would break the offsets a search reports"
    );
}

#[test]
fn a_match_inside_one_drawn_character_underlines_the_whole_of_it() {
    let index = FileIndex::from_raw("docs/Cafe\u{301}-note.txt\0");

    let combining = index.search("e\u{301}n", 4);
    let alone = index.search("\u{301}", 4);

    assert_eq!(
        combining[0].path[combining[0].matched_spans[0].byte_start..combining[0].matched_spans[0].byte_end],
        *"e\u{301}"
    );
    assert_eq!(alone[0].matched_spans.len(), 1);
    assert_eq!(
        alone[0].path[alone[0].matched_spans[0].byte_start..alone[0].matched_spans[0].byte_end],
        *"e\u{301}",
        "the accent is not drawn on its own, so neither is the underline"
    );
}

#[test]
fn a_letter_typed_twice_has_to_be_found_twice() {
    let index = FileIndex::from_raw("src/axaya.zig\0src/alpha.zig\0");

    let results = index.search("aaa", 4);

    assert_eq!(paths(&results), ["src/axaya.zig"]);
    assert_eq!(matched_text(&results[0]), "aaa");
}

#[test]
fn a_query_naming_a_letter_the_path_does_not_have_is_rejected_before_it_is_read() {
    let index = FileIndex::from_raw("docs/readme.md\nsrc/main.zig\n");
    let digits = FileIndex::from_raw("docs/123.md\nsrc/main.zig\n");

    assert!(index.search("xyz", 4).is_empty());
    assert_eq!(
        paths(&digits.search("123", 4)),
        ["docs/123.md"],
        "a query with no letters in it rules nothing out"
    );
}

#[test]
fn a_query_longer_than_any_path_may_be_matches_nothing() {
    let index = FileIndex::from_raw(&"a".repeat(MAX_PATH_LEN));

    assert!(index.search(&"a".repeat(MAX_PATH_LEN + 1), 4).is_empty());
    assert_eq!(index.search(&"a".repeat(MAX_PATH_LEN), 4).len(), 1);
}

#[test]
fn a_ranked_answer_stops_at_sixty_four_however_many_were_asked_for() {
    let raw: String = (0..80).map(|number| format!("src/match-{number:03}.zig\n")).collect();
    let index = FileIndex::from_raw(&raw);

    let results = index.search("match", 80);

    assert_eq!(results.len(), MAX_SEARCH_RESULTS);
    assert_eq!(results[0].path, "src/match-000.zig");
    assert_eq!(results[63].path, "src/match-063.zig");
}

#[test]
fn nothing_is_offered_to_a_caller_that_asked_for_nothing_or_has_nothing_to_offer() {
    let index = FileIndex::from_raw("src/main.zig\n");

    assert!(index.search("main", 0).is_empty());
    assert!(FileIndex::default().search("main", 4).is_empty());
    assert!(FileIndex::default().search("", 4).is_empty());
    assert!(index.search("not-present", 4).is_empty());
}

#[test]
fn the_index_can_say_whether_it_holds_a_path_under_a_kind() {
    let index = FileIndex::from_candidates(&[directory("src"), file("src/main.zig")]);

    assert!(index.holds("src", CandidateKind::Directory));
    assert!(!index.holds("src", CandidateKind::File));
    assert!(index.holds("src/main.zig", CandidateKind::File));
    assert_eq!(index.len(), 2);
    assert!(!index.is_empty());
}

fn ranked_order(index: &FileIndex, query: &str) -> Vec<String> {
    paths(&index.search(query, MAX_SEARCH_RESULTS))
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn only_spans(raw: &str, query: &str) -> Vec<MatchSpan> {
    let index = FileIndex::from_raw(raw);
    let results = index.search(query, 1);
    assert_eq!(results.len(), 1, "{query} matched {raw:?}");
    results[0].matched_spans.clone()
}

fn span(byte_start: usize, byte_end: usize) -> MatchSpan {
    MatchSpan { byte_start, byte_end }
}

#[test]
fn score_comparison_ranks_tiers_before_alignment_quality_and_position() {
    let base = MatchScore {
        exact_fit: false,
        name_fit: false,
        quality: 10,
        first_position: 5,
    };
    let exact = MatchScore {
        exact_fit: true,
        quality: 0,
        ..base
    };
    let name_match = MatchScore {
        name_fit: true,
        quality: 0,
        ..base
    };
    let stronger = MatchScore {
        quality: 11,
        first_position: 9,
        ..base
    };
    let earlier = MatchScore {
        first_position: 4,
        ..base
    };

    assert!(exact > name_match);
    assert!(name_match > stronger);
    assert!(stronger > earlier);
    assert!(earlier > base);
    assert_eq!(base.cmp(&base), Ordering::Equal);
}

#[test]
fn a_contiguous_name_prefix_ranks_above_letters_scattered_across_word_breaks() {
    let index = FileIndex::from_raw(
        "spikes/noisy/clusters-a.toml\n\
         spikes/noisy/results/conn-storm-pro-activity.csv\n\
         spikes/noisy/results/conn-storm-free-activity.csv\n\
         STATUS.md\n\
         contracts/fixtures/stats_response.json\n",
    );

    let ranked = ranked_order(&index, "stat");

    assert_eq!(ranked.len(), 5);
    assert_eq!(ranked[..2], ["STATUS.md", "contracts/fixtures/stats_response.json"]);
}

#[test]
fn a_whole_word_inside_a_name_ranks_above_scattered_letters() {
    assert_eq!(
        first_path("scripts/test-matrix.ts\nsrc/test-stat.zig\n", "stat"),
        "src/test-stat.zig"
    );
    assert_eq!(
        first_path(
            "src/ui/inline_dex_view.zig\nsrc/core/workspace/file_index.zig\n",
            "index"
        ),
        "src/core/workspace/file_index.zig"
    );
}

#[test]
fn a_query_equal_to_a_file_name_before_an_extension_is_an_exact_match() {
    assert_eq!(
        first_path(
            "bench/file_index_bench.zig\nsrc/core/workspace/file_index.zig\n",
            "file_index"
        ),
        "src/core/workspace/file_index.zig"
    );
}

#[test]
fn a_match_across_the_files_folder_and_its_name_ranks_above_letters_scattered_through_a_name() {
    assert_eq!(
        first_path("packages/vercel-error.ts\ndocs/vercel-json/clean-urls.mdx\n", "vercle"),
        "docs/vercel-json/clean-urls.mdx"
    );
}

#[test]
fn a_name_match_beats_a_match_of_the_same_shape_through_the_folder() {
    assert_eq!(
        first_path("src/ab/cd.ts\nsrc/x/ab-cd.ts\n", "abcd"),
        "src/x/ab-cd.ts",
        "without the name bonus the folder match scores two points higher"
    );
}

#[test]
fn a_match_that_ends_in_a_folder_ranks_below_every_name_match() {
    assert_eq!(
        first_path("src/components/card.tsx\nsrc/use-comparison.ts\n", "comp"),
        "src/use-comparison.ts"
    );
}

#[test]
fn a_match_may_start_in_the_files_own_folder_but_not_further_up() {
    let index = FileIndex::from_raw("ab/x/cd.ts\nzz/x-a-b-c-d.ts\n");

    assert_eq!(
        ranked_order(&index, "abcd"),
        ["zz/x-a-b-c-d.ts", "ab/x/cd.ts"],
        "crossing from a grandparent ranks as a folder match below a scattered name match"
    );
}

#[test]
fn highlights_of_a_folder_and_name_match_cover_both_parts() {
    assert_eq!(
        only_spans("docs/vercel-json/clean-urls.mdx\n", "vercle"),
        [span(5, 8), span(17, 20)]
    );
}

#[test]
fn highlights_mark_the_placement_that_was_scored() {
    let index = FileIndex::from_raw("src/test-stat.zig\nSTATUS.md\n");

    let results = index.search("stat", 4);

    assert_eq!(results.len(), 2);
    for result in &results {
        let start = if result.path == "STATUS.md" { 0 } else { 9 };
        assert_eq!(result.matched_spans, [span(start, start + 4)], "{}", result.path);
    }
}

#[derive(Debug, Default)]
struct BruteForce {
    best: Option<Alignment>,
    crossing_peak: Option<i32>,
}

fn brute_force_visit(
    text: &AlignText<'_, u8>,
    range: AlignRange,
    query: &[u8],
    positions: &mut Vec<usize>,
    result: &mut BruteForce,
) {
    if positions.len() == query.len() {
        if positions[query.len() - 1] < range.end_min {
            return;
        }
        let alignment = score_alignment(text, range.start, positions);
        if positions[0] < range.end_min {
            result.crossing_peak = Some(
                result
                    .crossing_peak
                    .map_or(alignment.quality, |peak| peak.max(alignment.quality)),
            );
        }
        let improves = result.best.is_none_or(|current| {
            alignment.quality > current.quality
                || (alignment.quality == current.quality && alignment.first_position < current.first_position)
        });
        if improves {
            result.best = Some(alignment);
        }
        return;
    }
    let from = positions.last().map_or(range.start, |last| last + 1);
    for position in from..text.symbols.len() {
        if text.symbols[position] != query[positions.len()] {
            continue;
        }
        positions.push(position);
        brute_force_visit(text, range, query, positions, result);
        positions.pop();
    }
}

fn spelled(alphabet: &[u8], mut code: usize, length: usize) -> Vec<u8> {
    (0..length)
        .map(|_| {
            let byte = alphabet[code % alphabet.len()];
            code /= alphabet.len();
            byte
        })
        .collect()
}

#[test]
fn the_best_alignment_equals_a_brute_force_search_over_a_small_alphabet() {
    let alphabet = b"aAb/-1";
    let query_alphabet = b"ab/-1";
    let mut scratch = AlignScratch::default();
    let mut checked = 0;

    for text_len in 1..=4 {
        for text_code in 0..alphabet.len().pow(text_len) {
            let path = String::from_utf8(spelled(alphabet, text_code, text_len as usize)).unwrap();
            let lower = path.to_ascii_lowercase();
            let name_start = path.rfind('/').map_or(0, |slash| slash + 1);
            let text = AlignText {
                symbols: lower.as_bytes(),
                path: &path,
                byte_offsets: None,
                name_start,
            };
            let ranges = [
                AlignRange::from(0),
                AlignRange::from(name_start),
                AlignRange {
                    start: 0,
                    end_min: name_start,
                },
            ];
            for range in ranges {
                for query_len in 1..=3 {
                    for query_code in 0..query_alphabet.len().pow(query_len) {
                        let query = spelled(query_alphabet, query_code, query_len as usize);
                        let mut brute = BruteForce::default();
                        brute_force_visit(&text, range, &query, &mut Vec::new(), &mut brute);
                        checked += 1;

                        if let Some(peak) = brute.crossing_peak {
                            assert!(peak <= max_crossing_quality(&query), "{query:?} crossing in {path:?}");
                        }
                        let actual = align_best(&text, range, &query, &mut scratch);
                        assert_eq!(actual, brute.best, "{query:?} in {path:?} over {range:?}");
                        let Some(actual) = actual else {
                            continue;
                        };
                        let placed = &scratch.positions;
                        assert!(placed[query.len() - 1] >= range.end_min);
                        assert_eq!(score_alignment(&text, range.start, placed).quality, actual.quality);
                        for (position, wanted) in placed.iter().zip(&query) {
                            assert_eq!(lower.as_bytes()[*position], *wanted);
                        }
                    }
                }
            }
        }
    }
    assert!(checked > 600_000, "checked {checked}");
}

#[test]
fn alignment_scores_the_greedy_placement_beyond_the_cell_budget() {
    let path = "a".repeat(2000);
    let query = vec![b'a'; 100];
    let text = AlignText {
        symbols: path.as_bytes(),
        path: &path,
        byte_offsets: None,
        name_start: 0,
    };
    let mut scratch = AlignScratch::default();

    let alignment = align_best(&text, AlignRange::from(0), &query, &mut scratch).expect("a placement");

    assert_eq!(scratch.positions, (0..100).collect::<Vec<_>>());
    assert_eq!(alignment, score_alignment(&text, 0, &(0..100).collect::<Vec<_>>()));
}

#[test]
fn a_query_too_long_for_the_cell_budget_is_ranked_and_underlined_greedily() {
    let path = format!("docs/{}", "ab".repeat(1000));
    let index = FileIndex::from_raw(&format!("{path}\nsrc/other.txt\n"));
    let query = "a".repeat(600);

    let results = index.search(&query, 4);

    assert_eq!(paths(&results), [path.as_str()]);
    let underlined: usize = results[0]
        .matched_spans
        .iter()
        .map(|span| span.byte_end - span.byte_start)
        .sum();
    assert_eq!(underlined, 600);
    assert_eq!(results[0].matched_spans[0], span(5, 6));
    assert_eq!(results[0].matched_spans[599], span(1203, 1204));
}

fn expect_pruned_ranking_matches_full_scoring(raw: &str, query: &str) -> String {
    let index = FileIndex::from_raw(raw);
    let mut scratch = AlignScratch::default();
    let mut scored: Vec<Ranked<'_>> = raw
        .lines()
        .filter(|path| !path.is_empty())
        .enumerate()
        .filter_map(|(position, path)| {
            let basename_start = path.rfind('/').map_or(0, |slash| slash + 1);
            let score = score_ascii(
                path,
                &path.to_ascii_lowercase(),
                basename_start,
                query.as_bytes(),
                &mut scratch,
                Needed::ALL,
            )?;
            Some(Ranked { score, path, position })
        })
        .collect();
    scored.sort_unstable_by(|left, right| right.cmp(left));
    scored.truncate(MAX_SEARCH_RESULTS);

    assert_eq!(
        ranked_order(&index, query),
        scored.iter().map(|ranked| ranked.path.to_owned()).collect::<Vec<_>>()
    );
    scored[0].path.to_owned()
}

#[test]
fn pruned_ranking_keeps_the_results_of_scoring_every_path() {
    let mut raw = String::new();
    for number in 0..12 {
        raw.push_str(&format!("src/tools/alpha/tango/x{number}.zig\n"));
    }
    for number in 0..80 {
        raw.push_str(&format!("pkg/{number}/st-at{number}.zig\n"));
    }
    for number in 0..70 {
        raw.push_str(&format!("src/tools/alpha/tango/y{number}.zig\n"));
    }
    raw.push_str("docs/stat.md\nstat\nsrc/STATUS.md\n");

    assert_eq!(expect_pruned_ranking_matches_full_scoring(&raw, "stat"), "stat");

    let mut folders = String::new();
    for number in 0..70 {
        folders.push_str(&format!("src/tools/alpha/tango/x{number}.zig\n"));
    }
    for number in 0..10 {
        folders.push_str(&format!("pkg/{number}/st-at{number}.zig\n"));
    }
    for number in 0..70 {
        folders.push_str(&format!("stat/x{number}/y.zig\n"));
    }
    expect_pruned_ranking_matches_full_scoring(&folders, "stat");
}

#[test]
fn pruned_ranking_keeps_short_queries_over_crowded_names() {
    let mut raw = String::new();
    for number in 0..90 {
        raw.push_str(&format!("pkg/{}/st{number}.zig\n", number % 7));
    }
    for number in 0..40 {
        raw.push_str(&format!("deep/nested/folder/{number}/stage{number}.md\n"));
    }
    for number in 0..30 {
        raw.push_str(&format!("a/sx{number}.ts\nb/ts{number}.ts\n"));
    }
    raw.push_str("zz/st.md\nq/s\nst\nx/s.zig\npkg/0/st0.zig\nw/st1.zi\n");

    expect_pruned_ranking_matches_full_scoring(&raw, "s");
    assert_eq!(expect_pruned_ranking_matches_full_scoring(&raw, "st"), "st");
}

#[test]
fn pruned_ranking_keeps_exact_matches_once_the_kept_results_are_all_exact() {
    let mut raw = String::new();
    for number in 0..70 {
        raw.push_str(&format!("service/{number}/main.zig\n"));
    }
    for number in 0..30 {
        raw.push_str(&format!("x/mainframe{number}.zig\n"));
    }
    raw.push_str("src/main.zig\nmain.zig\n");

    assert_eq!(expect_pruned_ranking_matches_full_scoring(&raw, "main"), "main.zig");
}

#[test]
fn pruned_ranking_keeps_folder_and_name_matches() {
    let mut raw = String::new();
    for number in 0..40 {
        raw.push_str(&format!("pkg/{number}/vercel-error{number}.ts\n"));
    }
    for number in 0..30 {
        raw.push_str(&format!("docs/{number}/vercel-json/clean{number}.mdx\n"));
    }
    for number in 0..30 {
        raw.push_str(&format!("vercel/cle/x{number}/z.md\n"));
    }
    for number in 0..20 {
        raw.push_str(&format!("v/e/r/c/l/e{number}.txt\n"));
    }
    let without_perfect_names = raw.len();
    for number in 0..70 {
        raw.push_str(&format!("lib/{number}/vercle{number}.ts\n"));
    }
    raw.push_str("apps/vercle.ts\n");

    assert_eq!(
        expect_pruned_ranking_matches_full_scoring(&raw, "vercle"),
        "apps/vercle.ts"
    );
    expect_pruned_ranking_matches_full_scoring(&raw[..without_perfect_names], "vercle");
}

#[test]
fn a_path_scores_and_underlines_alike_whether_read_as_bytes_or_as_folded_characters() {
    let raw = "spikes/noisy/clusters-a.toml\nspikes/noisy/results/conn-storm-pro-activity.csv\n\
               STATUS.md\ncontracts/fixtures/stats_response.json\nsrc/test-stat.zig\n\
               scripts/test-matrix.ts\nsrc/core/workspace/file_index.zig\n\
               bench/file_index_bench.zig\ndocs/vercel-json/clean-urls.mdx\n\
               packages/vercel-error.ts\nsrc/ab/cd.ts\nsrc/x/ab-cd.ts\nab/x/cd.ts\n\
               zz/x-a-b-c-d.ts\nsrc/components/card.tsx\nsrc/use-comparison.ts\n\
               misc/scattered/memo.zig\nsrc/core/main.zig\na/x/b\nx/a/b\nsrc/myCamelCase2.ts\n";
    let queries = [
        "stat",
        "index",
        "file_index",
        "vercle",
        "scm",
        "ab",
        "abcd",
        "comp",
        "s",
        "ST",
        "src/main",
        "cc2",
        "a/b",
        "x",
    ];
    let index = FileIndex::from_raw(raw);
    let mut scratch = AlignScratch::default();
    let mut folded = FoldedPath::default();

    for query in queries {
        let prepared = PreparedQuery::new(query);
        let ascii = prepared.ascii.as_deref().expect("an ASCII query");
        let mut by_folding = Vec::new();
        for (position, path) in raw.lines().enumerate() {
            let basename_start = path.rfind('/').map_or(0, |slash| slash + 1);
            folded.decode(path, basename_start);
            let as_bytes = score_ascii(
                path,
                &path.to_ascii_lowercase(),
                basename_start,
                ascii,
                &mut scratch,
                Needed::ALL,
            );
            let as_folded = folded.score(path, &prepared.folded, &mut scratch, Needed::ALL);
            assert_eq!(as_bytes, as_folded, "{query} in {path}");
            if let Some(score) = as_folded {
                by_folding.push(Ranked { score, path, position });
            }
        }
        by_folding.sort_unstable_by(|left, right| right.cmp(left));

        let results = index.search(query, MAX_SEARCH_RESULTS);
        assert_eq!(
            paths(&results),
            by_folding.iter().map(|ranked| ranked.path).collect::<Vec<_>>(),
            "{query}"
        );
    }
}

#[test]
fn a_name_query_ranks_and_underlines_names_the_way_the_index_does() {
    let names = [
        "Desktop",
        "desktop-tools",
        "myDesktop",
        "Desk top",
        "dusk-top",
        "Ärger-file.txt",
        "Kelvin",
        "cafe\u{301}.txt",
    ];
    let candidates: Vec<Candidate<'_>> = names.iter().map(|name| file(name)).collect();
    let index = FileIndex::from_candidates(&candidates);

    for query in ["ktop", "dsktp", "desk", "ärf", "klv", "ce", "nomatch"] {
        let matcher = NameQuery::new(query).expect("a short query");
        let mut ranked: Vec<(&str, NameQueryScore)> = names
            .iter()
            .filter_map(|name| Some((*name, matcher.score(name)?)))
            .collect();
        ranked.sort_by(|(left, left_score), (right, right_score)| {
            if matcher.better(*left_score, left, *right_score, right) {
                Ordering::Less
            } else if matcher.better(*right_score, right, *left_score, left) {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        });

        let results = index.search(query, names.len());

        assert_eq!(
            paths(&results),
            ranked.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            "{query}"
        );
        for result in &results {
            assert_eq!(
                result.matched_spans,
                matcher.match_spans(result.path),
                "{query} in {}",
                result.path
            );
        }
    }
}
