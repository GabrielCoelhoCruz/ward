//! `ward audit [--days N] [--json] [--examples]`: scans local history of Claude Code, Codex CLI
//! and OpenCode (`ward_core::audit_v2`) to measure both manual approval friction on harmless work
//! and risky actions that ran with zero prompts. Reads local files and `sqlite3 -readonly` only;
//! no network, no path or secret leaks.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use ward_core::Millis;
use ward_core::audit_v2::{AuditReport, AuditSource, AuditTally, Decision, OpenCodeRecord, scan_claude_jsonl, scan_codex_jsonl, scan_opencode_records};

use crate::feeds;

const USAGE: &str = "usage: ward audit [--days N] [--json] [--examples]";
/// A transcript larger than this is skipped with a note: no real session comes near it.
const FILE_CAP: u64 = 1 << 30;
/// How long `sqlite3` may take, and how much it may print.
const SQLITE_DEADLINE: Duration = Duration::from_secs(120);
const SQLITE_CAP: usize = 512 << 20;

#[derive(Debug, PartialEq, Eq)]
struct Options {
    days: u64,
    json: bool,
    examples: bool,
}

fn options(args: &[&str]) -> Result<Options, String> {
    let mut o = Options { days: 30, json: false, examples: false };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match *arg {
            "--json" => o.json = true,
            "--examples" => o.examples = true,
            "--days" => o.days = args.next().and_then(|d| d.parse().ok()).filter(|d| (1..=3650).contains(d)).ok_or("--days needs a number of days from 1 to 3650")?,
            other => return Err(format!("unknown option `{other}`")),
        }
    }
    Ok(o)
}

/// Where each tool keeps its history.
pub struct Sources {
    /// Claude Code config dirs; each holds `projects/<project>/<session>.jsonl`.
    pub claude: Vec<PathBuf>,
    pub opencode_db: PathBuf,
    /// Codex sessions dir (`$CODEX_HOME/sessions`, else `~/.codex/sessions`).
    pub codex: PathBuf,
}

impl Sources {
    fn on_this_mac() -> Self {
        let home = home();
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
        let codex_home = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map_or_else(|| home.join(".codex"), PathBuf::from);
        Self {
            claude: feeds::claude_dirs().iter().map(feeds::config_path).collect(),
            opencode_db: data.join("opencode/opencode.db"),
            codex: codex_home.join("sessions"),
        }
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

pub fn run(args: &[&str]) {
    let o = options(args).unwrap_or_else(|e| {
        eprintln!("ward audit: {e}\n{USAGE}");
        std::process::exit(2);
    });
    let report = collect(&Sources::on_this_mac(), o.days, feeds::now_ms());
    let home_str = home().to_string_lossy().into_owned();
    let home_opt = (!home_str.is_empty()).then_some(home_str.as_str());
    if o.json {
        println!("{}", report.render_json(o.examples, home_opt));
    } else {
        print!("{}", report.render_text(o.examples, home_opt));
    }
}

/// Reads every source for the `days` before `now`.
pub fn collect(sources: &Sources, days: u64, now: Millis) -> AuditReport {
    let since = now.saturating_sub(days * 86_400_000);
    let mut report = AuditReport { days, ..AuditReport::default() };

    let claude_files: Vec<PathBuf> = sources.claude.iter().flat_map(|dir| transcripts(&dir.join("projects"), since)).collect();
    if !claude_files.is_empty() {
        let mut tally = AuditTally::new(AuditSource::ClaudeCode);
        let mut big = 0;
        for file in &claude_files {
            match read_text_capped(file) {
                Ok(text) => {
                    let sid = file.file_stem().and_then(|s| s.to_str()).unwrap_or("claude");
                    scan_claude_jsonl(sid, &text, since, &mut tally);
                }
                Err(Skip::Big) => big += 1,
                Err(Skip::Unreadable) => {}
            }
        }
        if big > 0 {
            report.notes.push(format!("Claude Code: skipped {big} transcripts over 1 GB"));
        }
        report.tallies.push(tally);
    }

    let codex_files = transcripts(&sources.codex, since);
    if !codex_files.is_empty() {
        let mut tally = AuditTally::new(AuditSource::Codex);
        let mut big = 0;
        for file in &codex_files {
            match read_text_capped(file) {
                Ok(text) => {
                    let sid = file.file_stem().and_then(|s| s.to_str()).unwrap_or("codex");
                    scan_codex_jsonl(sid, &text, since, &mut tally);
                }
                Err(Skip::Big) => big += 1,
                Err(Skip::Unreadable) => {}
            }
        }
        if big > 0 {
            report.notes.push(format!("Codex: skipped {big} rollouts over 1 GB"));
        }
        report.tallies.push(tally);
    }

    if sources.opencode_db.is_file() {
        let mut tally = AuditTally::new(AuditSource::OpenCode);
        match read_opencode(&sources.opencode_db, since).and_then(|json| parse_opencode_records(&json)) {
            Ok(records) => {
                scan_opencode_records(&records, since, &mut tally);
                report.tallies.push(tally);
            }
            Err(why) => report.notes.push(format!("OpenCode: database not read ({why})")),
        }
    }

    report
}

/// Every `.jsonl` under `dir` (subagents' transcripts included) changed since `since`: an older
/// file holds no call inside the window.
fn transcripts(dir: &Path, since: Millis) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|e| e == "jsonl") && changed_since(&path, since) {
                out.push(path);
            }
        }
    }
    out
}

