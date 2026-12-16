//! The rail's `PreToolUse` hook (`ward hook claude --pre-tool`, `ward hook codex --pre-tool`),
//! which sees every tool call before it runs, in any permission mode. Failure modes: the hook
//! input of Claude Code or Codex does not parse, or a line from another hook event reads as a
//! tool call; a bypass session does not read as autonomous; the printed decision is not the JSON
//! the tool reads (a Codex hook that prints `allow` or `ask` is an error there, and a deny with an
//! empty reason is invalid); an allow reaches Codex's `PreToolUse`, which takes none; an install
//! disturbs the user's hooks or the rail's `PermissionRequest` hook, adds a second ward entry, or
//! changes a file it cannot read as settings; a summary hides part of what will run.

use serde_json::{Value, json};
use ward_core::pre_tool::{self, PermissionMode, PreToolAgent, PreToolReply, PreToolRequest};

/// Claude Code's `PreToolUse` hook input, as its hooks reference documents it.
fn claude_stdin(mode: &str, tool: &str, input: Value) -> String {
    json!({ "session_id": "c1", "transcript_path": "/home/u/.claude/projects/app/c1.jsonl", "cwd": "/work/app",
        "permission_mode": mode, "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input, "tool_use_id": "toolu_01" })
    .to_string()
}

/// Codex's `PreToolUse` hook input (`pre-tool-use.command.input`), with the fields Codex adds.
fn codex_stdin(mode: &str, tool: &str, input: Value) -> String {
    json!({ "session_id": "x1", "turn_id": "t1", "transcript_path": null, "cwd": "/work/app", "hook_event_name": "PreToolUse",
        "model": "gpt-6.2-sol", "permission_mode": mode, "tool_name": tool, "tool_input": input, "tool_use_id": "call_1" })
    .to_string()
}

/// What a hook printed, as JSON, after checking it is one line.
fn printed(out: Option<String>) -> Value {
    let out = out.expect("the hook prints a decision");
    assert!(!out.contains('\n'), "one line: {out}");
    serde_json::from_str(&out).expect("the hook prints JSON")
}

const WARD: &str = "/usr/local/bin/ward hook claude --pre-tool";
const WARD_CODEX: &str = "/usr/local/bin/ward hook codex --pre-tool";

// Parsing

#[test]
fn claude_input_parses_with_every_field_the_rail_reads() {
    let req = pre_tool::parse_claude(&claude_stdin("bypassPermissions", "Bash", json!({ "command": "rm -rf build" }))).expect("parses");
    assert_eq!(req.agent, PreToolAgent::Claude);
    assert_eq!(req.session_id, "c1");
    assert_eq!(req.cwd, "/work/app");
    assert_eq!(req.tool_name, "Bash");
    assert_eq!(req.tool_input, json!({ "command": "rm -rf build" }));
    assert_eq!(req.transcript_path.as_deref(), Some("/home/u/.claude/projects/app/c1.jsonl"));
    assert_eq!(req.permission_mode.as_deref(), Some("bypassPermissions"));
    assert_eq!(req.hook_event_name.as_deref(), Some("PreToolUse"));
    assert_eq!(req.tool_use_id.as_deref(), Some("toolu_01"));
    assert_eq!((req.pid, req.config.as_deref(), req.title.as_deref()), (None, None, None), "the hook fills these from its environment");
    assert_eq!(req.mode(), PermissionMode::BypassPermissions);
    assert!(req.is_autonomous());
}

#[test]
fn codex_input_parses_as_codex_and_ignores_its_extra_fields() {
    let req = pre_tool::parse_codex(&codex_stdin("default", "apply_patch", json!({ "command": "*** Begin Patch\n*** End Patch" }))).expect("parses");
    assert_eq!(req.agent, PreToolAgent::Codex);
    assert_eq!(req.session_id, "x1");
    assert_eq!(req.transcript_path, None, "Codex sends null");
    assert_eq!(req.tool_use_id.as_deref(), Some("call_1"));
    assert_eq!(req.mode(), PermissionMode::Default);
    assert!(!req.is_autonomous());
}

#[test]
fn the_agent_comes_from_the_parser_not_from_the_input() {
    let mut v: Value = serde_json::from_str(&claude_stdin("default", "Read", json!({ "file_path": "/a" }))).unwrap();
    v["agent"] = json!("codex");
    assert_eq!(pre_tool::parse_claude(&v.to_string()).unwrap().agent, PreToolAgent::Claude);
    v["agent"] = json!("claude");
    assert_eq!(pre_tool::parse_codex(&v.to_string()).unwrap().agent, PreToolAgent::Codex);
}

#[test]
fn a_permission_request_line_parses_and_says_so() {
    let mut v: Value = serde_json::from_str(&claude_stdin("default", "Bash", json!({ "command": "ls" }))).unwrap();
    v["hook_event_name"] = json!("PermissionRequest");
    let req = pre_tool::parse_claude(&v.to_string()).expect("parses");
    assert_eq!(req.hook_event_name.as_deref(), Some("PermissionRequest"));
}

#[test]
fn input_that_is_no_tool_call_does_not_parse() {
    assert_eq!(pre_tool::parse_claude(""), None);
    assert_eq!(pre_tool::parse_claude("not json"), None);
    assert_eq!(pre_tool::parse_claude("[]"), None);
    assert_eq!(pre_tool::parse_claude(&json!({ "cwd": "/w", "tool_name": "Bash", "tool_input": {} }).to_string()), None, "no session");
    assert_eq!(pre_tool::parse_codex(&json!({ "session_id": "s", "cwd": "/w", "tool_input": {} }).to_string()), None, "no tool");
    assert_eq!(pre_tool::parse_claude(&json!({ "session_id": "", "tool_name": "Bash" }).to_string()), None, "empty session");
    let mut v: Value = serde_json::from_str(&claude_stdin("default", "Bash", json!({ "command": "ls" }))).unwrap();
    v["hook_event_name"] = json!("PostToolUse");
    assert_eq!(pre_tool::parse_claude(&v.to_string()), None, "a hook on another event");
}

#[test]
fn a_request_without_cwd_or_input_still_parses() {
    let req = pre_tool::parse_claude(&json!({ "session_id": "s", "tool_name": "ExitPlanMode" }).to_string()).expect("parses");
    assert_eq!((req.cwd.as_str(), &req.tool_input), ("", &Value::Null));
    assert_eq!(req.mode(), PermissionMode::Default, "no mode reads as the default");
}

#[test]
fn a_request_round_trips_as_one_line_for_the_socket() {
    let mut req = pre_tool::parse_codex(&codex_stdin("dontAsk", "Bash", json!({ "command": "echo a\necho b" }))).unwrap();
    req.pid = Some(51);
    req.title = Some("fix the build".into());
    let line = serde_json::to_string(&req).unwrap();
    assert!(!line.contains('\n'));
    assert_eq!(serde_json::from_str::<PreToolRequest>(&line).unwrap(), req);
}

#[test]
fn permission_modes_read_by_name() {
    let mode = |m: &str| pre_tool::parse_claude(&claude_stdin(m, "Bash", json!({ "command": "ls" }))).unwrap();
    assert_eq!(mode("default").mode(), PermissionMode::Default);
    assert_eq!(mode("acceptEdits").mode(), PermissionMode::AcceptEdits);
    assert_eq!(mode("plan").mode(), PermissionMode::Plan);
    assert_eq!(mode("dontAsk").mode(), PermissionMode::DontAsk);
    assert_eq!(mode("bypassPermissions").mode(), PermissionMode::BypassPermissions);
    assert_eq!(mode("auto").mode(), PermissionMode::Auto);
    assert_eq!(mode("yolo").mode(), PermissionMode::Unknown("yolo".into()));
    let autonomous: Vec<&str> = ["default", "acceptEdits", "plan", "auto", "dontAsk", "bypassPermissions", "yolo"].into_iter().filter(|m| mode(m).is_autonomous()).collect();
    assert_eq!(autonomous, ["acceptEdits", "auto", "dontAsk", "bypassPermissions"]);
}

// Claude Code's output

#[test]
fn claude_reads_allow_with_its_reason() {
    let out = printed(pre_tool::claude_output(&PreToolReply::Allow { reason: Some("Allowed in ward".into()) }));
    assert_eq!(out, json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "allow", "permissionDecisionReason": "Allowed in ward" } }));
}

