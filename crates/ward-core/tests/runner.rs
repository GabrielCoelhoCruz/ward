//! `ward run claude|codex`: one session under ward with no edit to the user's own settings.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use ward_core::runner::{self, EphemeralWorkspace, RunArgs, RunPlan, RunTarget};

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

fn env<'a>(plan: &'a RunPlan, name: &str) -> Option<&'a str> {
    plan.env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn file(plan: &RunPlan, path: &Path) -> Value {
    let (_, text) = plan.temp_files.iter().find(|(p, _)| p == path).unwrap_or_else(|| panic!("no temp file {}: {:?}", path.display(), plan.temp_files));
    serde_json::from_str(text).expect("the temp file is JSON")
}

/// A fresh folder under the system temp dir, removed when dropped.
struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ward-runner-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---- parse_run_args ----

#[test]
fn run_takes_the_target_and_passes_every_later_arg_verbatim() {
    let run = runner::parse_run_args(&["claude", "--dangerously-skip-permissions", "-p", "fix the build"]).unwrap();
    assert_eq!(run, RunArgs { target: RunTarget::Claude, strict: false, args: strings(&["--dangerously-skip-permissions", "-p", "fix the build"]) });
    assert_eq!(run.mode(), None, "no --strict leaves the mode to the policy files");

    let run = runner::parse_run_args(&["codex"]).unwrap();
    assert_eq!(run, RunArgs { target: RunTarget::Codex, strict: false, args: vec![] });
}

#[test]
fn strict_before_the_target_is_wards_and_after_it_is_the_agents() {
    let run = runner::parse_run_args(&["--strict", "codex", "--strict"]).unwrap();
    assert_eq!(run, RunArgs { target: RunTarget::Codex, strict: true, args: strings(&["--strict"]) });
    assert_eq!(run.mode(), Some("strict"));
}

#[test]
fn a_double_dash_ends_wards_flags_or_separates_the_agents_args_once() {
    assert_eq!(runner::parse_run_args(&["--strict", "--", "claude", "-p"]).unwrap().args, strings(&["-p"]));
    // Right after the target, `--` is the separator and is dropped; a later one is the agent's.
    assert_eq!(runner::parse_run_args(&["claude", "--", "-p", "--", "x"]).unwrap().args, strings(&["-p", "--", "x"]));
    assert_eq!(runner::parse_run_args(&["claude", "-p", "--"]).unwrap().args, strings(&["-p", "--"]));
}

#[test]
fn a_missing_or_unknown_target_or_flag_is_a_usage_error() {
    let missing = runner::parse_run_args(&[]).unwrap_err();
    assert!(missing.contains("usage: ward run [--strict] claude|codex [args...]"), "{missing}");
    let only_flag = runner::parse_run_args(&["--strict"]).unwrap_err();
    assert!(only_flag.contains("usage:"), "{only_flag}");
    let unknown = runner::parse_run_args(&["opencode", "-p"]).unwrap_err();
    assert!(unknown.starts_with("ward run: unknown agent `opencode`"), "{unknown}");
    assert!(unknown.contains("usage:"), "{unknown}");
    let flag = runner::parse_run_args(&["--yolo", "claude"]).unwrap_err();
    assert!(flag.starts_with("ward run: unknown option `--yolo`"), "{flag}");
}

// ---- plan_claude_run ----

const WARD: &str = "/usr/local/bin/ward";

#[test]
fn claude_runs_with_a_temp_settings_file_that_holds_both_hooks() {
    let scratch = Path::new("/tmp/ward-run-1");
    let user = strings(&["--dangerously-skip-permissions", "-p", "hi"]);
    let plan = runner::plan_claude_run(Path::new(WARD), &user, scratch, None, None).unwrap();

    let settings = scratch.join("claude-settings.json");
    assert_eq!(plan.program, "claude");
    assert_eq!(plan.args, strings(&["--settings", "/tmp/ward-run-1/claude-settings.json", "--dangerously-skip-permissions", "-p", "hi"]));
    assert_eq!(plan.scratch_dir, scratch);
    assert_eq!(plan.temp_files.len(), 1);
    assert_eq!(
        file(&plan, &settings),
        json!({ "hooks": {
            "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "/usr/local/bin/ward hook claude --pre-tool", "timeout": 3600 }] }],
            "PermissionRequest": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "/usr/local/bin/ward hook claude", "timeout": 3600 }] }],
        } })
    );
    assert!(plan.temp_symlinks.is_empty());
}

