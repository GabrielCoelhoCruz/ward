//! The rail's `PreToolUse` hook (`ward hook claude --pre-tool`, `ward hook codex --pre-tool`).
//! A `PermissionRequest` hook ([`crate::claude_hook`]) runs only when the tool would ask; a
//! `PreToolUse` hook runs before every tool call, so it also sees sessions that never ask:
//! Claude Code with `--dangerously-skip-permissions` (`bypassPermissions`), `dontAsk` and
//! `acceptEdits`, and Codex with its approvals off.
//!
//! This module is the protocol only, free of I/O: it reads the hook's stdin
//! ([`parse_claude`], [`parse_codex`]), prints the decision each tool reads ([`claude_output`],
//! [`codex_pre_tool_output`], [`codex_permission_output`]), and edits settings as JSON values
//! ([`install_claude_pre_tool`], [`ephemeral_claude_settings`], and the Codex ones).
//!
//! A [`PreToolReply::Pass`] prints nothing. Under `PermissionRequest` that leaves the decision to
//! the tool's own dialog; under `PreToolUse` in a bypass session there is no dialog, so the call
//! runs. A hook that must not let a bypass call through unseen sends [`PreToolReply::Deny`], which
//! Claude Code documents as blocking in every mode, `bypassPermissions` included.
//! [`PreToolReply::Ask`] asks Claude Code to prompt; its docs do not say the prompt shows in
//! bypass mode, and in `dontAsk` or a `-p` run no one can answer it, so the call is denied.
//!
//! Codex takes less from a `PreToolUse` hook than Claude Code: it rejects `allow` without an
//! `updatedInput` and rejects `ask` outright, so the only decision it reads there is a block.
//! Codex has no `--settings` flag; [`ephemeral_codex_hooks`] is the text of a `hooks.json`, and
//! Codex runs a new or changed hook only once the user trusts it.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::claude_hook::{self, HookReply};

/// The tool whose `PreToolUse` hook sent a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreToolAgent {
    #[default]
    Claude,
    Codex,
}

/// The session's permission mode, as the hook input names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionMode {
    Default,
    AcceptEdits,
    Plan,
    /// Claude Code's auto mode: a classifier approves calls without asking.
    Auto,
    DontAsk,
    BypassPermissions,
    /// A mode this version of the rail does not know, by its name.
    Unknown(String),
}

impl PermissionMode {
    /// The mode named `name` (`bypassPermissions`, `acceptEdits`, …).
    pub fn parse(name: &str) -> Self {
        match name {
            "default" => PermissionMode::Default,
            "acceptEdits" => PermissionMode::AcceptEdits,
            "plan" => PermissionMode::Plan,
            "auto" => PermissionMode::Auto,
            "dontAsk" => PermissionMode::DontAsk,
            "bypassPermissions" => PermissionMode::BypassPermissions,
            other => PermissionMode::Unknown(other.to_owned()),
        }
    }

    /// The tool runs some calls without asking in this mode, so only a `PreToolUse` hook sees them.
    pub fn is_autonomous(&self) -> bool {
        matches!(self, PermissionMode::BypassPermissions | PermissionMode::DontAsk | PermissionMode::AcceptEdits | PermissionMode::Auto)
    }
}

/// A tool call from a `PreToolUse` (or `PermissionRequest`) hook: the fields of the tool's hook
/// input that the rail reads (others, such as Codex's `turn_id` and `model`, are ignored), plus
/// what the hook knows from its environment. It travels to the rail as one JSON line.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreToolRequest {
    /// Set by [`parse_claude`] or [`parse_codex`], never read from the tool's input.
    #[serde(default)]
    pub agent: PreToolAgent,
    pub session_id: String,
    #[serde(default)]
    pub cwd: String,
    pub tool_name: String,
    #[serde(default)]
    pub tool_input: Value,
    #[serde(default)]
    pub transcript_path: Option<String>,
    /// `default`, `acceptEdits`, `plan`, `auto`, `dontAsk` or `bypassPermissions`; see [`PreToolRequest::mode`].
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// `PreToolUse` or `PermissionRequest`.
    #[serde(default)]
    pub hook_event_name: Option<String>,
    /// The tool's id for this call.
    #[serde(default)]
    pub tool_use_id: Option<String>,
    /// The tool's process: Claude Code's `CLAUDE_PID`, or the Codex process that ran the hook.
    #[serde(default)]
    pub pid: Option<u32>,
    /// The session's `CLAUDE_CONFIG_DIR`; `None` for the default `~/.claude`.
    #[serde(default)]
    pub config: Option<String>,
    /// The session's name, when the hook finds one.
    #[serde(default)]
    pub title: Option<String>,
}

