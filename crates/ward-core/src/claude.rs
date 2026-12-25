//! Claude Code feed: the snapshot from `claude agents --json --all`, the documented way to read
//! session state from outside Claude Code (https://code.claude.com/docs/en/agent-view).

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;

use crate::{Ask, AskKind, Base, Board, Health, Jump, Key, Millis, Problem, PromptTo, Session, Tool, claude_hook, place_name};

#[derive(Debug)]
pub struct SnapshotError(pub String);

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Replaces the board's Claude sessions with `json`, from the default config dir. On an error
/// the board is unchanged.
pub fn apply_snapshot(board: &mut Board, json: &str, now: Millis) -> Result<(), SnapshotError> {
    apply_snapshots(board, &[(None, Ok(json.to_owned()))], now)
}

/// A Claude Code config dir: `None` is the default `~/.claude`, else the `CLAUDE_CONFIG_DIR`.
pub type ConfigDir = Option<String>;

/// One `claude agents --json --all` per config dir: its output, or why the read failed.
pub type Snapshots = Vec<(ConfigDir, Result<String, String>)>;

/// What the feed knows of one config dir.
#[derive(Clone, Debug)]
pub struct DirRead {
    pub dir: ConfigDir,
    /// The last output of `claude agents --json --all`, or why the read failed. `None` while a read
    /// runs and the last answer may no longer hold: the dir's rows stay as they are.
    pub answer: Option<Result<String, String>>,
    /// When the answer was last known to hold.
    pub taken: Millis,
}

