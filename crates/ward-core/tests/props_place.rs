//! Property tests (tear-pbt) for the folder name under each row: it fits, and two rows in
//! different folders never read the same.

use tear_pbt::prelude::*;
use ward_core::{PLACE_CHARS, place_name, place_name_among, place_names};

/// A path from a few folder names, so names repeat across paths.
fn path() -> Gen<String> {
    let folder = gens::constant_from(vec!["api", "web", "worktrees", "ward", "review-landing-f0a82ae4f9e250dd", "a-very-long-project-name-that-goes-on", "ação", "日本語のフォルダ", "x", "t3-2ac4ebb2-fdfe75e683e492cc", "t3-2ac4ebb2-0123456789abcdef", "t3-9f1c0d22-fdfe75e683e492cc", "t3-2ac4ebb2", "t3"]);
    gens::vec(folder, 0..=5).map(|f| format!("/{}", f.join("/")))
}

#[tear_pbt::test(runs = 1000)]
fn a_place_name_fits_its_width() {
    property(gens::one_of([path(), gens::string().max_len(60)]), |_cx, p| {
        let name = place_name(&p);
        prop_assert!(name.chars().count() <= PLACE_CHARS, "{p:?} -> {name:?}");
    })
    .check();
}

#[tear_pbt::test(runs = 1000)]
fn two_rows_in_different_folders_read_differently() {
    property(gens::tuple((path(), path())), |_cx, (a, b)| {
        fn norm(p: &str) -> Vec<&str> { p.split('/').filter(|f| !f.is_empty()).collect() }
        assume!(norm(&a) != norm(&b));
        let (na, nb) = (place_name_among(&a, [a.as_str(), b.as_str()]), place_name_among(&b, [a.as_str(), b.as_str()]));
        prop_assert_ne!(na, nb, "{a} and {b}");
    })
    .check();
}

/// Naming a list's folders at once gives each the name it gets on its own.
#[tear_pbt::test(runs = 1000)]
fn naming_all_rows_at_once_gives_the_names_each_gets_alone() {
    // A path as a feed may spell it: a trailing or a doubled slash is the same folder.
    let spelled = gens::tuple((path(), gens::constant_from(vec!["", "/", "//"]))).map(|(p, end)| format!("{p}{end}"));
    property(gens::vec(spelled, 0..=12), |_cx, paths| {
        let alone: Vec<String> = paths.iter().map(|p| place_name_among(p, paths.iter().map(String::as_str))).collect();
        prop_assert_eq!(place_names(&paths), alone, "{paths:?}");
    })
    .check();
}

/// Two worktrees of one repo read as the repo and the worktree's short name, without the hash
/// that follows it.
#[test]
fn two_worktrees_of_one_repo_read_short_and_apart() {
    let a = "/Users/me/.t3/worktrees/ward/t3-2ac4ebb2-fdfe75e683e492cc";
    let b = "/Users/me/.t3/worktrees/ward/t3-9f1c0d22-0123456789abcdef";
    assert_eq!(place_name_among(a, [a, b]), "ward/t3-2ac4ebb2");
    assert_eq!(place_name_among(b, [a, b]), "ward/t3-9f1c0d22");
    // The short names collide: the hash is all that tells them apart, so it stays.
    let c = "/Users/me/.t3/worktrees/ward/t3-2ac4ebb2-0123456789abcdef";
    assert_eq!(place_name_among(a, [a, c]), "ward/t3-2ac4ebb2-fdfe75e683e492cc");
}
