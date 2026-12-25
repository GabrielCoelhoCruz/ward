//! Claude Code control through a `PermissionRequest` hook (`ward hook claude`). The hook
//! sends Claude's ask to the rail as one [`HookRequest`] line over a Unix socket and blocks for
//! one [`HookReply`] line; the rail shows the ask on the session's row while the hook holds it.
//! Claude's own dialog shows at the same time, and the first answer wins.
//!
//! Codex's hook (`ward hook codex`) sends the same line with [`Agent::Codex`]; the rail puts its
//! ask on the board with [`crate::codex_hook::arrive`]. The held asks, the answers and the hook's
//! output are shared.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::context::{self, Change};
use crate::{Answer, Ask, AskKind, Base, Board, Choice, Jump, Key, Millis, Reply, Route, Session, Shape, Tool, place_name};

/// The tool whose hook sent a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    /// Also every line from a hook older than Codex support, which sends no `agent`.
    #[default]
    Claude,
    Codex,
}

/// What the hook sends: the fields of the tool's hook input that the rail reads (its own extra
/// fields are ignored), plus what the hook knows from its environment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HookRequest {
    #[serde(default)]
    pub agent: Agent,
    pub session_id: String,
    #[serde(default)]
    pub cwd: String,
    pub tool_name: String,
    #[serde(default)]
    pub tool_input: Value,
    /// The session's `CLAUDE_CONFIG_DIR`; `None` for the default `~/.claude`.
    #[serde(default)]
    pub config: Option<String>,
    /// The tool's process: Claude Code's `CLAUDE_PID`, or the Codex process that ran the hook.
    #[serde(default)]
    pub pid: Option<u32>,
    /// The session's transcript, as the tool's hook input names it.
    #[serde(default)]
    pub transcript_path: Option<String>,
    /// The session's name, when the hook finds one (Codex's thread name).
    #[serde(default)]
    pub title: Option<String>,
    /// What the policy calls this call where it runs, when Red Zone (`scope escape`, `protected
    /// branch push`): the rail fills it from the call's folder. It only ever adds a confirm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red_zone: Option<String>,
}

/// What the rail answers. `Pass`: the rail will not answer, so the hook prints nothing and
/// Claude's dialog decides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "lowercase")]
pub enum HookReply {
    Allow,
    Deny { message: String },
    /// A question's answers, keyed by the question's text.
    Answer { answers: BTreeMap<String, String> },
    Pass,
}

/// A line that is no hook's ask, on the same socket: `ward try` sends `{"ward":"demo"}` and the
/// rail answers `{"ward":"shown"}` once the demo ask is on its board.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ward", rename_all = "lowercase")]
pub enum Control {
    Demo,
    Shown,
}

/// A poll that does not show the session waiting clears a hook's ask only once a poll has seen
/// it wait, or once the ask is this old: a poll read just before the ask arrived must not clear it.
/// `claude agents` shows the wait about 1 s after the hook starts (proof/control/w2/e2e-steps.txt),
/// and the rail reads `claude agents` again within about 0.5 s of a session file change.
pub const GRACE_MS: Millis = 8_000;

/// After the rail answers, polls that still show the session waiting are this long behind.
pub const QUIET_MS: Millis = 8_000;

/// The text the agent gets for a deny sent with no reason.
const DENIED: &str = "The user denied this from ward.";

/// The asks that hooks hold open.
#[derive(Default)]
pub(crate) struct Hooks {
    held: BTreeMap<String, Held>,
    /// Asks the rail cleared without answering; their hooks must be told to pass.
    dropped: Vec<String>,
    /// Rows the rail just answered, until when a poll's "waiting" is old news.
    quiet: BTreeMap<Key, Millis>,
}

struct Held {
    key: Key,
    /// The config dir the hook named, for a row whose jump names none.
    config: Option<String>,
    /// A poll has seen the session wait since the ask arrived.
    seen_waiting: bool,
    /// The change a file edit makes, from this call's own input.
    change: Option<Change>,
    /// The policy's Red Zone category for the call where it runs ([`HookRequest::red_zone`]).
    red_zone: Option<String>,
}

/// What [`arrive`] did with an ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrival {
    /// On its row, answerable.
    Shown,
    /// The rail will not answer it: tell the hook to pass.
    Pass,
}

