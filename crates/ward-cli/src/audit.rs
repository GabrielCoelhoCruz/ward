//! `ward audit [--days N] [--json] [--examples]`: streaming, multi-core scan of local Claude Code,
//! Codex CLI, and OpenCode history (`ward_core::audit_v2`). Reads local files and `sqlite3
//! -readonly` only; no network, no path or secret leaks.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use ward_core::audit_v2::{AuditReport, AuditSource, AuditTally, ClaudeScanner, CodexScanner, Decision, OpenCodeRecord, scan_opencode_records};
use ward_core::{Millis, claude, now_ms};

const USAGE: &str = "usage: ward audit [--days N] [--json] [--examples]";
/// A transcript larger than this is skipped with a note: no real session comes near it.
const FILE_CAP: u64 = 1 << 30;
/// Streaming read buffer per worker thread.
const READ_BUF: usize = 256 << 10;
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
    /// Discovers local Claude Code, OpenCode, and Codex history folders on this machine.
    pub fn on_this_machine() -> Self {
        let home = home();
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
        let codex_home = crate::commands::codex_home();
        Self { claude: claude_config_dirs(&home), opencode_db: data.join("opencode/opencode.db"), codex: codex_home.join("sessions") }
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default()
}

/// All Claude Code config dirs on this machine: `~/.claude`, `$CLAUDE_CONFIG_DIR`, and any
/// `~/.claude-*` folder holding sessions.
fn claude_config_dirs(home: &Path) -> Vec<PathBuf> {
    let home_str = home.to_string_lossy();
    let found: Vec<(String, bool)> = std::fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.starts_with(".claude").then(|| (name, e.path().join("sessions").is_dir()))
        })
        .collect();
    let env = std::env::var("CLAUDE_CONFIG_DIR").ok();
    claude::config_dirs(&home_str, env.as_deref(), &found)
        .into_iter()
        .map(|d| match d {
            Some(dir) => PathBuf::from(dir),
            None => home.join(".claude"),
        })
        .collect()
}

pub fn run(args: &[&str]) {
    let o = options(args).unwrap_or_else(|e| {
        eprintln!("ward audit: {e}\n{USAGE}");
        std::process::exit(2);
    });
    let report = collect(&Sources::on_this_machine(), o.days, now_ms());
    let home_str = home().to_string_lossy().into_owned();
    let home_opt = (!home_str.is_empty()).then_some(home_str.as_str());
    if o.json {
        println!("{}", report.render_json(o.examples, home_opt));
    } else {
        print!("{}", report.render_text(o.examples, home_opt));
    }
}

