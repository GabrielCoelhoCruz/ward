//! Codex CLI control through its `PermissionRequest` hook (`ward hook codex`). The hook sends the
//! same [`HookRequest`] line as Claude Code's, marked [`Agent::Codex`](crate::claude_hook::Agent),
//! over the same socket, and prints the same decision. One difference shapes this module: Codex
//! shows its own prompt only after the hook returns, so an ask the rail cannot show whole passes
//! at once instead of waiting on the rail.

use serde_json::Value;

use crate::claude_hook::{self, Arrival, HookRequest};
use crate::context::{Change, DIFF_LINES, DiffLine};
use crate::{Ask, AskKind, Base, Board, Jump, Key, Millis, Reply, Route, Session, Shape, Tool, place_name};

/// The `originator` that Codex's terminal UI writes in its rollout's `session_meta` line.
/// `codex exec` writes `codex_exec`, and an app-server client (T3 Code, an IDE) its own name.
const TERMINAL_UI: &str = "codex-tui";

/// `first_line`, the first line of a Codex rollout file, says the session runs in Codex's
/// terminal UI. Only those are answered from the rail: T3 Code's Codex threads reach the rail
/// through its own feed, and `codex exec` has no prompt to fall back to.
pub fn terminal_session(first_line: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(first_line) else { return false };
    v.get("type").and_then(Value::as_str) == Some("session_meta") && v.pointer("/payload/originator").and_then(Value::as_str) == Some(TERMINAL_UI)
}

/// Puts the Codex ask `id` on its session's row, making the row. It passes when the rail cannot
/// answer it: a tool other than a shell command or a patch, a patch that does more than update
/// or add one file, a diff that `shows` says the row cannot show whole, or a session the user
/// removed.
pub fn arrive(board: &mut Board, req: &HookRequest, id: &str, now: Millis, shows: &dyn Fn(&Change) -> bool) -> Arrival {
    let Some((summary, change)) = shape_of(req) else { return Arrival::Pass };
    if req.session_id.is_empty() || change.as_ref().is_some_and(|c| !shows(c)) {
        return Arrival::Pass;
    }
    let key = Key::new(Tool::Codex, req.session_id.clone());
    let make = |k: &Key| {
        let mut s = Session::new(k.clone(), place_name(&req.cwd), req.cwd.clone(), Base::Running, now, Jump::Codex { pid: req.pid });
        s.pid = req.pid;
        s
    };
    let Some(s) = board.entry(key.clone(), make) else { return Arrival::Pass };
    s.transcript = req.transcript_path.clone();
    if let Some(title) = &req.title {
        s.title = title.clone();
    }
    let reply = Reply { route: Route::Codex { session: req.session_id.clone(), ask: id.to_owned() }, shape: Shape::Permission { always: vec![] } };
    s.asks.push(Ask { id: id.to_owned(), kind: AskKind::Approval, summary, since: now, live: true, reply: Some(reply) });
    claude_hook::hold(board, id, key, None, change, req.red_zone.clone());
    Arrival::Shown
}

/// The newest name of Codex thread `session` in `index`, the text of `$CODEX_HOME/session_index.jsonl`
/// (one `{"id", "thread_name", "updated_at"}` line each time a thread is named).
pub fn thread_name(index: &str, session: &str) -> Option<String> {
    index.lines().rev().find_map(|line| {
        let v: Value = serde_json::from_str(line).ok()?;
        (v.get("id")?.as_str()? == session).then(|| v.get("thread_name")?.as_str().map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned))?
    })
}

/// The ask's summary and, for a patch, its change. `None` for what the rail cannot show, and for
/// a command it cannot show as it will run ([`claude_hook::shows_as_is`]).
fn shape_of(req: &HookRequest) -> Option<(String, Option<Change>)> {
    let command = req.tool_input.get("command")?.as_str().filter(|c| !c.trim().is_empty())?;
    match req.tool_name.as_str() {
        "Bash" => claude_hook::shows_as_is(command).then(|| (claude_hook::summary("Bash", &req.tool_input), None)),
        "apply_patch" => {
            let change = patch_change(command, &req.cwd)?;
            Some((format!("apply_patch: {}", change.path), Some(change)))
        }
        _ => None,
    }
}

/// The change a Codex patch (`*** Begin Patch` … `*** End Patch`) makes, when it updates or adds
/// exactly one file in place. Its path is from `cwd`, the request's own folder, unless it is
/// absolute; each hunk keeps its `@@` header. `None` for anything else: several files, a move, a
/// delete, or a line the format does not allow. Lines past [`DIFF_LINES`] are left out; the
/// counts stay true.
pub fn patch_change(patch: &str, cwd: &str) -> Option<Change> {
    let mut lines = patch.lines().map(|l| l.strip_suffix('\r').unwrap_or(l)).skip_while(|l| l.trim().is_empty());
    if lines.next()? != "*** Begin Patch" {
        return None;
    }
    let (mut path, mut new_file, mut ended) = (None::<String>, false, false);
    let (mut diff, mut added, mut removed) = (Vec::new(), 0, 0);
    for line in lines {
        if ended {
            if line.trim().is_empty() {
                continue;
            }
            return None;
        }
        let header = |prefix: &str| line.strip_prefix(prefix).map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned);
        let file = header("*** Update File: ").map(|p| (p, false)).or_else(|| header("*** Add File: ").map(|p| (p, true)));
        if line == "*** End Patch" {
            ended = true;
        } else if line == "*** End of File" {
        } else if let Some((p, add)) = file {
            if path.is_some() {
                return None;
            }
            (path, new_file) = (Some(p), add);
        } else if line.starts_with("***") || path.is_none() {
            return None;
        } else if let Some(header) = line.strip_prefix("@@") {
            if new_file {
                return None;
            }
            // `@@ fn alpha` says where the hunk goes, so it shows; a bare `@@` is only a gap.
            match header.trim() {
                "" if diff.is_empty() || diff.last() == Some(&DiffLine::Gap) => {}
                "" => diff.push(DiffLine::Gap),
                header => diff.push(DiffLine::Hunk(header.to_owned())),
            }
        } else if let Some(text) = line.strip_prefix('+') {
            added += 1;
            diff.push(DiffLine::Add(text.to_owned()));
        } else if new_file {
            return None;
        } else if let Some(text) = line.strip_prefix('-') {
            removed += 1;
            diff.push(DiffLine::Del(text.to_owned()));
        } else if let Some(text) = line.strip_prefix(' ') {
            diff.push(DiffLine::Same(text.to_owned()));
        } else if line.is_empty() {
            diff.push(DiffLine::Same(String::new()));
        } else {
            return None;
        }
    }
    if !ended || added + removed == 0 {
        return None;
    }
    if diff.last() == Some(&DiffLine::Gap) {
        diff.pop();
    }
    diff.truncate(DIFF_LINES);
    let path = path?;
    let path = if path.starts_with('/') || cwd.is_empty() { path } else { format!("{}/{}", cwd.trim_end_matches('/'), path.trim_start_matches("./")) };
    Some(Change { path, lines: diff, added, removed })
}
