use super::*;

fn render(contents: &str, window: LineWindow) -> String {
    Excerpt::render("a.txt", FileSnapshot::whole(contents), window, ReadLimits::DEFAULT).into_text()
}

#[test]
fn a_file_the_model_sees_whole_carries_no_notice() {
    let excerpt = Excerpt::render(
        "a.txt",
        FileSnapshot::whole("one\ntwo\n"),
        LineWindow::first_page(),
        ReadLimits::DEFAULT,
    );
    assert_eq!(
        excerpt.as_str(),
        "<path>a.txt</path>\n<content>\n1: one\n2: two\n</content>"
    );
    assert!(excerpt.covers_whole_file());
}

#[test]
fn a_window_that_stops_short_says_how_much_it_left() {
    let contents = (1..=5).map(|n| format!("line{n}\n")).collect::<String>();
    let window = LineWindow::new(Some(2), Some(2)).expect("a positive window");
    let excerpt = Excerpt::render("a.txt", FileSnapshot::whole(&contents), window, ReadLimits::DEFAULT);
    assert!(excerpt.as_str().contains("2: line2\n3: line3\n"));
    assert!(
        excerpt
            .as_str()
            .contains("... [showing 2 of 5 lines; use start_line/line_count to read more.]\n")
    );
    assert!(!excerpt.covers_whole_file());
}

#[test]
fn a_line_number_is_set_off_by_a_colon_that_no_line_of_the_file_carries() {
    let contents = (1..=11).map(|n| format!("\tline{n}\n")).collect::<String>();
    let text = render(&contents, LineWindow::first_page());
    assert!(text.contains("\n8: \tline8\n"), "{text}");
    assert!(text.contains("\n10: \tline10\n"), "{text}");
}

#[test]
fn a_window_beginning_past_the_end_says_where_the_end_is() {
    let text = render("one\ntwo\n", LineWindow::new(Some(9), None).expect("positive"));
    assert!(
        text.contains("... [start_line 9 is beyond end of file; total lines 2]\n"),
        "{text}"
    );
    assert!(
        !text.contains("showing 0 of"),
        "nothing was shown, so there is nothing to say was shortened: {text}"
    );
}

#[test]
fn an_empty_file_is_shown_whole_rather_than_reported_as_missing_lines() {
    let excerpt = Excerpt::render(
        "a.txt",
        FileSnapshot::whole(""),
        LineWindow::first_page(),
        ReadLimits::DEFAULT,
    );
    assert_eq!(excerpt.as_str(), "<path>a.txt</path>\n<content>\n</content>");
    assert!(excerpt.covers_whole_file());
}

#[test]
fn a_line_too_long_to_show_is_clipped_and_marked_as_clipped() {
    let limits = ReadLimits {
        max_line_length: 4,
        ..ReadLimits::DEFAULT
    };
    let excerpt = Excerpt::render(
        "a.txt",
        FileSnapshot::whole("abcdefgh\n"),
        LineWindow::first_page(),
        limits,
    );
    assert!(
        excerpt.as_str().contains("1: abcd... (line truncated)\n"),
        "{}",
        excerpt.as_str()
    );
    assert!(
        !excerpt.covers_whole_file(),
        "every line was shown but not all of one of them"
    );
}

#[test]
fn clipping_a_line_never_splits_a_character() {
    let limits = ReadLimits {
        max_line_length: 5,
        ..ReadLimits::DEFAULT
    };
    let excerpt = Excerpt::render("a.txt", FileSnapshot::whole("🙂🙂\n"), LineWindow::first_page(), limits);
    assert!(
        excerpt.as_str().contains("1: 🙂... (line truncated)\n"),
        "{}",
        excerpt.as_str()
    );
}

#[test]
fn a_carriage_return_survives_into_what_the_model_reads() {
    let text = render("one\r\ntwo\r\n", LineWindow::first_page());
    assert!(text.contains("1: one\r\n"), "{text:?}");
}

#[test]
fn lines_that_are_each_small_still_stop_at_the_byte_ceiling() {
    let contents = (1..=100).map(|n| format!("line{n}\n")).collect::<String>();
    let limits = ReadLimits {
        max_output_bytes: 40,
        ..ReadLimits::DEFAULT
    };
    let excerpt = Excerpt::render(
        "a.txt",
        FileSnapshot::whole(&contents),
        LineWindow::first_page(),
        limits,
    );
    assert!(!excerpt.covers_whole_file());
    assert!(
        excerpt.as_str().contains("of 100 lines"),
        "the total is counted past where the window stopped: {}",
        excerpt.as_str()
    );
}

#[test]
fn asking_for_no_lines_at_all_is_refused_rather_than_answered_with_nothing() {
    assert_eq!(
        LineWindow::new(Some(0), None).unwrap_err().to_string(),
        "read_file field \"start_line\" must be a positive integer"
    );
    assert_eq!(
        LineWindow::new(None, Some(0)).unwrap_err().to_string(),
        "read_file field \"line_count\" must be a positive integer"
    );
}

#[test]
fn asking_for_more_lines_than_a_read_may_return_is_lowered_not_refused() {
    let window = LineWindow::new(None, Some(10_000)).expect("a positive count");
    assert_eq!(window.line_count(), LineWindow::MAX_LINE_COUNT);
}

#[test]
fn a_snapshot_cut_off_before_the_end_says_its_line_count_is_a_floor() {
    let contents = (1..=5).map(|n| format!("line{n}\n")).collect::<String>();

    let excerpt = Excerpt::render(
        "a.txt",
        FileSnapshot::capped(&contents),
        LineWindow::first_page(),
        ReadLimits::DEFAULT,
    );

    assert!(
        excerpt
            .as_str()
            .contains("... [showing 5 of at least 5 lines; file snapshot was capped before EOF.]\n"),
        "every line of the snapshot was shown, and the snapshot was not the file: {}",
        excerpt.as_str()
    );
    assert_eq!(excerpt.coverage(), ReadCoverage::Partial);
    assert!(!excerpt.covers_whole_file());
}

#[test]
fn a_digest_of_the_whole_file_survives_a_window_that_showed_part_of_it() {
    let contents = (1..=5).map(|n| format!("line{n}\n")).collect::<String>();
    let window = LineWindow::new(Some(2), Some(2)).expect("a positive window");

    let excerpt = Excerpt::render("a.txt", FileSnapshot::whole(&contents), window, ReadLimits::DEFAULT);

    assert_eq!(excerpt.coverage(), ReadCoverage::FileHashed);
    assert!(
        excerpt.coverage().covers_file(),
        "an overwrite is checked against the digest, and the digest is of the whole file"
    );
}
