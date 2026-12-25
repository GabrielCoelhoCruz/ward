//! `ward audit [--days N] [--json] [--examples]`: streaming, multi-core scan of local Claude Code,
//! Codex CLI, and OpenCode history (`ward_core::audit_v2`). Reads local files and `sqlite3
//! -readonly` only; no network, no path or secret leaks. A file whose scan fails leaves the
//! others counted, marks the report incomplete, and makes the command exit 1.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use ward_core::audit_v2::{AuditReport, AuditSource, AuditTally, ClaudeScanner, CodexScanner, Decision, OpenCodeRecord, Unscanned, scan_opencode_records};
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
    // A scan that panics marks the report incomplete; its message could quote history text, so
    // it is not printed.
    std::panic::set_hook(Box::new(|_| {}));
    let report = collect(&Sources::on_this_machine(), o.days, now_ms());
    let _ = std::panic::take_hook();
    let home_str = home().to_string_lossy().into_owned();
    let home_opt = (!home_str.is_empty()).then_some(home_str.as_str());
    if o.json {
        println!("{}", report.render_json(o.examples, home_opt));
    } else {
        print!("{}", report.render_text(o.examples, home_opt));
    }
    std::process::exit(exit_code(&report));
}

/// 0 for a whole report; 1 when some files were not scanned and the totals are partial.
pub fn exit_code(report: &AuditReport) -> i32 {
    if report.complete() { 0 } else { 1 }
}

/// Reads every source for the `days` before `now`, streaming transcripts line-by-line across
/// worker threads and merging tallies in deterministic file order.
pub fn collect(sources: &Sources, days: u64, now: Millis) -> AuditReport {
    let since = now.saturating_sub(days * 86_400_000);
    let mut report = AuditReport { days, ..AuditReport::default() };

    let mut claude_files: Vec<PathBuf> = sources.claude.iter().flat_map(|dir| transcripts(&dir.join("projects"), since)).collect();
    claude_files.sort();
    if !claude_files.is_empty() {
        add_scan(&mut report, scan_parallel(&claude_files, AuditSource::ClaudeCode, |path, tally| stream_claude(path, since, tally)), "transcripts");
    }

    let mut codex_files = transcripts(&sources.codex, since);
    codex_files.sort();
    if !codex_files.is_empty() {
        add_scan(&mut report, scan_parallel(&codex_files, AuditSource::Codex, |path, tally| stream_codex(path, since, tally)), "rollouts");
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

/// What scanning one tool's files gave: the tally of every file scanned, the files skipped as
/// too big, and the files whose scan failed (their actions are in no total).
struct Scan {
    tally: AuditTally,
    big: usize,
    failed: usize,
}

/// Adds one tool's scan to `report`: its tally, a note for files over the cap (`what` names
/// them), and the files whose scan failed, which mark the report incomplete.
fn add_scan(report: &mut AuditReport, scan: Scan, what: &str) {
    let source = scan.tally.source;
    if scan.big > 0 {
        report.notes.push(format!("{}: skipped {} {what} over 1 GB", source.label(), scan.big));
    }
    if scan.failed > 0 {
        report.incomplete.push(Unscanned { source, files: scan.failed });
    }
    report.tallies.push(scan.tally);
}

/// Scans `files` in parallel across CPU cores, giving each worker a contiguous chunk and merging
/// per-file tallies in file order so output is deterministic and matches a single sequential
/// scan. A file that cannot be read to its end, or whose scan panics, adds nothing and is counted as
/// failed; the other files still
/// count.
fn scan_parallel<F>(files: &[PathBuf], source: AuditSource, scan_one: F) -> Scan
where
    F: Fn(&Path, &mut AuditTally) -> Result<(), Skip> + Sync,
{
    // Each file goes into its own tally, merged only when its scan finished.
    let scan_chunk = |chunk: &[PathBuf]| {
        let mut scan = Scan { tally: AuditTally::new(source), big: 0, failed: 0 };
        for file in chunk {
            let mut tally = AuditTally::new(source);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan_one(file, &mut tally))) {
                Ok(Err(Skip::Big)) => scan.big += 1,
                Ok(Ok(())) => scan.tally.merge(tally),
                Ok(Err(Skip::Unreadable)) | Err(_) => scan.failed += 1,
            }
        }
        scan
    };
    let workers = std::thread::available_parallelism().map_or(1, usize::from).min(files.len()).max(1);
    if workers == 1 {
        return scan_chunk(files);
    }

    let chunk_size = files.len().div_ceil(workers);
    let parts: Vec<Scan> = std::thread::scope(|scope| {
        let handles: Vec<_> = files.chunks(chunk_size).map(|chunk| (chunk.len(), scope.spawn(move || scan_chunk(chunk)))).collect();
        // A worker that died outside a file's scan loses its whole chunk: count it as failed.
        handles.into_iter().map(|(len, h)| h.join().unwrap_or_else(|_| Scan { tally: AuditTally::new(source), big: 0, failed: len })).collect()
    });

    let mut merged = Scan { tally: AuditTally::new(source), big: 0, failed: 0 };
    for part in parts {
        merged.tally.merge(part.tally);
        merged.big += part.big;
        merged.failed += part.failed;
    }
    merged
}