#[test]
fn claude_reads_allow_without_a_reason_as_a_bare_allow() {
    let out = printed(pre_tool::claude_output(&PreToolReply::Allow { reason: None }));
    assert_eq!(out, json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "allow" } }));
    let blank = printed(pre_tool::claude_output(&PreToolReply::Allow { reason: Some("  ".into()) }));
    assert_eq!(blank, out, "a blank reason is no reason");
}

#[test]
fn allow_and_save_rule_reaches_claude_as_allow() {
    let reply = PreToolReply::AllowAndSaveRepoRule { rule: "Bash(cargo test:*)".into(), reason: Some("Saved rule".into()) };
    let out = printed(pre_tool::claude_output(&reply));
    assert_eq!(out, json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "allow", "permissionDecisionReason": "Saved rule" } }));
}

#[test]
fn claude_reads_deny_with_the_reason_the_agent_gets() {
    let out = printed(pre_tool::claude_output(&PreToolReply::Deny { reason: "Not on main".into() }));
    assert_eq!(out, json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "Not on main" } }));
}

#[test]
fn a_deny_with_no_reason_still_tells_the_agent_why() {
    let out = printed(pre_tool::claude_output(&PreToolReply::Deny { reason: " ".into() }));
    assert_eq!(out["hookSpecificOutput"]["permissionDecisionReason"], json!("The user denied this from ward."));
}