#[test]
fn the_env_names_the_mode_marks_the_run_ephemeral_and_points_at_the_socket() {
    let plan = runner::plan_claude_run(Path::new(WARD), &[], Path::new("/tmp/s"), None, None).unwrap();
    assert_eq!(plan.env, vec![("WARD_EPHEMERAL".to_owned(), "1".to_owned())], "no --strict sets no mode, so a strict policy.toml stays strict");

    let plan = runner::plan_claude_run(Path::new(WARD), &[], Path::new("/tmp/s"), Some(Path::new("/tmp/rail.sock")), Some("strict")).unwrap();
    assert_eq!(env(&plan, "WARD_POLICY_MODE"), Some("strict"));
    assert_eq!(env(&plan, "WARD_CLAUDE_SOCKET"), Some("/tmp/rail.sock"));
}

#[test]
fn a_ward_path_with_spaces_is_quoted_in_the_hook_commands() {
    let ward = Path::new("/Applications/Ward.app/Contents/MacOS/my ward");
    let plan = runner::plan_claude_run(ward, &[], Path::new("/tmp/s"), None, None).unwrap();
    let settings = file(&plan, Path::new("/tmp/s/claude-settings.json"));
    assert_eq!(settings.pointer("/hooks/PreToolUse/0/hooks/0/command"), Some(&json!("'/Applications/Ward.app/Contents/MacOS/my ward' hook claude --pre-tool")));
    assert_eq!(settings.pointer("/hooks/PermissionRequest/0/hooks/0/command"), Some(&json!("'/Applications/Ward.app/Contents/MacOS/my ward' hook claude")));

    let quote = Path::new("/opt/it's/ward");
    let plan = runner::plan_claude_run(quote, &[], Path::new("/tmp/s"), None, None).unwrap();
    let settings = file(&plan, Path::new("/tmp/s/claude-settings.json"));
    assert_eq!(settings.pointer("/hooks/PermissionRequest/0/hooks/0/command"), Some(&json!("'/opt/it'\\''s/ward' hook claude")));
}