/// The config dirs to read, default first. `env` is `CLAUDE_CONFIG_DIR` in the rail's own
/// environment. `found` lists each entry in the home folder with whether it is a directory
/// with a `sessions/` folder, where Claude Code registers its running sessions: only a
/// `.claude-*` entry with one counts, so backups and files named alike are left alone.
pub fn config_dirs(home: &str, env: Option<&str>, found: &[(String, bool)]) -> Vec<ConfigDir> {
    let home = home.trim_end_matches('/');
    let default = format!("{home}/.claude");
    let mut dirs: Vec<ConfigDir> = vec![None];
    let mut add = |path: String| {
        let dir = (path != default).then_some(path);
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    if let Some(env) = env.map(|e| e.trim_end_matches('/')).filter(|e| !e.is_empty()) {
        add(env.to_owned());
    }
    let mut names: Vec<&String> = found.iter().filter(|(name, sessions)| *sessions && name.starts_with(".claude-")).map(|(name, _)| name).collect();
    names.sort();
    for name in names {
        add(format!("{home}/{name}"));
    }
    dirs
}

/// Applies one `claude agents --json --all` result per config dir. A session listed by two
/// dirs keeps the first. A dir whose read failed keeps its rows, marked stale, and the feed says
/// which dir it could not read ([`Board::partial`]); the board is unchanged, and this is an
/// error, only when every dir failed.
pub fn apply_snapshots(board: &mut Board, snapshots: &[(ConfigDir, Result<String, String>)], now: Millis) -> Result<(), SnapshotError> {
    apply_snapshots_hiding(board, snapshots, &BTreeSet::new(), now)
}

/// [`apply_snapshots`], leaving out the sessions in `hidden`: those T3 Code runs, which it shows
/// as its own threads.
pub fn apply_snapshots_hiding(board: &mut Board, snapshots: &[(ConfigDir, Result<String, String>)], hidden: &BTreeSet<String>, now: Millis) -> Result<(), SnapshotError> {
    let reads: Vec<DirRead> = snapshots.iter().map(|(dir, answer)| DirRead { dir: dir.clone(), answer: Some(answer.clone()), taken: now }).collect();
    apply_reads(board, &reads, hidden, now)
}

/// [`apply_snapshots_hiding`] for dirs read at different times: each dir's answer counts as of when
/// it was taken, and a dir still being read is unknown, neither empty nor failed. While none has
/// answered and one still may, the feed's health stays as it was.
pub fn apply_reads(board: &mut Board, reads: &[DirRead], hidden: &BTreeSet<String>, now: Millis) -> Result<(), SnapshotError> {
    let mut parsed = Vec::new();
    let mut failed = Vec::new();
    let mut running = Vec::new();
    let mut first_error = None;
    for DirRead { dir, answer, taken } in reads {
        let Some(result) = answer else {
            running.push(dir);
            continue;
        };
        let entries = result.as_ref().map_err(|e| SnapshotError(e.clone())).and_then(|json| {
            let value: Value = serde_json::from_str(json.trim()).map_err(|e| SnapshotError(format!("not JSON: {e}")))?;
            value.as_array().cloned().ok_or_else(|| SnapshotError("expected a JSON array".into()))
        });
        match entries {
            Ok(entries) => parsed.push((dir, entries, (*taken).min(now))),
            Err(e) => {
                failed.push(dir.clone());
                first_error.get_or_insert(e);
            }
        }
    }
    let live = matches!(board.health(Tool::Claude), Health::Live { .. });
    if parsed.is_empty() {
        match first_error {
            Some(e) if running.is_empty() => return Err(e),
            _ if !running.is_empty() && !live => return Ok(()),
            _ => {}
        }
    }

    // Some dir answered, so the feed is live; the rows of the dirs that did not go stale below.
    let was_down = matches!(board.health(Tool::Claude), Health::Down { .. });
    if !live {
        let since = parsed.iter().map(|(_, _, taken)| *taken).max().unwrap_or(now);
        board.set_health(Tool::Claude, Health::Live { since });
    }
    // Two dirs can share their sessions, and their reads land apart: while either shows a session
    // waiting, the other's answer does not take its hook's ask away.
    let waiting: BTreeSet<String> = parsed.iter().flat_map(|(_, entries, _)| entries).filter(|e| ask_of(e).1.is_some()).filter_map(identity).collect();
    let mut seen = Vec::new();
    for (dir, entries, taken) in &parsed {
        for entry in entries {
            let Some(id) = identity(entry) else { continue };
            if hidden.contains(&id) {
                continue;
            }
            let key = Key::new(Tool::Claude, id);
            if seen.contains(&key) {
                continue;
            }
            seen.push(key.clone());
            let waits = waiting.contains(&key.id);
            apply_entry(board, key, entry, dir, waits, *taken);
        }
    }
    let read: Vec<&ConfigDir> = reads.iter().map(|r| &r.dir).collect();
    let oldest = parsed.iter().map(|(_, _, taken)| *taken).min().unwrap_or(now);
    for key in board.keys(Tool::Claude) {
        // A row that names no dir may belong to any of them.
        let config = board.get(&key).filter(|s| s.jump != Jump::None).map(|s| config_of(&s.jump));
        let unknown = config.as_ref().map_or(!running.is_empty(), |c| running.contains(&c));
        if unknown && !seen.contains(&key) {
            if was_down && let Some(s) = board.get_mut(&key) {
                s.stale = true;
            }
            continue;
        }
        let taken = parsed.iter().find(|(dir, ..)| Some(*dir) == config.as_ref()).map_or(oldest, |(_, _, taken)| *taken);
        let kept = board.get(&key).is_some_and(|s| failed.contains(&config_of(&s.jump)));
        // A session from a config dir no poll reads is never listed: only its hook ending
        // takes its ask away.
        let unread = board.get(&key).is_some_and(|s| !read.contains(&&config_of(&s.jump)));
        if unread && claude_hook::holds(board, &key) {
            continue;
        }
        // A session with an ask from its hook may not be listed yet.
        if !seen.contains(&key) && !kept && !claude_hook::settle(board, &key, false, taken) {
            board.remove(&key);
        } else if let Some(s) = board.get_mut(&key) {
            s.stale = kept && !seen.contains(&key);
        }
    }
    let note = first_error.filter(|_| !failed.is_empty()).map(|e| {
        let dirs: Vec<&str> = failed.iter().map(|d| d.as_deref().unwrap_or("~/.claude")).collect();
        Problem::from(format!("could not read {}: {e}. Its sessions may be out of date.", dirs.join(", ")))
    });
    board.set_partial(Tool::Claude, note);
    Ok(())
}

fn config_of(jump: &Jump) -> ConfigDir {
    match jump {
        Jump::ClaudeAttach { config, .. } | Jump::ClaudeSession { config, .. } => config.clone(),
        _ => None,
    }
}

/// A session's `sessionId`, which its hook also sends, else its short `id`.
fn identity(entry: &Value) -> Option<String> {
    let s = |k: &str| entry.get(k).and_then(Value::as_str).map(str::to_owned);
    s("sessionId").or_else(|| s("id"))
}

/// How old a background session must be before a block that the rail did not see begin is
/// treated as abandoned.
const ABANDONED_AFTER: Millis = 24 * 60 * 60 * 1000;

/// `waits`: some dir lists the session as waiting.
fn apply_entry(board: &mut Board, key: Key, entry: &Value, config: &ConfigDir, waits: bool, now: Millis) {
    let s = |k: &str| entry.get(k).and_then(Value::as_str);
    let cwd = s("cwd").unwrap_or_default().to_owned();
    let title = s("name").map(str::to_owned).unwrap_or_else(|| place_name(&cwd));
    let pid = entry.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok());
    let (jump, prompt) = match s("kind") {
        // `claude attach` takes the short id.
        Some("background") => (Jump::ClaudeAttach { id: s("id").unwrap_or(&key.id).to_owned(), config: config.clone() }, None),
        _ => {
            let prompt = pid.map(|pid| PromptTo::Claude { session: key.id.clone(), pid: Some(pid), config: config.clone() });
            (Jump::ClaudeSession { session: key.id.clone(), cwd: cwd.clone(), pid, config: config.clone() }, prompt)
        }
    };

    let (base, ask) = ask_of(entry);
    let started = entry.get("startedAt").and_then(Value::as_u64);
    let background = s("kind") == Some("background");
    let first_sight = board.get(&key).is_none();
    // Asks from the session's hook stand in for the poll's own; the poll only says when the
    // session stopped waiting. Just after the rail answered, a poll that still shows the wait is behind.
    let held = claude_hook::settle(board, &key, waits, now);
    let quiet = claude_hook::quiet(board, &key, now);
    let Some(session) = board.entry(key, |k| Session::new(k.clone(), title.clone(), cwd.clone(), Base::Idle, now, Jump::None)) else {
        return;
    };
    // The snapshot does not say when a block or an end happened. A background session that
    // started long ago and that the rail never saw working is old news, not a request for you.
    let watched = session.base != Base::Idle || !session.asks.is_empty();
    let old = started.is_some_and(|t| now.saturating_sub(t) > ABANDONED_AFTER);
    let news = ask.is_some() || matches!(base, Base::Error | Base::Done);
    let (base, ask) = if background && old && news && !watched { (Base::Idle, None) } else { (base, ask) };
    session.title = title;
    session.dir = cwd;
    session.jump = jump;
    session.pid = pid;
    session.prompt = prompt;

    // An idle session counts as done only when the rail saw it work first.
    let base = if base == Base::Idle && session.base == Base::Running { Base::Done } else { base };
    let base = if base == Base::Idle && session.base == Base::Done { Base::Done } else { base };
    session.set_base(base, now);
    // A session the rail meets mid-run has run since it started, not since this poll.
    if first_sight && let Some(t) = started.filter(|t| *t <= now) {
        session.since = t;
    }

    match ask {
        _ if held || quiet => session.asks.retain(claude_hook::is_hook),
        Some((kind, reason)) => {
            let id = format!("{}:{reason}", session.key.id);
            if session.asks.first().map(|a| a.id.as_str()) != Some(id.as_str()) {
                session.asks = vec![Ask { id, kind, summary: reason, since: now, live: false, reply: None }];
            }
        }
        None => session.asks.clear(),
    }
}