enum Skip {
    Big,
    Unreadable,
}

/// Reads the next line into `buf`; false at the end of the file.
fn next_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> Result<bool, Skip> {
    buf.clear();
    reader.read_until(b'\n', buf).map(|n| n > 0).map_err(|_| Skip::Unreadable)
}

fn stream_claude(path: &Path, since: Millis, tally: &mut AuditTally) -> Result<(), Skip> {
    let file = open_capped(path)?;
    let sid = path.file_stem().and_then(|s| s.to_str()).unwrap_or("claude");
    let mut reader = BufReader::with_capacity(READ_BUF, file);
    let mut scanner = ClaudeScanner::new(sid, since);
    let mut buf = Vec::with_capacity(4096);
    while next_line(&mut reader, &mut buf)? {
        // A stray invalid byte (output cut mid-character) costs only that character.
        scanner.line(&String::from_utf8_lossy(&buf), tally);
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
    while next_line(&mut reader, &mut buf)? {
        // A stray invalid byte (output cut mid-character) costs only that character.
        scanner.line(&String::from_utf8_lossy(&buf), tally);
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
    fn a_scan_that_panics_on_one_file_keeps_the_rest_and_marks_the_report_incomplete() {
        let root = temp("panic");
        let now = now_ms();
        let dir = root.join("claude/projects/-w-app");
        std::fs::create_dir_all(&dir).unwrap();
        let mut files = Vec::new();
        for i in 0..12 {
            let sid = format!("s{i:02}");
            let path = dir.join(format!("{sid}.jsonl"));
            std::fs::write(&path, [call(&sid, "1", now - DAY, "git push --force"), answered(&sid, "1", "config")].join("\n")).unwrap();
            files.push(path);
        }
        // A test-only scanner: the real one, except that it panics on two files.
        let poisoned = |path: &Path, tally: &mut AuditTally| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if matches!(name, "s03.jsonl" | "s07.jsonl") {
                panic!("scanner bug");
            }
            stream_claude(path, now - 30 * DAY, tally)
        };
        let mut report = AuditReport { days: 30, ..AuditReport::default() };
        add_scan(&mut report, scan_parallel(&files, AuditSource::ClaudeCode, poisoned), "transcripts");

        let text = report.render_text(false, None);
        assert!(text.starts_with("ward audit · last 30 days · 10 sessions · 10 actions · INCOMPLETE"), "{text}");
        assert!(text.contains("INCOMPLETE: Claude Code: 2 files not scanned (the scan failed on them). The totals below are partial."), "{text}");
        assert!(text.contains("Silent risks     10 risky actions ran with zero prompts"), "the other files still count:\n{text}");
        let v: Value = serde_json::from_str(&report.render_json(false, None)).unwrap();
        assert_eq!(v["complete"], false);
        assert_eq!(v["incomplete"], json!([{ "tool": "Claude Code", "unscanned_files": 2 }]));
        assert_eq!(v["silent_risks"]["count"], 10);
        assert_eq!(exit_code(&report), 1, "a partial report exits nonzero");

        let mut whole = AuditReport { days: 30, ..AuditReport::default() };
        add_scan(&mut whole, scan_parallel(&files, AuditSource::ClaudeCode, |path, tally| stream_claude(path, now - 30 * DAY, tally)), "transcripts");
        assert_eq!(exit_code(&whole), 0);
        assert!(whole.render_text(false, None).contains("Silent risks     12 risky actions"));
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
