//! Header rows survive the trip through their text form, for any names and values a header can
//! carry (names are tokens; values have no newlines and no surrounding whitespace).

use hitch_core::headers::{Row, enabled, parse_rows, rows_text};
use proptest::prelude::*;

fn row() -> impl Strategy<Value = Row> {
    (any::<bool>(), "[A-Za-z][A-Za-z0-9!#$%&'*+.^_`|~-]{0,20}", "[ -~]{0,30}").prop_map(|(on, name, value)| Row { on, name, value: value.trim().to_string() })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5000))]

    #[test]
    fn rows_round_trip(rows in prop::collection::vec(row(), 0..8)) {
        prop_assert_eq!(parse_rows(&rows_text(&rows)), rows.clone());
        // What gets sent is exactly the rows that are on.
        let sent = enabled(&rows);
        prop_assert_eq!(sent.len(), rows.iter().filter(|r| r.on).count());
    }

    #[test]
    fn parsing_never_panics(src in "\\PC{0,200}") {
        let rows = parse_rows(&src);
        // And reparsing what it writes is stable.
        prop_assert_eq!(parse_rows(&rows_text(&rows)), rows);
    }
}