fn changed_since(path: &Path, since: Millis) -> bool {
    let changed = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    changed.is_some_and(|d| d.as_millis() >= u128::from(since))
}

enum Skip {
    Big,
    Unreadable,
}

fn read_text_capped(path: &Path) -> Result<String, Skip> {
    let bytes = std::fs::metadata(path).map_err(|_| Skip::Unreadable)?.len();
    if bytes > FILE_CAP {
        return Err(Skip::Big);
    }
    std::fs::read_to_string(path).map_err(|_| Skip::Unreadable)
}

/// OpenCode 2.x keeps each message as JSON in `session_message.data`; read tracked tool calls
/// (`shell`, `bash`, `read`, `edit`, `write`, `patch`, `glob`, `grep`, `list`). A failure returns
/// a fixed message so the database path never reaches the report.
fn read_opencode(db: &Path, since: Millis) -> Result<String, &'static str> {
    let query = format!(
        "select m.session_id as session, m.time_created as time_ms, \
         json_extract(c.value, '$.name') as tool, \
         json_extract(c.value, '$.state.input') as input \
         from session_message m, json_each(m.data, '$.content') c \
         where m.type = 'assistant' and m.time_created >= {since} \
         and json_extract(c.value, '$.type') = 'tool' \
         and json_extract(c.value, '$.name') in ('shell', 'bash', 'read', 'edit', 'write', 'patch', 'glob', 'grep', 'list')"
    );
    let mut cmd = Command::new(feeds::find_bin("sqlite3"));
    cmd.args(["-readonly", "-json"]).arg(db).arg(query);
    let done = feeds::run_within(cmd, SQLITE_DEADLINE, SQLITE_CAP).map_err(|_| "sqlite3 did not run to the end")?;
    if done.status.success() { Ok(done.stdout) } else { Err("sqlite3 could not read it") }
}