#[test]
fn claude_reads_ask_as_its_own_dialog() {
    let out = printed(pre_tool::claude_output(&PreToolReply::Ask { reason: Some("ward is not running".into()) }));
    assert_eq!(out, json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "ask", "permissionDecisionReason": "ward is not running" } }));
    let bare = printed(pre_tool::claude_output(&PreToolReply::Ask { reason: None }));
    assert_eq!(bare, json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "ask" } }));
}

#[test]
fn a_pass_prints_nothing() {
    assert_eq!(pre_tool::claude_output(&PreToolReply::Pass), None);
    assert_eq!(pre_tool::codex_output(&PreToolReply::Pass), None);
    assert_eq!(pre_tool::codex_pre_tool_output(&PreToolReply::Pass), None);
    assert_eq!(pre_tool::codex_permission_output(&PreToolReply::Pass), None);
}

// Codex's output

#[test]
fn codex_pre_tool_use_reads_only_a_block() {
    let out = printed(pre_tool::codex_pre_tool_output(&PreToolReply::Deny { reason: "Not on main".into() }));
    assert_eq!(out, json!({ "decision": "block", "reason": "Not on main" }));
    assert_eq!(pre_tool::codex_output(&PreToolReply::Deny { reason: "Not on main".into() }), pre_tool::codex_pre_tool_output(&PreToolReply::Deny { reason: "Not on main".into() }));
}

#[test]
fn codex_pre_tool_use_gets_nothing_for_allow_or_ask() {
    // Codex rejects `permissionDecision: "allow"` without `updatedInput`, and `"ask"` always, so
    // the hook prints nothing and Codex's own approval flow goes on.
    for reply in [
        PreToolReply::Allow { reason: Some("ok".into()) },
        PreToolReply::Allow { reason: None },
        PreToolReply::AllowAndSaveRepoRule { rule: "cargo test".into(), reason: None },
        PreToolReply::Ask { reason: Some("check".into()) },
    ] {
        assert_eq!(pre_tool::codex_pre_tool_output(&reply), None, "{reply:?}");
        assert_eq!(pre_tool::codex_output(&reply), None, "{reply:?}");
    }
}

#[test]
fn a_codex_block_always_has_a_reason() {
    let out = printed(pre_tool::codex_pre_tool_output(&PreToolReply::Deny { reason: "\n ".into() }));
    assert_eq!(out, json!({ "decision": "block", "reason": "The user denied this from ward." }));
}

