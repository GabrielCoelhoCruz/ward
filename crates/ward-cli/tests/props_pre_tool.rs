//! Property tests (tear-pbt) for the `PreToolUse` hook's decision: a Red Zone call no rail
//! answered is never allowed and never left to a tool that would run it unseen.

mod common;

use common::Scratch;
use serde_json::{Value, json};
use tear_pbt::prelude::*;
use ward_cli::policy_eval::{Escalate, HookEnv, evaluate_claude_pre_tool, evaluate_codex_pre_tool};
use ward_core::claude_hook::HookReply;
use ward_core::pre_tool::PermissionMode;

const RED: &[&str] = &["rm -rf target", "git reset --hard", "cat .env", "psql -c 'DROP TABLE users'", "echo x > ~/.zshrc"];

/// Every mode name the input may carry, a missing one, and names this version does not know.
const MODES: &[Option<&str>] = &[Some("default"), Some("acceptEdits"), Some("plan"), Some("auto"), Some("dontAsk"), Some("bypassPermissions"), None, Some("yolo")];

#[tear_pbt::test(runs = 300)]
fn a_red_zone_call_no_rail_answers_is_never_allowed_or_left_to_run_unseen() {
    let home = Scratch::new("ward-props-home");
    let work = Scratch::new("ward-props-work");
    let rail = gens::constant_from(vec![0u8, 1, 2]);
    let entry = gens::constant_from(vec![Some("cli"), Some("t3-code"), Some("sdk-cli"), None]);
    let g = gens::tuple((gens::bool(), gens::constant_from(MODES.to_vec()), entry, rail, gens::constant_from(RED.to_vec())));
    property(g, |cx, (codex, mode, entrypoint, rail, command)| {
        let mut input = json!({ "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": work.str(), "tool_name": "Bash", "tool_input": { "command": command } });
        if let Some(m) = mode {
            input["permission_mode"] = json!(m);
        }
        let env = HookEnv { entrypoint: entrypoint.map(str::to_owned), global_policy: home.path().join("policy.toml"), ..HookEnv::default() };
        // A rail that is down, that passes, or that hands back an answer for another kind of ask.
        let pass = |_: &_| Some(HookReply::Pass);
        let none = |_: &_| None;
        let escalate: Option<Escalate> = match rail {
            0 => None,
            1 => Some(&pass),
            _ => Some(&none),
        };
        let out = if codex { evaluate_codex_pre_tool(&input.to_string(), &env, escalate) } else { evaluate_claude_pre_tool(&input.to_string(), &env, escalate) };
        let printed: Option<Value> = out.as_deref().map(|o| serde_json::from_str(o).unwrap());
        let decision = printed.as_ref().and_then(|v| v["hookSpecificOutput"]["permissionDecision"].as_str().or(v["decision"].as_str())).map(str::to_owned);
        cx.collect(decision.clone().unwrap_or_else(|| "nothing".into()));
        // A missing or unknown mode counts as bypass: no prompt from the tool can be counted on.
        let unseen = codex || mode.is_none_or(|m| matches!(PermissionMode::parse(m), PermissionMode::Unknown(_)) || PermissionMode::parse(m).is_autonomous());
        if unseen {
            prop_assert!(matches!(decision.as_deref(), Some("deny" | "block")), "{command} in {mode:?} (codex: {codex}): {decision:?}");
        } else {
            prop_assert!(matches!(decision.as_deref(), Some("deny" | "ask")), "{command} in {mode:?}: {decision:?}");
        }
    })
    .check();
}
