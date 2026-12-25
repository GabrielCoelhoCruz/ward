//! Every integration test of ward-core, as one program: 29 separate ones took most of CI's time to
//! build. A new file in this folder needs a line here.

mod audit_v2;
mod board;
mod capy;
mod checkpoint;
mod claude;
mod claude_hook;
mod codex_hook;
mod control;
mod demo;
mod opencode;
mod policy;
mod polish;
mod pre_tool;
mod problems;
mod props_audit;
mod props_board;
mod props_checkpoint;
mod props_context;
mod props_feeds;
mod props_firewall;
mod props_hooks;
mod props_place;
mod props_policy;
mod props_risk;
mod review;
mod rex;
mod risk;
mod runner;
mod t3;

#[path = "support/history.rs"]
mod history;
mod support;

/// Cargo runs only what this file names, so a file left out would never run.
#[test]
fn every_test_file_in_this_folder_runs() {
    let listed = include_str!("all.rs");
    for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if let Some(module) = name.strip_suffix(".rs").filter(|m| *m != "all") {
            assert!(listed.lines().any(|l| l == format!("mod {module};")), "tests/{name} never runs: add `mod {module};` to tests/all.rs");
        }
    }
}