/// Puts the ask `id` from a hook on its session's row, making the row when `claude agents` has
/// not listed the session yet. A question the rail cannot answer in one click, and a session the
/// user removed, pass.
pub fn arrive(board: &mut Board, req: &HookRequest, id: &str, now: Millis) -> Arrival {
    arrive_with(board, req, change_of(req), id, now)
}

/// The change `req`'s file edit makes to the file as it is now. It reads the file and diffs it,
/// which takes milliseconds for a long one, so the rail runs it off the UI thread. `None` for any
/// other call, for an edit the rail cannot read, and for an ask [`arrive`] would pass.
pub fn change_of(req: &HookRequest) -> Option<Change> {
    shape_of(req)?;
    context::claude_change(&req.tool_name, &req.tool_input, &req.cwd)
}

/// [`arrive`] with `change`: [`change_of`] this same `req`, or `None` when it was not made in time,
/// which shows as an edit the rail cannot read.
pub fn arrive_with(board: &mut Board, req: &HookRequest, change: Option<Change>, id: &str, now: Millis) -> Arrival {
    let Some((kind, summary, shape)) = shape_of(req) else { return Arrival::Pass };
    let key = Key::new(Tool::Claude, req.session_id.clone());
    let jump = match req.pid {
        Some(pid) => Jump::ClaudeSession { session: req.session_id.clone(), cwd: req.cwd.clone(), pid: Some(pid), config: req.config.clone() },
        None => Jump::None,
    };
    let make = |k: &Key| Session::new(k.clone(), place_name(&req.cwd), req.cwd.clone(), Base::Running, now, jump);
    let Some(s) = board.entry(key.clone(), make) else { return Arrival::Pass };
    // The poll's own ask for this wait has no buttons; the hook's ask stands in for it.
    s.asks.retain(is_hook);
    s.set_base(Base::Running, now);
    let reply = Reply { route: Route::Claude { session: req.session_id.clone(), ask: id.to_owned() }, shape };
    s.asks.push(Ask { id: id.to_owned(), kind, summary, since: now, live: true, reply: Some(reply) });
    board.hooks.quiet.remove(&key);
    hold(board, id, key, req.config.clone(), change, req.red_zone.clone());
    Arrival::Shown
}

/// Records that a hook holds ask `id` on `key`'s row, with the config dir it named, the change it
/// makes and its Red Zone category.
pub(crate) fn hold(board: &mut Board, id: &str, key: Key, config: Option<String>, change: Option<Change>, red_zone: Option<String>) {
    board.hooks.held.insert(id.to_owned(), Held { key, config, seen_waiting: false, change, red_zone });
}

/// The policy's Red Zone category for the held ask `id`, when it judged the call Red Zone.
pub fn red_zone<'a>(board: &'a Board, id: &str) -> Option<&'a str> {
    board.hooks.held.get(id)?.red_zone.as_deref()
}

/// The change the held file edit `id` makes, built from its own hook input, so a parallel call
/// in the same turn never lends it another call's diff. `None` for any other ask, and for an
/// edit whose input the rail cannot read.
pub fn change<'a>(board: &'a Board, id: &str) -> Option<&'a Change> {
    board.hooks.held.get(id)?.change.as_ref()
}

/// The rail's answer to `id` reached its hook.
pub fn answered(board: &mut Board, id: &str, rejected: bool, now: Millis) {
    let Some(held) = board.hooks.held.remove(id) else { return };
    board.answer_ask(&held.key, id, rejected, now);
    drop_hook_only_row(board, &held.key);
    board.hooks.quiet.insert(held.key, now + QUIET_MS);
}

/// The hook holding `id` went away (killed, timed out, or done after a pass).
pub fn closed(board: &mut Board, id: &str) {
    let Some(held) = board.hooks.held.remove(id) else { return };
    if let Some(s) = board.get_mut(&held.key) {
        s.asks.retain(|a| a.id != id);
    }
    drop_hook_only_row(board, &held.key);
}

/// Removes a Codex row with no ask left: no feed would ever move it on from Working.
fn drop_hook_only_row(board: &mut Board, key: &Key) {
    if key.tool == Tool::Codex && board.get(key).is_some_and(|s| s.asks.is_empty()) {
        board.remove(key);
    }
}