#[test]
fn the_users_own_settings_flag_is_merged_into_the_temp_file_not_passed_twice() {
    let inline = r#"{"model":"opus","hooks":{"PermissionRequest":[{"matcher":"Bash","hooks":[{"type":"command","command":"/bin/policy"}]}],"Stop":[]}}"#;
    let user = strings(&["-p", "hi", "--settings", inline, "--verbose"]);
    let plan = runner::plan_claude_run(Path::new(WARD), &user, Path::new("/tmp/s"), None, None).unwrap();
    assert_eq!(plan.args, strings(&["--settings", "/tmp/s/claude-settings.json", "-p", "hi", "--verbose"]));
    let settings = file(&plan, Path::new("/tmp/s/claude-settings.json"));
    assert_eq!(settings["model"], json!("opus"));
    assert_eq!(settings["hooks"]["Stop"], json!([]));
    let permission = settings["hooks"]["PermissionRequest"].as_array().unwrap();
    assert_eq!(permission.len(), 2, "the user's hook stays, then ward's: {permission:?}");
    assert_eq!(permission[0]["hooks"][0]["command"], json!("/bin/policy"));
    assert_eq!(permission[1]["hooks"][0]["command"], json!("/usr/local/bin/ward hook claude"));
    assert_eq!(settings["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
}

#[test]
fn a_settings_file_given_as_settings_equals_path_is_read_and_merged() {
    let tmp = Tmp::new("settings-file");
    let path = tmp.0.join("mine.json");
    std::fs::write(&path, r#"{"env":{"A":"1"}}"#).unwrap();
    let user = vec![format!("--settings={}", path.display()), "-p".to_owned()];
    let plan = runner::plan_claude_run(Path::new(WARD), &user, Path::new("/tmp/s"), None, None).unwrap();
    assert_eq!(plan.args, strings(&["--settings", "/tmp/s/claude-settings.json", "-p"]));
    let settings = file(&plan, Path::new("/tmp/s/claude-settings.json"));
    assert_eq!(settings["env"], json!({ "A": "1" }));
    assert!(settings.pointer("/hooks/PermissionRequest/0").is_some());
}

#[test]
fn settings_ward_cannot_read_or_merge_stop_the_run_with_the_reason() {
    let missing = runner::plan_claude_run(Path::new(WARD), &strings(&["--settings", "/nope/x.json"]), Path::new("/tmp/s"), None, None).unwrap_err();
    assert!(missing.starts_with("ward run: --settings /nope/x.json:"), "{missing}");
    let bad = runner::plan_claude_run(Path::new(WARD), &strings(&["--settings", "{not json"]), Path::new("/tmp/s"), None, None).unwrap_err();
    assert!(bad.contains("not valid JSON"), "{bad}");
    let list = runner::plan_claude_run(Path::new(WARD), &strings(&["--settings", r#"{"hooks":{"PreToolUse":{}}}"#]), Path::new("/tmp/s"), None, None).unwrap_err();
    assert!(list.contains("`hooks.PreToolUse` is not a list"), "{list}");
    let twice = runner::plan_claude_run(Path::new(WARD), &strings(&["--settings", "{}", "--settings", "{}"]), Path::new("/tmp/s"), None, None).unwrap_err();
    assert!(twice.contains("--settings once"), "{twice}");
    let empty = runner::plan_claude_run(Path::new(WARD), &strings(&["-p", "--settings"]), Path::new("/tmp/s"), None, None).unwrap_err();
    assert!(empty.contains("--settings needs a value"), "{empty}");
}

// ---- plan_codex_run ----

#[test]
fn codex_gets_its_own_codex_home_that_links_everything_but_hooks_json() {
    let real = Tmp::new("codex-real");
    for f in ["auth.json", "config.toml", "hooks.json"] {
        std::fs::write(real.0.join(f), "x").unwrap();
    }
    std::fs::create_dir(real.0.join("sessions")).unwrap();
    let scratch = Path::new("/tmp/ward-run-2");
    let user = strings(&["-s", "read-only", "fix it"]);
    let plan = runner::plan_codex_run(Path::new(WARD), &user, &real.0, scratch, Some(Path::new("/tmp/rail.sock")), None).unwrap();

    let home = scratch.join("codex-home");
    assert_eq!(plan.program, "codex");
    assert_eq!(plan.args, user, "Codex takes its args untouched");
    assert_eq!(env(&plan, "CODEX_HOME"), Some(home.to_str().unwrap()));
    assert_eq!(env(&plan, "WARD_POLICY_MODE"), None, "plain `ward run` leaves the mode to the policy files");
    assert_eq!(env(&plan, "WARD_EPHEMERAL"), Some("1"));
    assert_eq!(env(&plan, "WARD_CLAUDE_SOCKET"), Some("/tmp/rail.sock"));
    assert_eq!(
        plan.temp_symlinks,
        vec![
            (home.join("auth.json"), real.0.join("auth.json")),
            (home.join("config.toml"), real.0.join("config.toml")),
            (home.join("sessions"), real.0.join("sessions")),
        ]
    );
    let matcher = "^(Bash|apply_patch)$";
    assert_eq!(
        file(&plan, &home.join("hooks.json")),
        json!({ "hooks": {
            "PreToolUse": [{ "matcher": matcher, "hooks": [{ "type": "command", "command": "/usr/local/bin/ward hook codex --pre-tool", "timeout": 660 }] }],
            "PermissionRequest": [{ "matcher": matcher, "hooks": [{ "type": "command", "command": "/usr/local/bin/ward hook codex", "timeout": 660, "statusMessage": "Waiting for your answer in ward" }] }],
        } })
    );
}

#[test]
fn a_missing_real_codex_home_links_nothing_and_still_writes_the_hooks() {
    let plan = runner::plan_codex_run(Path::new(WARD), &[], Path::new("/nonexistent/.codex"), Path::new("/tmp/s"), None, Some("strict")).unwrap();
    assert!(plan.temp_symlinks.is_empty());
    assert_eq!(plan.temp_files.len(), 1);
    assert_eq!(plan.temp_files[0].0, Path::new("/tmp/s/codex-home/hooks.json"));
    assert_eq!(env(&plan, "WARD_POLICY_MODE"), Some("strict"));
    assert_eq!(env(&plan, "WARD_CLAUDE_SOCKET"), None);
}

// ---- EphemeralWorkspace and execute ----

fn plan_in(scratch: &Path) -> RunPlan {
    RunPlan {
        program: "true".to_owned(),
        args: vec![],
        env: vec![],
        temp_files: vec![(scratch.join("a/settings.json"), "{}".to_owned())],
        temp_symlinks: vec![],
        scratch_dir: scratch.to_path_buf(),
    }
}

#[test]
fn unique_scratch_dirs_differ_and_live_under_the_parent() {
    let a = runner::unique_scratch_dir(Path::new("/tmp"));
    let b = runner::unique_scratch_dir(Path::new("/tmp"));
    assert_ne!(a, b);
    assert_eq!(a.parent(), Some(Path::new("/tmp")));
    assert!(a.file_name().unwrap().to_str().unwrap().starts_with("ward-run-"));
}

#[test]
fn the_workspace_writes_files_and_links_then_removes_them_all_on_drop_and_spares_the_targets() {
    let tmp = Tmp::new("workspace");
    let real = tmp.0.join("real");
    std::fs::create_dir_all(real.join("sessions")).unwrap();
    std::fs::write(real.join("auth.json"), "secret").unwrap();
    std::fs::write(real.join("sessions/one.jsonl"), "turn").unwrap();
    let scratch = tmp.0.join("scratch");
    let plan = runner::plan_codex_run(Path::new(WARD), &[], &real, &scratch, None, None).unwrap();

    let ws = EphemeralWorkspace::materialize(&plan).unwrap();
    assert_eq!(ws.path(), scratch);
    let home = scratch.join("codex-home");
    assert!(std::fs::read_to_string(home.join("hooks.json")).unwrap().contains("hook codex"));
    assert_eq!(std::fs::read_to_string(home.join("auth.json")).unwrap(), "secret", "the link reads the real file");
    assert_eq!(std::fs::read_to_string(home.join("sessions/one.jsonl")).unwrap(), "turn", "the link reads the real folder");
    drop(ws);

    assert!(!scratch.exists(), "the scratch dir is gone");
    assert_eq!(std::fs::read_to_string(real.join("auth.json")).unwrap(), "secret", "the real file survives cleanup");
    assert_eq!(std::fs::read_to_string(real.join("sessions/one.jsonl")).unwrap(), "turn", "the real folder survives cleanup");
}

#[test]
fn a_link_whose_target_vanished_is_skipped() {
    let tmp = Tmp::new("vanished");
    let scratch = tmp.0.join("scratch");
    let mut plan = plan_in(&scratch);
    plan.temp_symlinks = vec![(scratch.join("gone"), tmp.0.join("not-there"))];
    let ws = EphemeralWorkspace::materialize(&plan).unwrap();
    assert!(std::fs::symlink_metadata(scratch.join("gone")).is_err());
    assert_eq!(std::fs::read_to_string(scratch.join("a/settings.json")).unwrap(), "{}");
    drop(ws);
    assert!(!scratch.exists());
}

#[test]
fn the_workspace_refuses_an_existing_scratch_dir_and_paths_outside_it() {
    let tmp = Tmp::new("refuse");
    let scratch = tmp.0.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("keep"), "mine").unwrap();
    let err = EphemeralWorkspace::materialize(&plan_in(&scratch)).unwrap_err();
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(std::fs::read_to_string(scratch.join("keep")).unwrap(), "mine", "an existing folder is never cleaned up");

    let fresh = tmp.0.join("fresh");
    let mut plan = plan_in(&fresh);
    plan.temp_files.push((tmp.0.join("outside.json"), "{}".to_owned()));
    let err = EphemeralWorkspace::materialize(&plan).unwrap_err();
    assert!(err.contains("outside"), "{err}");
    assert!(!tmp.0.join("outside.json").exists());
    assert!(!fresh.exists(), "a failed materialize leaves nothing behind");

    let mut plan = plan_in(&fresh);
    plan.temp_files = vec![(fresh.join("../escape.json"), "{}".to_owned())];
    assert!(EphemeralWorkspace::materialize(&plan).is_err());
    assert!(!tmp.0.join("escape.json").exists());
}

#[cfg(unix)]
#[test]
fn execute_runs_the_program_with_args_and_env_forwards_its_exit_code_and_cleans_up() {
    let tmp = Tmp::new("execute");
    let scratch = tmp.0.join("scratch");
    let out = tmp.0.join("out.txt");
    let plan = RunPlan {
        program: "sh".to_owned(),
        args: strings(&["-c", "printf '%s %s %s' \"$1\" \"$WARD_POLICY_MODE\" \"$(cat \"$2\")\" > \"$3\"; exit 7", "sh", "arg with space"])
            .into_iter()
            .chain([scratch.join("a/settings.json").display().to_string(), out.display().to_string()])
            .collect(),
        env: vec![("WARD_POLICY_MODE".to_owned(), "guard".to_owned())],
        ..plan_in(&scratch)
    };
    assert_eq!(runner::execute(&plan), Ok(7));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "arg with space guard {}");
    assert!(!scratch.exists(), "the scratch dir is gone after the run");
}

#[cfg(unix)]
#[test]
fn a_program_killed_by_a_signal_exits_128_plus_the_signal() {
    let tmp = Tmp::new("signal");
    let plan = RunPlan { program: "sh".to_owned(), args: strings(&["-c", "kill -TERM $$"]), ..plan_in(&tmp.0.join("scratch")) };
    assert_eq!(runner::execute(&plan), Ok(128 + 15));
}

#[test]
fn a_missing_program_is_an_error_and_still_cleans_up() {
    let tmp = Tmp::new("missing");
    let scratch = tmp.0.join("scratch");
    let plan = RunPlan { program: "ward-no-such-agent".to_owned(), ..plan_in(&scratch) };
    let err = runner::execute(&plan).unwrap_err();
    assert!(err.contains("`ward-no-such-agent` is not on PATH"), "{err}");
    assert!(!scratch.exists());
}

// ---- ward init ----

#[test]
fn the_starter_policy_names_the_repo_and_sets_real_defaults() {
    let toml = runner::default_repo_policy_toml("ward");
    assert!(toml.starts_with("# .ward.toml for ward:"), "{toml}");
    let settings: Vec<&str> = toml.lines().filter(|l| !l.trim_start().starts_with('#') && !l.trim().is_empty()).collect();
    assert_eq!(settings, vec![r#"mode = "guard""#, "checkpoint = true", r#"protected_branches = ["main", "master"]"#]);
    assert!(toml.contains("# allow_commands =") && toml.contains("# deny_commands ="), "commented rule examples: {toml}");
    assert!(ward_core::policy::PolicyConfig::parse_toml(&toml).is_ok(), "starter policy parses cleanly: {toml}");
    assert!(toml.ends_with('\n'));
}

#[test]
fn a_repo_name_cannot_break_out_of_the_comment() {
    let toml = runner::default_repo_policy_toml("evil\nmode = \"off\"");
    assert!(!toml.contains("\nmode = \"off\""), "{toml}");
    assert_eq!(toml.lines().filter(|l| l.starts_with("mode =")).count(), 1);
}