fn ask_of(entry: &Value) -> (Base, Option<(AskKind, String)>) {
    let s = |k: &str| entry.get(k).and_then(Value::as_str);
    classify(s("state"), s("status"), s("waitingFor"))
}

/// Maps the documented `state`, `status` and `waitingFor` values to a base state and an ask.
fn classify(state: Option<&str>, status: Option<&str>, waiting_for: Option<&str>) -> (Base, Option<(AskKind, String)>) {
    let ask = |reason: Option<&str>| {
        let reason = reason.unwrap_or("needs you").to_owned();
        let kind = match reason.as_str() {
            "permission prompt" | "sandbox request" | "worker request" => AskKind::Approval,
            _ => AskKind::Input,
        };
        Some((kind, reason))
    };
    match state {
        Some("working") => (Base::Running, None),
        Some("blocked") => (Base::Running, ask(waiting_for)),
        Some("done") => (Base::Done, None),
        Some("failed") => (Base::Error, None),
        Some("stopped") => (Base::Idle, None),
        _ => match status {
            Some("busy") => (Base::Running, None),
            Some("waiting") => (Base::Running, ask(waiting_for)),
            _ => (Base::Idle, None),
        },
    }
}

/// What Claude Code writes to `<config>/sessions/<pid>.json` for a running session.
#[derive(Debug, Deserialize)]
pub struct SessionFile {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    /// `t3-code` for a session T3 Code runs.
    pub entrypoint: Option<String>,
    /// `idle`, `busy` or `waiting`.
    pub status: Option<String>,
}

/// Parses a session file; `None` when it is not one.
pub fn session_file(json: &str) -> Option<SessionFile> {
    serde_json::from_str(json).ok()
}