/// Takes the asks the rail cleared without answering since the last call.
pub fn take_dropped(board: &mut Board) -> Vec<String> {
    std::mem::take(&mut board.hooks.dropped)
}

/// Settles `key`'s hook asks against a poll that saw the session `waiting` or not. An ask
/// leaves when the poll no longer shows a wait it saw, or shows none past [`GRACE_MS`]: someone
/// answered in the terminal. True while asks remain.
pub(crate) fn settle(board: &mut Board, key: &Key, waiting: bool, now: Millis) -> bool {
    let ids: Vec<String> = board.hooks.held.iter().filter(|(_, h)| &h.key == key).map(|(id, _)| id.clone()).collect();
    let mut left = false;
    for id in ids {
        let since = board.get(key).and_then(|s| s.asks.iter().find(|a| a.id == id)).map_or(0, |a| a.since);
        let held = board.hooks.held.get_mut(&id).expect("listed above");
        if waiting {
            held.seen_waiting = true;
        }
        if waiting || (!held.seen_waiting && now.saturating_sub(since) < GRACE_MS) {
            left = true;
            continue;
        }
        board.hooks.held.remove(&id);
        board.hooks.dropped.push(id.clone());
        if let Some(s) = board.get_mut(key) {
            s.asks.retain(|a| a.id != id);
        }
    }
    left
}

/// A hook holds an ask of `key`'s.
pub(crate) fn holds(board: &Board, key: &Key) -> bool {
    board.hooks.held.values().any(|h| &h.key == key)
}

/// The config dir a hook that holds an ask of `key`'s named.
pub(crate) fn held_config(board: &Board, key: &Key) -> Option<String> {
    board.hooks.held.values().filter(|h| &h.key == key).find_map(|h| h.config.clone())
}

/// The rail answered `key` so recently that a poll showing it waiting is behind.
pub(crate) fn quiet(board: &Board, key: &Key, now: Millis) -> bool {
    board.hooks.quiet.get(key).is_some_and(|until| now < *until)
}

/// An ask a hook holds, as opposed to a poll's.
pub(crate) fn is_hook(ask: &Ask) -> bool {
    matches!(&ask.reply, Some(Reply { route: Route::Claude { .. }, .. }))
}

/// The ask's kind, its summary and what answers it. `None` for a question that needs the
/// terminal (more than one question, several picks, or no options), for a command the rail
/// cannot show as it will run, and for a tool whose input the row does not show whole.
fn shape_of(req: &HookRequest) -> Option<(AskKind, String, Shape)> {
    if req.tool_name == "Bash" && !shows_as_is(req.tool_input.get("command").and_then(Value::as_str).unwrap_or_default()) {
        return None;
    }
    if req.tool_name != "AskUserQuestion" {
        return shows_whole(&req.tool_name, &req.tool_input)
            .then(|| (AskKind::Approval, summary(&req.tool_name, &req.tool_input), Shape::Permission { always: vec![] }));
    }
    let [q] = req.tool_input.get("questions")?.as_array()?.as_slice() else { return None };
    if q.get("multiSelect").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let question = q.get("question")?.as_str()?.to_owned();
    let choices: Vec<Choice> = q
        .get("options")?
        .as_array()?
        .iter()
        .filter_map(|o| o.get("label")?.as_str().filter(|l| !l.trim().is_empty()))
        .map(|label| Choice { value: label.to_owned(), label: label.to_owned() })
        .collect();
    if choices.is_empty() {
        return None;
    }
    Some((AskKind::Input, question.clone(), Shape::Question { field: question.clone(), question, choices, custom: false }))
}

/// The tools the rail shows whole, each with the input its summary shows and the inputs that
/// only tune how it runs. An edit's text shows in its diff. Any other tool or input (an MCP
/// call's arguments, a plan, `dangerouslyDisableSandbox`) is not on the row, so its ask passes to
/// Claude Code's own dialog.
const SHOWN: &[(&str, &str, &[&str])] = &[
    ("Bash", "command", &["description", "timeout", "run_in_background"]),
    ("Edit", "file_path", &["old_string", "new_string", "replace_all"]),
    ("MultiEdit", "file_path", &["edits"]),
    ("Write", "file_path", &["content"]),
    ("Read", "file_path", &["offset", "limit", "pages"]),
    ("Glob", "pattern", &["path"]),
    ("Grep", "pattern", &["path", "glob", "type", "output_mode", "-i", "-n", "-A", "-B", "-C", "multiline", "head_limit", "offset"]),
    ("WebFetch", "url", &["prompt"]),
    ("WebSearch", "query", &["allowed_domains", "blocked_domains"]),
];