impl PreToolRequest {
    /// The session's permission mode; [`PermissionMode::Default`] when the input names none.
    pub fn mode(&self) -> PermissionMode {
        self.permission_mode.as_deref().map_or(PermissionMode::Default, PermissionMode::parse)
    }

    /// The session runs some calls without asking ([`PermissionMode::is_autonomous`]).
    pub fn is_autonomous(&self) -> bool {
        self.mode().is_autonomous()
    }

    /// No prompt from the tool can be counted on for this call: an autonomous mode, or a mode the
    /// input does not name or this version does not know, which counts as bypass for a Red Zone
    /// call. [`PermissionMode::Default`] and [`PermissionMode::Plan`] ask on their own.
    pub fn may_run_unseen(&self) -> bool {
        self.permission_mode.as_deref().is_none_or(|m| matches!(PermissionMode::parse(m), PermissionMode::Unknown(_)) || PermissionMode::parse(m).is_autonomous())
    }

    /// The call in one line, as [`extract_target_summary`] gives it.
    pub fn summary(&self) -> String {
        extract_target_summary(&self.tool_name, &self.tool_input)
    }
}

/// Claude Code's hook input, `None` when it is no tool call.
pub fn parse_claude(stdin: &str) -> Option<PreToolRequest> {
    parse(stdin, PreToolAgent::Claude)
}

/// Codex's hook input, `None` when it is no tool call.
pub fn parse_codex(stdin: &str) -> Option<PreToolRequest> {
    parse(stdin, PreToolAgent::Codex)
}

/// A request from `agent`'s hook input. `None` for input that is not a JSON object, that names no
/// session or tool, or that comes from a hook on an event other than a tool call.
fn parse(stdin: &str, agent: PreToolAgent) -> Option<PreToolRequest> {
    let mut req: PreToolRequest = serde_json::from_str(&mended(stdin)).ok()?;
    if req.session_id.is_empty() || req.tool_name.is_empty() {
        return None;
    }
    if req.hook_event_name.as_deref().is_some_and(|e| !matches!(e, "PreToolUse" | "PermissionRequest")) {
        return None;
    }
    req.agent = agent;
    Some(req)
}

/// `json` with each `\u` escape that is half of a surrogate pair replaced by `\ufffd`. Agents write
/// such halves when they cut an emoji, and the JSON parser refuses the whole input for one.
fn mended(json: &str) -> std::borrow::Cow<'_, str> {
    if !json.contains("\\u") {
        return json.into();
    }
    let unit = |at: usize| json.get(at..at + 6).and_then(|e| e.strip_prefix("\\u")).and_then(|h| u16::from_str_radix(h, 16).ok());
    let (mut out, mut from, mut at) = (String::with_capacity(json.len()), 0, 0);
    while let Some(found) = json[at..].find('\\') {
        at += found;
        match unit(at) {
            Some(0xD800..=0xDBFF) if matches!(unit(at + 6), Some(0xDC00..=0xDFFF)) => at += 12,
            Some(0xD800..=0xDFFF) => {
                out.push_str(&json[from..at]);
                out.push_str("\\ufffd");
                at += 6;
                from = at;
            }
            // Past the escaped character, which may be a backslash.
            _ => at += 1 + json[at + 1..].chars().next().map_or(0, char::len_utf8),
        }
    }
    out.push_str(&json[from..]);
    out.into()
}

/// True when hook input that [`parse_claude`] or [`parse_codex`] could not read may be a tool call
/// its session runs without asking, so the hook must refuse it. False for a hook on another event,
/// and for a Claude session whose mode asks on its own.
pub fn unreadable_may_run_unseen(stdin: &str, agent: PreToolAgent) -> bool {
    let Ok(input) = serde_json::from_str::<Value>(&mended(stdin)) else { return true };
    let field = |key: &str| input.get(key).and_then(Value::as_str);
    if field("hook_event_name").is_some_and(|e| !matches!(e, "PreToolUse" | "PermissionRequest")) {
        return false;
    }
    agent == PreToolAgent::Codex || !field("permission_mode").is_some_and(|m| matches!(PermissionMode::parse(m), PermissionMode::Default | PermissionMode::Plan))
}