fn parse_opencode_records(json_text: &str) -> Result<Vec<OpenCodeRecord>, &'static str> {
    let trimmed = json_text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Value> = serde_json::from_str(trimmed).map_err(|_| "unknown format")?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(session_id) = row.get("session").and_then(Value::as_str) else { continue };
        let Some(tool) = row.get("tool").and_then(Value::as_str) else { continue };
        let time_ms = row.get("time_ms").and_then(Value::as_u64).unwrap_or(0);
        let input = match row.get("input") {
            Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
            Some(v) => v.clone(),
            None => Value::Null,
        };
        out.push(OpenCodeRecord { session_id: session_id.to_owned(), tool: tool.to_owned(), input, cwd: String::new(), time_ms, decision: Decision::Unknown });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DAY: Millis = 86_400_000;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ward-audit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn iso(ms: Millis) -> String {
        let (days, rest) = ((ms / DAY) as i64, ms % DAY);
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + i64::from(m <= 2);
        format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:00.000Z", rest / 3_600_000, rest / 60_000 % 60)
    }

    fn call(id: &str, at: Millis, command: &str) -> String {
        json!({ "type": "assistant", "sessionId": "s", "cwd": "/work/app", "timestamp": iso(at),
            "message": { "content": [ { "type": "tool_use", "id": id, "name": "Bash", "input": { "command": command } } ] } })
        .to_string()
    }

    fn answered(id: &str, source: &str) -> String {
        json!({ "type": "user", "sessionId": "s", "permissionDecision": { "decision": "accept", "source": source },
            "message": { "content": [ { "type": "tool_result", "tool_use_id": id, "content": "" } ] } })
        .to_string()
    }

    #[test]
    fn options_default_to_30_days_and_refuse_what_they_do_not_know() {
        assert_eq!(options(&[]), Ok(Options { days: 30, json: false, examples: false }));
        assert_eq!(options(&["--days", "7", "--json", "--examples"]), Ok(Options { days: 7, json: true, examples: true }));
        for bad in [&["--days"][..], &["--days", "0"], &["--days", "x"], &["--all"], &["7"]] {
            assert!(options(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn scans_claude_and_codex_transcripts_and_measures_friction_and_silent_risks() {
        let root = temp("claude-codex");
        let now = feeds::now_ms();
        let claude_dir = root.join("claude/projects/-w-app");
        let codex_dir = root.join("codex/2026/12/14");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::create_dir_all(&codex_dir).unwrap();

        std::fs::write(
            claude_dir.join("s1.jsonl"),
            [
                call("1", now - DAY, "cargo test"),
                answered("1", "user_temporary"),
                call("2", now - DAY, "git push --force"),
                answered("2", "config"),
                call("3", now - 40 * DAY, "git reset --hard"),
            ]
            .join("\n"),
        )
        .unwrap();
        std::fs::write(
            codex_dir.join("rollout-1.jsonl"),
            [
                json!({ "timestamp": iso(now - DAY), "type": "session_meta", "payload": { "id": "cx1", "cwd": "/work/app" } }).to_string(),
                json!({ "timestamp": iso(now - DAY), "type": "turn_context", "payload": { "cwd": "/work/app", "approval_policy": "never" } }).to_string(),
                json!({ "timestamp": iso(now - DAY), "type": "response_item", "payload": { "type": "function_call", "call_id": "c1", "name": "shell_command", "arguments": "{\"command\":\"rm -rf target\"}" } }).to_string(),
            ]
            .join("\n"),
        )
        .unwrap();

        let sources = Sources { claude: vec![root.join("claude")], opencode_db: root.join("none.db"), codex: root.join("codex") };
        let report = collect(&sources, 30, now);
        let out = report.render_text(false, None);
        assert!(out.contains("Claude Code"), "{out}");
        assert!(out.contains("Codex"), "{out}");
        assert!(out.contains("Manual friction  1 harmless action approved by hand"), "{out}");
        assert!(out.contains("Silent risks     2 risky actions ran with zero prompts"), "{out}");
        std::fs::remove_dir_all(&root).ok();
    }

    fn sqlite(db: &Path, sql: &str) {
        let ok = Command::new("sqlite3").arg(db).arg(sql).status().unwrap().success();
        assert!(ok, "sqlite3 failed: {sql}");
    }

    #[test]
    fn opencode_calls_in_the_window_count_with_no_recorded_answer() {
        let root = temp("opencode");
        let db = root.join("opencode.db");
        let now = feeds::now_ms();
        let msg = |name: &str, command: &str| json!({ "agent": "build", "content": [ { "type": "reasoning", "text": "x" }, { "type": "tool", "id": "c", "name": name, "state": { "status": "completed", "input": { "command": command } } } ] }).to_string().replace('\'', "''");
        sqlite(&db, "create table session_message (id text primary key, session_id text not null, type text not null, seq integer not null, time_created integer not null, time_updated integer not null, data text not null)");
        for (id, session, kind, at, data) in [
            ("m1", "ses_a", "assistant", now - DAY, msg("shell", "git push -f origin main")),
            ("m2", "ses_a", "assistant", now - DAY, msg("shell", "cargo build")),
            ("m3", "ses_b", "assistant", now - DAY, msg("bash", "rm -rf node_modules")),
            ("m4", "ses_b", "assistant", now - 90 * DAY, msg("shell", "git reset --hard")),
            ("m5", "ses_b", "user", now - DAY, "{\"content\":[]}".into()),
        ] {
            sqlite(&db, &format!("insert into session_message values ('{id}', '{session}', '{kind}', 0, {at}, {at}, '{data}')"));
        }
        let sources = Sources { claude: vec![], opencode_db: db, codex: root.join("no-codex") };
        let out = collect(&sources, 30, now).render_text(false, None);
        assert!(out.contains("OpenCode"), "{out}");
        assert!(out.contains("2 sessions"), "{out}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_database_sqlite3_cannot_open_is_a_note_with_no_path() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp("private-name");
        let db = root.join("private-name.db");
        std::fs::write(&db, b"").unwrap();
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o000)).unwrap();
        let sources = Sources { claude: vec![], opencode_db: db.clone(), codex: root.join("no-codex") };
        let report = collect(&sources, 30, feeds::now_ms());
        let (text, json) = (report.render_text(false, None), report.render_json(false, None));
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_dir_all(&root).ok();
        assert!(text.contains("note: OpenCode: database not read"), "{text}");
        for out in [&text, &json] {
            assert!(!out.contains("private-name") && !out.contains(root.to_str().unwrap()), "no path:\n{out}");
        }
    }
}