#[test]
fn codex_permission_request_reads_the_same_decision_as_the_rails_hook() {
    let allow = printed(pre_tool::codex_permission_output(&PreToolReply::Allow { reason: Some("ok".into()) }));
    assert_eq!(allow, json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": { "behavior": "allow" } } }));
    let saved = printed(pre_tool::codex_permission_output(&PreToolReply::AllowAndSaveRepoRule { rule: "r".into(), reason: None }));
    assert_eq!(saved, allow);
    let deny = printed(pre_tool::codex_permission_output(&PreToolReply::Deny { reason: "Not on main".into() }));
    assert_eq!(deny, json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": { "behavior": "deny", "message": "Not on main" } } }));
    let empty = printed(pre_tool::codex_permission_output(&PreToolReply::Deny { reason: String::new() }));
    assert_eq!(empty["hookSpecificOutput"]["decision"]["message"], json!("The user denied this from ward."));
    assert_eq!(pre_tool::codex_permission_output(&PreToolReply::Ask { reason: None }), None, "Codex's own prompt decides");
}

#[test]
fn a_reply_round_trips_for_the_socket() {
    for reply in [
        PreToolReply::Allow { reason: None },
        PreToolReply::AllowAndSaveRepoRule { rule: "Bash(ls:*)".into(), reason: Some("r".into()) },
        PreToolReply::Deny { reason: "no".into() },
        PreToolReply::Ask { reason: None },
        PreToolReply::Pass,
    ] {
        let line = serde_json::to_string(&reply).unwrap();
        assert_eq!(serde_json::from_str::<PreToolReply>(&line).unwrap(), reply, "{line}");
    }
}

// Claude Code settings

#[test]
fn the_claude_entry_runs_the_hook_on_every_tool() {
    assert_eq!(pre_tool::claude_pre_tool_entry(WARD, 3600), json!({ "matcher": "*", "hooks": [{ "type": "command", "command": WARD, "timeout": 3600 }] }));
}

#[test]
fn install_adds_the_entry_and_keeps_everything_else() {
    let permission = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": "/usr/local/bin/ward hook claude", "timeout": 3600 }] });
    let user = json!({ "matcher": "Bash", "hooks": [{ "type": "command", "command": "~/bin/lint-bash" }] });
    let mut settings = json!({ "model": "opus", "hooks": { "PermissionRequest": [permission.clone()], "PreToolUse": [user.clone()] } });
    assert_eq!(pre_tool::install_claude_pre_tool(&mut settings, WARD, 3600), Ok(true));
    assert_eq!(settings, json!({ "model": "opus", "hooks": { "PermissionRequest": [permission], "PreToolUse": [user, pre_tool::claude_pre_tool_entry(WARD, 3600)] } }));
}

#[test]
fn install_into_empty_settings_makes_the_hooks() {
    let mut settings = json!({});
    assert_eq!(pre_tool::install_claude_pre_tool(&mut settings, WARD, 60), Ok(true));
    assert_eq!(settings, json!({ "hooks": { "PreToolUse": [pre_tool::claude_pre_tool_entry(WARD, 60)] } }));
}

#[test]
fn install_twice_changes_nothing() {
    let mut settings = json!({});
    pre_tool::install_claude_pre_tool(&mut settings, WARD, 60).unwrap();
    let once = settings.clone();
    assert_eq!(pre_tool::install_claude_pre_tool(&mut settings, WARD, 60), Ok(false));
    assert_eq!(settings, once);
}

#[test]
fn install_replaces_an_older_ward_entry_in_place_of_adding_one() {
    let old = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": "'/Applications/Agent Rail.app/agent-rail' hook claude --pre-tool", "timeout": 10 }] });
    let other = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": "/opt/ward hook claude --pre-tool", "timeout": 10 }] });
    let mut settings = json!({ "hooks": { "PreToolUse": [old, other] } });
    assert_eq!(pre_tool::install_claude_pre_tool(&mut settings, WARD, 3600), Ok(true));
    assert_eq!(settings, json!({ "hooks": { "PreToolUse": [pre_tool::claude_pre_tool_entry(WARD, 3600)] } }));
}

#[test]
fn install_takes_a_ward_hook_out_of_a_shared_group_and_keeps_the_users() {
    let mixed = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": "/old/ward hook claude --pre-tool" }, { "type": "command", "command": "audit-log" }] });
    let mut settings = json!({ "hooks": { "PreToolUse": [mixed] } });
    assert_eq!(pre_tool::install_claude_pre_tool(&mut settings, WARD, 3600), Ok(true));
    let kept = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": "audit-log" }] });
    assert_eq!(settings, json!({ "hooks": { "PreToolUse": [kept, pre_tool::claude_pre_tool_entry(WARD, 3600)] } }));
}

#[test]
fn install_leaves_settings_it_cannot_read_unchanged() {
    for bad in [json!([]), json!(null), json!({ "hooks": [] }), json!({ "hooks": { "PreToolUse": {} } })] {
        let mut settings = bad.clone();
        assert!(pre_tool::install_claude_pre_tool(&mut settings, WARD, 60).is_err(), "{bad}");
        assert_eq!(settings, bad);
    }
}

#[test]
fn a_command_that_only_looks_like_ward_is_not_ours() {
    let hooks = json!([
        { "matcher": "*", "hooks": [{ "type": "command", "command": "/bin/not-ward hook claude --pre-tool" }] },
        { "matcher": "*", "hooks": [{ "type": "command", "command": "/bin/ward hook claude" }] },
        { "matcher": "*", "hooks": [{ "type": "command", "command": "/bin/ward hook codex --pre-tool" }] },
    ]);
    let mut settings = json!({ "hooks": { "PreToolUse": hooks.clone() } });
    assert!(!pre_tool::remove_claude_pre_tool(&mut settings));
    assert_eq!(settings, json!({ "hooks": { "PreToolUse": hooks } }));
}

#[test]
fn remove_takes_only_the_ward_entry() {
    let permission = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": "/usr/local/bin/ward hook claude" }] });
    let user = json!({ "matcher": "Bash", "hooks": [{ "type": "command", "command": "lint" }] });
    let mut settings = json!({ "hooks": { "PermissionRequest": [permission.clone()], "PreToolUse": [user.clone()] } });
    pre_tool::install_claude_pre_tool(&mut settings, WARD, 60).unwrap();
    assert!(pre_tool::remove_claude_pre_tool(&mut settings));
    assert_eq!(settings, json!({ "hooks": { "PermissionRequest": [permission], "PreToolUse": [user] } }));
    assert!(!pre_tool::remove_claude_pre_tool(&mut settings), "nothing left to remove");
}

#[test]
fn remove_drops_the_lists_it_empties() {
    let mut settings = json!({ "theme": "dark" });
    pre_tool::install_claude_pre_tool(&mut settings, WARD, 60).unwrap();
    assert!(pre_tool::remove_claude_pre_tool(&mut settings));
    assert_eq!(settings, json!({ "theme": "dark" }));
    let mut odd = json!("text");
    assert!(!pre_tool::remove_claude_pre_tool(&mut odd));
}

#[test]
fn ephemeral_claude_settings_hold_only_the_hook() {
    let text = pre_tool::ephemeral_claude_settings(WARD, 3600);
    let v: Value = serde_json::from_str(&text).expect("valid JSON for `claude --settings`");
    assert_eq!(v, json!({ "hooks": { "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": WARD, "timeout": 3600 }] }] } }));
}