/// What the rail decides about a tool call before it runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PreToolReply {
    /// Run the call.
    Allow { reason: Option<String> },
    /// Run the call; the rail also saved `rule`, so matching calls run without asking. The tool
    /// sees a plain allow.
    AllowAndSaveRepoRule { rule: String, reason: Option<String> },
    /// Do not run the call; the reason reaches the agent.
    Deny { reason: String },
    /// Leave the call to the tool's own interactive prompt.
    Ask { reason: Option<String> },
    /// The rail does not decide: the hook prints nothing.
    Pass,
}

/// The text the agent gets for a deny sent with no reason.
const DENIED: &str = "The user denied this from ward.";

/// The text of `reason`, `None` when it is blank.
fn text(reason: Option<&str>) -> Option<&str> {
    reason.map(str::trim).filter(|r| !r.is_empty())
}

/// A deny's reason, never blank: Codex rejects a block with no reason.
fn deny_reason(reason: &str) -> &str {
    text(Some(reason)).unwrap_or(DENIED)
}

/// What Claude Code's `PreToolUse` hook prints for `reply`. `None` on a pass.
pub fn claude_output(reply: &PreToolReply) -> Option<String> {
    let (decision, reason) = match reply {
        PreToolReply::Allow { reason } | PreToolReply::AllowAndSaveRepoRule { reason, .. } => ("allow", text(reason.as_deref())),
        PreToolReply::Deny { reason } => ("deny", Some(deny_reason(reason))),
        PreToolReply::Ask { reason } => ("ask", text(reason.as_deref())),
        PreToolReply::Pass => return None,
    };
    let mut out = json!({ "hookEventName": "PreToolUse", "permissionDecision": decision });
    if let Some(reason) = reason {
        out["permissionDecisionReason"] = json!(reason);
    }
    Some(json!({ "hookSpecificOutput": out }).to_string())
}

/// What Codex's `PreToolUse` hook prints for `reply`: a block for a deny, else nothing, so Codex
/// goes on with its own approval flow. Codex rejects `permissionDecision: "allow"` without
/// `updatedInput` and `"ask"` always, so neither is ever printed. Codex also reads a deny as
/// `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny",…}}`; the
/// rail prints the shorter `{"decision":"block","reason":…}`.
pub fn codex_pre_tool_output(reply: &PreToolReply) -> Option<String> {
    match reply {
        PreToolReply::Deny { reason } => Some(json!({ "decision": "block", "reason": deny_reason(reason) }).to_string()),
        PreToolReply::Allow { .. } | PreToolReply::AllowAndSaveRepoRule { .. } | PreToolReply::Ask { .. } | PreToolReply::Pass => None,
    }
}

/// What Codex's `PreToolUse` hook prints: [`codex_pre_tool_output`].
pub fn codex_output(reply: &PreToolReply) -> Option<String> {
    codex_pre_tool_output(reply)
}

/// What Codex's `PermissionRequest` hook prints for `reply`: the same decision as the rail's
/// `PermissionRequest` hook ([`claude_hook::decision`]). An ask or a pass prints nothing, so
/// Codex's own prompt decides.
pub fn codex_permission_output(reply: &PreToolReply) -> Option<String> {
    let reply = match reply {
        PreToolReply::Allow { .. } | PreToolReply::AllowAndSaveRepoRule { .. } => HookReply::Allow,
        PreToolReply::Deny { reason } => HookReply::Deny { message: deny_reason(reason).to_owned() },
        PreToolReply::Ask { .. } | PreToolReply::Pass => HookReply::Pass,
    };
    claude_hook::decision(&Value::Null, &reply)
}

/// The settings event the rail's entry goes under.
const EVENT: &str = "PreToolUse";

/// What Codex's status line shows while the hook runs.
const CODEX_STATUS: &str = "Checking with ward";

/// Claude Code's settings entry that runs `command` (`<ward> hook claude --pre-tool`) before
/// every tool call, for at most `timeout_s` seconds.
pub fn claude_pre_tool_entry(command: &str, timeout_s: u64) -> Value {
    json!({ "matcher": "*", "hooks": [{ "type": "command", "command": command, "timeout": timeout_s }] })
}