/// `tool`'s ask shows whole on its row: [`SHOWN`] lists the tool, its shown input is text, and
/// it has no input [`SHOWN`] does not name.
fn shows_whole(tool: &str, input: &Value) -> bool {
    let Some((_, main, tuning)) = SHOWN.iter().find(|(t, _, _)| *t == tool) else { return false };
    let Some(fields) = input.as_object() else { return false };
    fields.get(*main).is_some_and(Value::is_string) && fields.keys().all(|k| k == main || tuning.contains(&k.as_str()))
}

/// `shell: <command>` for Bash, with the command exactly as it will run (newlines and indents
/// kept: the risk check and the rail read this text), else `<tool>: <the input [`SHOWN`] shows>`,
/// else the tool.
pub fn summary(tool: &str, input: &Value) -> String {
    if tool == "Bash" {
        return format!("shell: {}", input.get("command").and_then(Value::as_str).unwrap_or_default());
    }
    let main = SHOWN.iter().find(|(t, _, _)| *t == tool).and_then(|(_, k, _)| input.get(*k)?.as_str()).map(str::trim).filter(|v| !v.is_empty());
    match main {
        Some(main) => format!("{tool}: {main}"),
        None => tool.to_owned(),
    }
}

/// `command` reads on the rail exactly as it runs. A control character other than a newline (a
/// carriage return, a tab, an escape), a line or paragraph separator, and a character that draws
/// nothing (Unicode's default-ignorable code points: joiners, fillers, direction marks,
/// variation selectors, tags) can make the text on screen read as another command, so an ask
/// holding one passes to the tool's own dialog.
pub fn shows_as_is(command: &str) -> bool {
    !command.chars().any(|c| (c.is_control() && c != '\n') || matches!(c, '\u{2028}' | '\u{2029}') || ignorable(c))
}

/// Unicode 16's `Default_Ignorable_Code_Point`, which a font draws as nothing.
fn ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// The hook reply for `answer` to `reply`, or why it does not fit.
pub fn hook_reply(reply: &Reply, answer: &Answer) -> Result<HookReply, String> {
    let misfit = || Err("that answer does not fit this request".to_owned());
    match (&reply.shape, answer) {
        (Shape::Permission { .. }, Answer::Allow) => Ok(HookReply::Allow),
        (Shape::Permission { .. }, Answer::Deny { reason }) => {
            let message = reason.as_deref().map(str::trim).filter(|r| !r.is_empty()).unwrap_or(DENIED);
            Ok(HookReply::Deny { message: message.to_owned() })
        }
        (Shape::Permission { .. }, Answer::AllowAlways) => Err(format!("{} takes no Always from the rail", reply.route.tool().label())),
        (Shape::Question { question, choices, .. }, Answer::Choose(value)) if choices.iter().any(|c| &c.value == value) => {
            Ok(HookReply::Answer { answers: [(question.clone(), value.clone())].into() })
        }
        (Shape::Question { question, custom: true, .. }, Answer::Text(text)) if !text.trim().is_empty() => {
            Ok(HookReply::Answer { answers: [(question.clone(), text.trim().to_owned())].into() })
        }
        _ => misfit(),
    }
}

/// What the hook prints, from the tool input it was given. Claude Code and Codex read the same
/// format. `None` on a pass: no output leaves the decision to the tool's own dialog.
pub fn decision(tool_input: &Value, reply: &HookReply) -> Option<String> {
    let decision = match reply {
        HookReply::Pass => return None,
        HookReply::Allow => json!({ "behavior": "allow" }),
        HookReply::Deny { message } => json!({ "behavior": "deny", "message": message }),
        HookReply::Answer { answers } => {
            let mut input = tool_input.as_object().cloned().unwrap_or_default();
            input.insert("answers".into(), json!(answers));
            json!({ "behavior": "allow", "updatedInput": input })
        }
    };
    Some(json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } }).to_string())
}
