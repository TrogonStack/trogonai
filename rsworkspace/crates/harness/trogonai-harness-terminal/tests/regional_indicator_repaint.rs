//! Regional indicators retain their cells across incremental repainting.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_harness_terminal::engine::Grid;

#[test]
fn regional_indicators_repaint_across_wraps_and_read_boundaries() {
    for cols in 1..=12 {
        for rows in 1..=3 {
            for text in ["A🇺🇸B", "🇺🇸🇨🇦X", "A🇺🇸🇨", "🇺X🇸Y"] {
                for split in 0..=text.len() {
                    let mut previous = Grid::new(cols, rows).unwrap();
                    previous
                        .feed(&text.as_bytes()[..split])
                        .expect("bounded repaint fixture feeds successfully");
                    let mut next = previous.clone();
                    next.feed(&text.as_bytes()[split..])
                        .expect("bounded repaint fixture feeds successfully");
                    let mut actual = Grid::new(cols, rows).unwrap();
                    let mut output = String::new();
                    actual.diff_to(&previous, &mut output);
                    actual
                        .feed(output.as_bytes())
                        .expect("bounded repaint fixture feeds successfully");
                    output.clear();
                    previous.diff_to(&next, &mut output);
                    actual
                        .feed(output.as_bytes())
                        .expect("bounded repaint fixture feeds successfully");
                    assert_eq!(
                        actual.render_snapshot().unwrap().cells(),
                        next.render_snapshot().unwrap().cells(),
                        "cols={cols} rows={rows} text={text:?} split={split}"
                    );
                }
            }
        }
    }
}

#[test]
fn repainting_over_shifted_regional_indicators_preserves_cells() {
    for cols in 3..=12 {
        for prefix in ["A🇺🇸B", "🇺🇸🇨🇦", "A🇺🇸🇨"] {
            for tail in ["\r🇺🇸B ", "\x1b[1;1H 🇨🇦", "\x1b[1;2HX", "\r🇨🇺🇸"] {
                let mut previous = Grid::new(cols, 3).unwrap();
                previous
                    .feed(prefix.as_bytes())
                    .expect("bounded repaint fixture feeds successfully");
                let mut next = previous.clone();
                next.feed(tail.as_bytes())
                    .expect("bounded repaint fixture feeds successfully");
                let mut actual = Grid::new(cols, 3).unwrap();
                let mut output = String::new();
                actual.diff_to(&previous, &mut output);
                actual
                    .feed(output.as_bytes())
                    .expect("bounded repaint fixture feeds successfully");
                output.clear();
                previous.diff_to(&next, &mut output);
                actual
                    .feed(output.as_bytes())
                    .expect("bounded repaint fixture feeds successfully");
                assert_eq!(
                    actual.render_snapshot().unwrap().cells(),
                    next.render_snapshot().unwrap().cells(),
                    "cols={cols} prefix={prefix:?} tail={tail:?}"
                );
            }
        }
    }
}