/// Codex's `hooks.json` entry that runs `command` (`<ward> hook codex --pre-tool`) before every
/// tool call, for at most `timeout_s` seconds. Codex reads `*` as every tool.
pub fn codex_pre_tool_entry(command: &str, timeout_s: u64) -> Value {
    json!({ "matcher": "*", "hooks": [{ "type": "command", "command": command, "timeout": timeout_s, "statusMessage": CODEX_STATUS }] })
}

/// Puts the rail's `PreToolUse` entry in Claude Code's `settings`, in place of any earlier ward
/// entry, and changes nothing else. `Ok(false)` when it is there already, unchanged; `Err`, with
/// `settings` unchanged, when they are not an object or their hooks are not in the usual shape.
pub fn install_claude_pre_tool(settings: &mut Value, command: &str, timeout_s: u64) -> Result<bool, String> {
    install(settings, "claude", claude_pre_tool_entry(command, timeout_s))
}

/// Removes the rail's `PreToolUse` entry from Claude Code's `settings`, and each list that
/// leaves empty. True when it removed one.
pub fn remove_claude_pre_tool(settings: &mut Value) -> bool {
    remove_ours(settings, "claude")
}

/// Puts the rail's `PreToolUse` entry in Codex's `hooks.json`, as [`install_claude_pre_tool`]
/// does for Claude Code.
pub fn install_codex_pre_tool(hooks: &mut Value, command: &str, timeout_s: u64) -> Result<bool, String> {
    install(hooks, "codex", codex_pre_tool_entry(command, timeout_s))
}

/// Removes the rail's `PreToolUse` entry from Codex's `hooks.json`.
pub fn remove_codex_pre_tool(hooks: &mut Value) -> bool {
    remove_ours(hooks, "codex")
}

/// A whole settings file for `claude --settings <file>` (`ward run claude`) that holds only the
/// rail's `PreToolUse` hook. Claude Code merges it over the user's settings for that one session,
/// so no settings file changes.
pub fn ephemeral_claude_settings(command: &str, timeout_s: u64) -> String {
    json!({ "hooks": { EVENT: [claude_pre_tool_entry(command, timeout_s)] } }).to_string()
}

/// A whole Codex `hooks.json` that holds only the rail's `PreToolUse` hook.
pub fn ephemeral_codex_hooks(command: &str, timeout_s: u64) -> String {
    json!({ "hooks": { EVENT: [codex_pre_tool_entry(command, timeout_s)] } }).to_string()
}

/// A hook the rail installed for `agent`, from any binary path: `<…/ward> hook <agent> --pre-tool`,
/// or the `agent-rail` binary from before the rename, so an install replaces that one in place.
fn ours(hook: &Value, agent: &str) -> bool {
    let suffix = format!(" hook {agent} --pre-tool");
    let Some(program) = hook.get("command").and_then(Value::as_str).and_then(|c| c.trim_end().strip_suffix(suffix.as_str())) else { return false };
    let program = program.trim().trim_matches('\'');
    matches!(program.rsplit('/').next(), Some("ward" | "agent-rail"))
}

/// A group that holds one of the rail's `agent` hooks.
fn holds_ours(group: &Value, agent: &str) -> bool {
    group.get("hooks").and_then(Value::as_array).is_some_and(|list| list.iter().any(|h| ours(h, agent)))
}

fn install(settings: &mut Value, agent: &str, entry: Value) -> Result<bool, String> {
    if !settings.is_object() {
        return Err("the settings are not a JSON object; left unchanged".to_owned());
    }
    if settings.get("hooks").is_some_and(|h| !h.is_object()) {
        return Err("`hooks` is not an object; left unchanged".to_owned());
    }
    let pointer = format!("/hooks/{EVENT}");
    if settings.pointer(&pointer).is_some_and(|p| !p.is_array()) {
        return Err(format!("`hooks.{EVENT}` is not a list; left unchanged"));
    }
    let current: Vec<&Value> = settings.pointer(&pointer).and_then(Value::as_array).map_or_else(Vec::new, |groups| groups.iter().filter(|g| holds_ours(g, agent)).collect());
    if current == [&entry] {
        return Ok(false);
    }
    remove_ours(settings, agent);
    let hooks = settings.as_object_mut().expect("checked above").entry("hooks").or_insert_with(|| json!({}));
    let groups = hooks.as_object_mut().expect("checked above").entry(EVENT).or_insert_with(|| json!([]));
    groups.as_array_mut().expect("checked above").push(entry);
    Ok(true)
}

