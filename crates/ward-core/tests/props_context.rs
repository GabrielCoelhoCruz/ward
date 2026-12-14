//! Property tests (tear-pbt) for file-change diffs: the rail allows an edit only once it showed
//! every changed line, so a real change must never diff to nothing.

use tear_pbt::prelude::*;
use ward_core::context::{DiffLine, diff};

fn text() -> Gen<String> {
    gens::vec(gens::constant_from(vec!["a", "b", " ", "\n", "\r", "\r\n", "\t"]), 0..=8).map(|p| p.concat())
}

#[tear_pbt::test(runs = 3000)]
fn a_change_of_any_text_has_a_changed_line_and_no_change_has_none() {
    property(gens::tuple((text(), text())), |cx, (old, new)| {
        let lines = diff(&old, &new);
        let changed = lines.iter().filter(|l| matches!(l, DiffLine::Add(_) | DiffLine::Del(_))).count();
        cx.collect(if old == new { "same" } else { "changed" });
        if old == new {
            prop_assert!(lines.is_empty(), "{old:?} diffs to {lines:?}");
        } else {
            prop_assert!(changed > 0, "{old:?} -> {new:?} has no changed line");
        }
    })
    .check();
}