// Codex hooks.json

#[test]
fn the_codex_entry_runs_the_hook_on_every_tool_with_a_status_line() {
    assert_eq!(
        pre_tool::codex_pre_tool_entry(WARD_CODEX, 600),
        json!({ "matcher": "*", "hooks": [{ "type": "command", "command": WARD_CODEX, "timeout": 600, "statusMessage": "Checking with ward" }] })
    );
}

#[test]
fn codex_install_is_idempotent_and_keeps_the_permission_hook() {
    let permission = json!({ "matcher": "^(Bash|apply_patch)$", "hooks": [{ "type": "command", "command": "/usr/local/bin/ward hook codex", "timeout": 660 }] });
    let mut hooks = json!({ "hooks": { "PermissionRequest": [permission.clone()] } });
    assert_eq!(pre_tool::install_codex_pre_tool(&mut hooks, WARD_CODEX, 600), Ok(true));
    assert_eq!(pre_tool::install_codex_pre_tool(&mut hooks, WARD_CODEX, 600), Ok(false));
    assert_eq!(hooks, json!({ "hooks": { "PermissionRequest": [permission.clone()], "PreToolUse": [pre_tool::codex_pre_tool_entry(WARD_CODEX, 600)] } }));
    assert!(pre_tool::remove_codex_pre_tool(&mut hooks));
    assert_eq!(hooks, json!({ "hooks": { "PermissionRequest": [permission] } }));
}