/// Removes the rail's `agent` hooks from `PreToolUse`, and each group and list that leaves empty.
/// True when it removed one.
fn remove_ours(settings: &mut Value, agent: &str) -> bool {
    let Some(root) = settings.as_object_mut() else { return false };
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else { return false };
    let Some(groups) = hooks.get_mut(EVENT).and_then(Value::as_array_mut) else { return false };
    let mut removed = false;
    groups.retain_mut(|group| {
        let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) else { return true };
        let before = list.len();
        list.retain(|h| !ours(h, agent));
        removed |= list.len() != before;
        !(list.is_empty() && before > 0)
    });
    if groups.is_empty() {
        hooks.remove(EVENT);
    }
    if hooks.is_empty() {
        root.remove("hooks");
    }
    removed
}

/// The call in one line, `<tool>: <target>`, whole: nothing is cut, so the part that does harm
/// always shows. The shape matches [`claude_hook::summary`], which the rail's risk checks read
/// (`shell: <command>`, `Edit: <file>`). A shell command keeps its newlines and spaces, and an
/// argument list is quoted as a shell would need it. A patch names every file it touches, an MCP
/// call and any tool the rail does not know show their whole input. Control characters are kept;
/// check [`claude_hook::shows_as_is`] before showing a command as the text that runs.
pub fn extract_target_summary(tool_name: &str, tool_input: &Value) -> String {
    let arg = |k: &str| tool_input.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
    let whole = || match tool_input {
        Value::Null => tool_name.to_owned(),
        Value::Object(map) if map.is_empty() => tool_name.to_owned(),
        input => format!("{tool_name}: {input}"),
    };
    match tool_name {
        "Bash" => match tool_input.get("command") {
            Some(Value::Array(args)) if args.iter().all(Value::is_string) => {
                format!("shell: {}", args.iter().filter_map(Value::as_str).map(quote).collect::<Vec<_>>().join(" "))
            }
            _ => claude_hook::summary(tool_name, tool_input),
        },
        "apply_patch" => {
            let patch = ["command", "input", "patch"].into_iter().find_map(|k| tool_input.get(k).and_then(Value::as_str));
            match patch.map(patch_files).filter(|files| !files.is_empty()) {
                Some(files) => format!("apply_patch: {}", files.join(", ")),
                None => whole(),
            }
        }
        "Grep" | "Glob" => match (arg("pattern"), arg("path")) {
            (Some(pattern), Some(path)) => format!("{tool_name}: {pattern} in {path}"),
            (Some(pattern), None) => format!("{tool_name}: {pattern}"),
            _ => whole(),
        },
        // The rail never shows a notebook edit whole, so the hook's summary does not name it.
        "NotebookEdit" => arg("notebook_path").map_or_else(whole, |path| format!("{tool_name}: {path}")),
        _ if tool_name.starts_with("mcp__") => whole(),
        _ => {
            let summary = claude_hook::summary(tool_name, tool_input);
            if summary == tool_name { whole() } else { summary }
        }
    }
}

/// Every file a Codex patch touches, in order: `a.rs`, `b.rs (new)`, `c.rs (deleted)`,
/// `d.rs → e.rs`.
pub(crate) fn patch_files(patch: &str) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for line in patch.lines().map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        let header = |prefix: &str| line.strip_prefix(prefix).map(str::trim).filter(|p| !p.is_empty());
        if let Some(path) = header("*** Update File: ") {
            files.push(path.to_owned());
        } else if let Some(path) = header("*** Add File: ") {
            files.push(format!("{path} (new)"));
        } else if let Some(path) = header("*** Delete File: ") {
            files.push(format!("{path} (deleted)"));
        } else if let Some(to) = header("*** Move to: ")
            && let Some(last) = files.last_mut()
        {
            last.push_str(&format!(" → {to}"));
        }
    }
    files
}

/// `arg` as a POSIX shell reads it: as is when it holds nothing the shell would split or expand,
/// else in single quotes.
fn quote(arg: &str) -> String {
    if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "/-_.,:=@%+".contains(c)) {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}