/// Reads every source for the `days` before `now`, streaming transcripts line-by-line across
/// worker threads and merging tallies in deterministic file order.
pub fn collect(sources: &Sources, days: u64, now: Millis) -> AuditReport {
    let since = now.saturating_sub(days * 86_400_000);
    let mut report = AuditReport { days, ..AuditReport::default() };

    let mut claude_files: Vec<PathBuf> = sources.claude.iter().flat_map(|dir| transcripts(&dir.join("projects"), since)).collect();
    claude_files.sort();
    if !claude_files.is_empty() {
        let (tally, big) = scan_parallel(&claude_files, AuditSource::ClaudeCode, |path, tally| stream_claude(path, since, tally));
        if big > 0 {
            report.notes.push(format!("Claude Code: skipped {big} transcripts over 1 GB"));
        }
        report.tallies.push(tally);
    }

    let mut codex_files = transcripts(&sources.codex, since);
    codex_files.sort();
    if !codex_files.is_empty() {
        let (tally, big) = scan_parallel(&codex_files, AuditSource::Codex, |path, tally| stream_codex(path, since, tally));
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

/// Scans `files` in parallel across CPU cores, giving each worker a contiguous chunk and merging
/// worker tallies in chunk order so output is deterministic and matches a single sequential scan.
fn scan_parallel<F>(files: &[PathBuf], source: AuditSource, scan_one: F) -> (AuditTally, usize)
where
    F: Fn(&Path, &mut AuditTally) -> Result<(), Skip> + Sync,
{
    let workers = std::thread::available_parallelism().map_or(1, usize::from).min(files.len()).max(1);
    if workers == 1 {
        let mut tally = AuditTally::new(source);
        let mut big = 0;
        for file in files {
            if matches!(scan_one(file, &mut tally), Err(Skip::Big)) {
                big += 1;
            }
        }
        return (tally, big);
    }

    let chunk_size = files.len().div_ceil(workers);
    let skipped = AtomicUsize::new(0);
    let partials: Vec<AuditTally> = std::thread::scope(|scope| {
        let handles: Vec<_> = files
            .chunks(chunk_size)
            .map(|chunk| {
                let scan_one = &scan_one;
                let skipped = &skipped;
                scope.spawn(move || {
                    let mut tally = AuditTally::new(source);
                    for file in chunk {
                        if matches!(scan_one(file, &mut tally), Err(Skip::Big)) {
                            skipped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    tally
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    let mut merged = AuditTally::new(source);
    for partial in partials {
        merged.merge(partial);
    }
    (merged, skipped.load(Ordering::Relaxed))
}

enum Skip {
    Big,
    Unreadable,
}

fn stream_claude(path: &Path, since: Millis, tally: &mut AuditTally) -> Result<(), Skip> {
    let file = open_capped(path)?;
    let sid = path.file_stem().and_then(|s| s.to_str()).unwrap_or("claude");
    let mut reader = BufReader::with_capacity(READ_BUF, file);
    let mut scanner = ClaudeScanner::new(sid, since);
    let mut buf = Vec::with_capacity(4096);
    while reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        // A stray invalid byte (output cut mid-character) costs only that character.
        scanner.line(&String::from_utf8_lossy(&buf), tally);
        buf.clear();
    }
    scanner.finish(tally);
    Ok(())
}

fn stream_codex(path: &Path, since: Millis, tally: &mut AuditTally) -> Result<(), Skip> {
    let file = open_capped(path)?;
    let sid = path.file_stem().and_then(|s| s.to_str()).unwrap_or("codex");
    let mut reader = BufReader::with_capacity(READ_BUF, file);
    let mut scanner = CodexScanner::new(sid, since);
    let mut buf = Vec::with_capacity(4096);
    while reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        // A stray invalid byte (output cut mid-character) costs only that character.
        scanner.line(&String::from_utf8_lossy(&buf), tally);
        buf.clear();
    }
    scanner.finish(tally);
    Ok(())
}

fn open_capped(path: &Path) -> Result<std::fs::File, Skip> {
    let file = std::fs::File::open(path).map_err(|_| Skip::Unreadable)?;
    let bytes = file.metadata().map_err(|_| Skip::Unreadable)?.len();
    if bytes > FILE_CAP {
        return Err(Skip::Big);
    }
    Ok(file)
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
    let mut cmd = Command::new("sqlite3");
    cmd.args(["-readonly", "-json"]).arg(db).arg(query).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    run_within(cmd, SQLITE_DEADLINE, SQLITE_CAP)
}

fn run_within(mut cmd: Command, deadline: Duration, cap: usize) -> Result<String, &'static str> {
    use std::io::Read;
    let mut child = cmd.spawn().map_err(|_| "sqlite3 could not read it")?;
    let mut stdout = child.stdout.take().ok_or("sqlite3 could not read it")?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.by_ref().take((cap + 1) as u64).read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("sqlite3 did not run to the end");
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return Err("sqlite3 could not read it"),
        }
    };
    let bytes = reader.join().map_err(|_| "sqlite3 could not read it")?;
    if bytes.len() > cap {
        return Err("sqlite3 output too large");
    }
    if status.success() {
        String::from_utf8(bytes).map_err(|_| "unknown format")
    } else {
        Err("sqlite3 could not read it")
    }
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
        let dir = std::env::temp_dir().join(format!("ward-cli-audit-{name}-{}", std::process::id()));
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

    fn call(sid: &str, id: &str, at: Millis, command: &str) -> String {
        json!({ "type": "assistant", "sessionId": sid, "cwd": "/work/app", "timestamp": iso(at),
            "message": { "content": [ { "type": "tool_use", "id": id, "name": "Bash", "input": { "command": command } } ] } })
        .to_string()
    }

    fn answered(sid: &str, id: &str, source: &str) -> String {
        json!({ "type": "user", "sessionId": sid, "permissionDecision": { "decision": "accept", "source": source },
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
    fn parallel_streaming_scans_many_claude_and_codex_files_accurately() {
        let root = temp("parallel");
        let now = now_ms();
        let claude_dir = root.join("claude/projects/-w-app");
        let codex_dir = root.join("codex/2026/12/14");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::create_dir_all(&codex_dir).unwrap();

        for i in 0..8 {
            let sid = format!("s{i}");
            std::fs::write(
                claude_dir.join(format!("{sid}.jsonl")),
                [call(&sid, "1", now - DAY, "cargo test"), answered(&sid, "1", "user_temporary"), call(&sid, "2", now - DAY, "git push --force"), answered(&sid, "2", "config")].join("\n"),
            )
            .unwrap();
        }
        for i in 0..4 {
            let sid = format!("cx{i}");
            std::fs::write(
                codex_dir.join(format!("rollout-{i}.jsonl")),
                [
                    json!({ "timestamp": iso(now - DAY), "type": "session_meta", "payload": { "id": sid, "cwd": "/work/app" } }).to_string(),
                    json!({ "timestamp": iso(now - DAY), "type": "turn_context", "payload": { "cwd": "/work/app", "approval_policy": "never" } }).to_string(),
                    json!({ "timestamp": iso(now - DAY), "type": "response_item", "payload": { "type": "function_call", "call_id": "c1", "name": "shell_command", "arguments": "{\"command\":\"rm -rf target\"}" } }).to_string(),
                ]
                .join("\n"),
            )
            .unwrap();
        }

        let sources = Sources { claude: vec![root.join("claude")], opencode_db: root.join("none.db"), codex: root.join("codex") };
        let report = collect(&sources, 30, now);
        let out = report.render_text(false, None);
        assert!(out.contains("Manual friction  8 harmless actions approved by hand"), "{out}");
        assert!(out.contains("Silent risks     12 risky actions ran with zero prompts"), "{out}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_stray_invalid_byte_in_a_tool_output_keeps_its_line() {
        let root = temp("utf8");
        let now = now_ms();
        let dir = root.join("claude/projects/-w-app");
        std::fs::create_dir_all(&dir).unwrap();
        // A command's output cut mid-character: the line is still the call's answer.
        let result = answered("s", "1", "config").replace("\"content\":\"\"", "\"content\":\"caf\u{e9}\"").into_bytes();
        let at = result.windows(2).position(|w| w == "\u{e9}".as_bytes()).unwrap();
        let mut bytes = call("s", "1", now - DAY, "git push --force").into_bytes();
        bytes.push(b'\n');
        bytes.extend_from_slice(&result[..at + 1]);
        bytes.extend_from_slice(&result[at + 2..]);
        std::fs::write(dir.join("s.jsonl"), bytes).unwrap();
        let sources = Sources { claude: vec![root.join("claude")], opencode_db: root.join("none.db"), codex: root.join("none") };
        let out = collect(&sources, 30, now).render_text(false, None);
        assert!(out.contains("Silent risks     1 risky action ran with zero prompts"), "{out}");
        std::fs::remove_dir_all(&root).ok();
    }
}