#[test]
fn claude_and_codex_installs_leave_each_others_entry() {
    let mut hooks = json!({});
    pre_tool::install_claude_pre_tool(&mut hooks, WARD, 60).unwrap();
    assert_eq!(pre_tool::install_codex_pre_tool(&mut hooks, WARD_CODEX, 60), Ok(true));
    assert!(pre_tool::remove_claude_pre_tool(&mut hooks));
    assert_eq!(hooks, json!({ "hooks": { "PreToolUse": [pre_tool::codex_pre_tool_entry(WARD_CODEX, 60)] } }));
}

#[test]
fn ephemeral_codex_hooks_hold_only_the_hook() {
    let v: Value = serde_json::from_str(&pre_tool::ephemeral_codex_hooks(WARD_CODEX, 600)).expect("valid hooks.json");
    assert_eq!(v, json!({ "hooks": { "PreToolUse": [pre_tool::codex_pre_tool_entry(WARD_CODEX, 600)] } }));
}

// Summaries

#[test]
fn a_command_shows_whole_as_it_will_run() {
    let long = format!("echo {} && rm -rf ~/", "x".repeat(400));
    assert_eq!(pre_tool::extract_target_summary("Bash", &json!({ "command": long, "description": "clean" })), format!("shell: {long}"));
    assert_eq!(pre_tool::extract_target_summary("Bash", &json!({ "command": "  cd /\nrm -rf *" })), "shell:   cd /\nrm -rf *", "spaces and newlines kept");
}

#[test]
fn a_command_given_as_arguments_is_quoted_where_it_needs_it() {
    let input = json!({ "command": ["bash", "-lc", "rm -rf 'my dir'"] });
    assert_eq!(pre_tool::extract_target_summary("Bash", &input), r#"shell: bash -lc 'rm -rf '\''my dir'\'''"#);
}

#[test]
fn a_file_tool_names_its_file() {
    assert_eq!(pre_tool::extract_target_summary("Edit", &json!({ "file_path": "/w/src/a.rs", "old_string": "a", "new_string": "b" })), "Edit: /w/src/a.rs");
    assert_eq!(pre_tool::extract_target_summary("Write", &json!({ "file_path": "/w/.env", "content": "KEY=1" })), "Write: /w/.env");
    assert_eq!(pre_tool::extract_target_summary("Read", &json!({ "file_path": "/etc/passwd" })), "Read: /etc/passwd");
    assert_eq!(pre_tool::extract_target_summary("MultiEdit", &json!({ "file_path": "/w/b.rs", "edits": [{}, {}] })), "MultiEdit: /w/b.rs");
    assert_eq!(pre_tool::extract_target_summary("NotebookEdit", &json!({ "notebook_path": "/w/n.ipynb" })), "NotebookEdit: /w/n.ipynb");
}

#[test]
fn a_patch_names_every_file_it_touches() {
    let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-a\n+b\n*** Add File: src/new.rs\n+fn x() {}\n*** Delete File: src/old.rs\n*** Update File: src/c.rs\n*** Move to: src/d.rs\n@@\n-c\n+d\n*** End Patch";
    assert_eq!(pre_tool::extract_target_summary("apply_patch", &json!({ "command": patch })), "apply_patch: src/a.rs, src/new.rs (new), src/old.rs (deleted), src/c.rs → src/d.rs");
    assert_eq!(pre_tool::extract_target_summary("apply_patch", &json!({ "command": "*** Begin Patch\n*** Update File: a.rs\n@@\n-x\n+y\n*** End Patch" })), "apply_patch: a.rs");
    assert_eq!(pre_tool::extract_target_summary("apply_patch", &json!({ "command": "garbage" })), r#"apply_patch: {"command":"garbage"}"#, "what the rail cannot read shows raw");
}

#[test]
fn a_fetch_or_search_names_what_it_reaches() {
    assert_eq!(pre_tool::extract_target_summary("WebFetch", &json!({ "url": "https://example.com/x", "prompt": "summarize" })), "WebFetch: https://example.com/x");
    assert_eq!(pre_tool::extract_target_summary("WebSearch", &json!({ "query": "rust serde" })), "WebSearch: rust serde");
    assert_eq!(pre_tool::extract_target_summary("Grep", &json!({ "pattern": "TODO", "path": "src" })), "Grep: TODO in src");
    assert_eq!(pre_tool::extract_target_summary("Glob", &json!({ "pattern": "**/*.rs" })), "Glob: **/*.rs");
}

#[test]
fn an_mcp_call_shows_every_argument() {
    let input = json!({ "sql": format!("DROP TABLE users; -- {}", "y".repeat(300)) });
    let summary = pre_tool::extract_target_summary("mcp__db__query", &input);
    assert_eq!(summary, format!("mcp__db__query: {input}"));
    assert_eq!(pre_tool::extract_target_summary("mcp__db__list", &json!({})), "mcp__db__list");
}

#[test]
fn an_unknown_tool_shows_its_input_rather_than_nothing() {
    assert_eq!(pre_tool::extract_target_summary("Task", &json!({ "description": "Explore", "prompt": "find x" })), r#"Task: {"description":"Explore","prompt":"find x"}"#);
    assert_eq!(pre_tool::extract_target_summary("ExitPlanMode", &Value::Null), "ExitPlanMode");
}

#[test]
fn a_summary_keeps_the_shape_the_rails_risk_checks_read() {
    use ward_core::{Ask, AskKind};
    let ask = |summary: String| Ask { id: "a".into(), kind: AskKind::Approval, summary, since: 0, live: true, reply: None };
    assert!(ask(pre_tool::extract_target_summary("Bash", &json!({ "command": "rm -rf target" }))).destructive());
    assert!(ask(pre_tool::extract_target_summary("Bash", &json!({ "command": "cargo test" }))).routine());
    assert!(ask(pre_tool::extract_target_summary("Edit", &json!({ "file_path": "/w/a.rs" }))).edits_file());
    assert!(ask(pre_tool::extract_target_summary("apply_patch", &json!({ "command": "*** Begin Patch\n*** Update File: a.rs\n@@\n-x\n+y\n*** End Patch" }))).edits_file());
}

#[test]
fn a_request_summarizes_itself() {
    let req = pre_tool::parse_codex(&codex_stdin("default", "Bash", json!({ "command": "git push --force" }))).unwrap();
    assert_eq!(req.summary(), "shell: git push --force");
}

#[test]
fn a_missing_or_unknown_mode_may_run_unseen_but_known_interactive_ones_do_not() {
    let req = |m: Option<&str>| {
        let mut v = json!({ "session_id": "s1", "tool_name": "Bash", "tool_input": { "command": "ls" } });
        if let Some(m) = m {
            v["permission_mode"] = json!(m);
        }
        pre_tool::parse_claude(&v.to_string()).unwrap()
    };
    let unseen: Vec<Option<&str>> = [None, Some("default"), Some("plan"), Some("acceptEdits"), Some("auto"), Some("dontAsk"), Some("bypassPermissions"), Some("yolo"), Some("")]
        .into_iter()
        .filter(|m| req(*m).may_run_unseen())
        .collect();
    assert_eq!(unseen, [None, Some("acceptEdits"), Some("auto"), Some("dontAsk"), Some("bypassPermissions"), Some("yolo"), Some("")]);
}
