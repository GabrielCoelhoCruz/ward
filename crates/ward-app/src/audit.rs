//! `ward audit [--days N] [--json] [--examples]`: how many destructive commands the agents on
//! this Mac ran or asked for, from their local history (`ward_core::audit`). It only reads: the
//! Claude Code transcripts as files, OpenCode's database through `sqlite3 -readonly`. No network.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use ward_core::Millis;
use ward_core::audit::{ClaudeFile, Report, Tally, opencode_rows, render, to_json};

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
    pub codex: PathBuf,
}

impl Sources {
    fn on_this_mac() -> Self {
        let home = home();
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
        Self {
            claude: feeds::claude_dirs().iter().map(feeds::config_path).collect(),
            opencode_db: data.join("opencode/opencode.db"),
            codex: home.join(".codex/sessions"),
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
    let home = home().to_string_lossy().into_owned();
    if o.json {
        println!("{}", to_json(&report, o.examples, &home));
    } else {
        print!("{}", render(&report, o.examples, &home));
    }
}

/// Reads every source for the `days` before `now`.
pub fn collect(sources: &Sources, days: u64, now: Millis) -> Report {
    let started = Instant::now();
    let since = now.saturating_sub(days * 86_400_000);
    let mut report = Report { days, ..Report::default() };
    let files: Vec<PathBuf> = sources.claude.iter().flat_map(|dir| transcripts(&dir.join("projects"), since)).collect();
    if !files.is_empty() {
        let mut tally = Tally::new("Claude Code");
        let mut big = 0;
        for file in &files {
            match read_claude(file, since, &mut tally) {
                Ok(bytes) => {
                    report.files += 1;
                    report.bytes += bytes;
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
    if sources.opencode_db.is_file() {
        let mut tally = Tally::new("OpenCode");
        match read_opencode(&sources.opencode_db, since).and_then(|json| opencode_rows(&json, &mut tally).map_err(|_| "unknown format")) {
            Ok(()) => {
                report.files += 1;
                report.bytes += std::fs::metadata(&sources.opencode_db).map_or(0, |m| m.len());
                report.tallies.push(tally);
            }
            Err(why) => report.notes.push(format!("OpenCode: database not read ({why})")),
        }
    }
    if sources.codex.is_dir() {
        report.notes.push("Codex: not read yet (its commands sit inside code cells)".into());
    }
    report.took_ms = started.elapsed().as_millis();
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

/// Streams one transcript into `tally`; its size in bytes.
fn read_claude(path: &Path, since: Millis, tally: &mut Tally) -> Result<u64, Skip> {
    let file = std::fs::File::open(path).map_err(|_| Skip::Unreadable)?;
    let bytes = file.metadata().map_err(|_| Skip::Unreadable)?.len();
    if bytes > FILE_CAP {
        return Err(Skip::Big);
    }
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let mut parse = ClaudeFile::new(tally, since);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        if let Ok(text) = std::str::from_utf8(&line) {
            parse.line(text);
        }
        line.clear();
    }
    parse.finish();
    Ok(bytes)
}

/// OpenCode 2.x keeps each message as JSON in `session_message.data`; a shell call is a `tool`
/// part named `shell` (`bash` before) with `state.input.command`. A failure is a fixed message:
/// `sqlite3`'s own error names the file's path, which the report never prints.
fn read_opencode(db: &Path, since: Millis) -> Result<String, &'static str> {
    let query = format!(
        "select m.session_id as session, json_extract(c.value, '$.state.input.command') as command \
         from session_message m, json_each(m.data, '$.content') c \
         where m.type = 'assistant' and m.time_created >= {since} \
         and json_extract(c.value, '$.type') = 'tool' and json_extract(c.value, '$.name') in ('shell', 'bash')"
    );
    let mut cmd = Command::new(feeds::find_bin("sqlite3"));
    cmd.args(["-readonly", "-json"]).arg(db).arg(query);
    let done = feeds::run_within(cmd, SQLITE_DEADLINE, SQLITE_CAP).map_err(|_| "sqlite3 did not run to the end")?;
    if done.status.success() { Ok(done.stdout) } else { Err("sqlite3 could not read it") }
}

#[cfg(test)]
mod tests {
    //! Failure modes. A transcript in another config dir or a subagent folder is missed; a file
    //! that is not a transcript is read; a call outside the window counts; a missing or foreign
    //! OpenCode database crashes the run or hides the Claude Code counts; an unread tool's
    //! history is skipped without a word; a bad option is taken silently.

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
        // Only the date and time matter to the reader; build them from days since 1970.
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
        json!({ "type": "assistant", "sessionId": "s", "timestamp": iso(at),
            "message": { "content": [ { "type": "tool_use", "id": id, "name": "Bash", "input": { "command": command } } ] } })
        .to_string()
    }

    fn answered(id: &str, source: &str) -> String {
        json!({ "type": "user", "sessionId": "s", "permissionDecision": { "decision": "accept", "source": source },
            "message": { "content": [ { "type": "tool_result", "tool_use_id": id, "content": "" } ] } })
        .to_string()
    }

    fn row<'a>(out: &'a str, tool: &str) -> Vec<&'a str> {
        out.lines().find(|l| l.starts_with(tool)).unwrap_or_else(|| panic!("no {tool} row:\n{out}")).split_whitespace().collect()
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
    fn transcripts_in_every_config_dir_and_subagent_folder_count_and_other_files_do_not() {
        let root = temp("claude");
        let now = feeds::now_ms();
        let (a, b) = (root.join("claude/projects/-w-app"), root.join("claude-t3/projects/-w-lib/sess/subagents"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("s1.jsonl"), [call("1", now - DAY, "rm -rf target"), answered("1", "user_temporary"), call("2", now - 40 * DAY, "git reset --hard")].join("\n")).unwrap();
        std::fs::write(b.join("agent-x.jsonl"), [call("3", now - DAY, "git push --force"), answered("3", "config"), call("4", now - DAY, "cargo test")].join("\n")).unwrap();
        std::fs::write(a.join("notes.txt"), call("5", now - DAY, "rm -rf /")).unwrap();
        let sources = Sources { claude: vec![root.join("claude"), root.join("claude-t3"), root.join("missing")], opencode_db: root.join("none.db"), codex: root.join("no-codex") };
        let report = collect(&sources, 30, now);
        let out = render(&report, false, "");
        assert_eq!(row(&out, "Claude Code")[2..], ["3", "2", "1", "1", "0", "0", "0"], "{out}");
        assert!(!out.contains("OpenCode") && !out.contains("note:"), "a tool with no history gets no row and no note:\n{out}");
        assert_eq!(report.files, 2);
        std::fs::remove_dir_all(&root).ok();
    }

    fn sqlite(db: &Path, sql: &str) {
        let ok = Command::new("sqlite3").arg(db).arg(sql).status().unwrap().success();
        assert!(ok, "sqlite3 failed: {sql}");
    }

    #[test]
    fn opencode_shell_calls_in_the_window_count_with_no_recorded_answer() {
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
            ("m5", "ses_b", "assistant", now - DAY, msg("read", "rm -rf /")),
            ("m6", "ses_b", "user", now - DAY, "{\"content\":[]}".into()),
        ] {
            sqlite(&db, &format!("insert into session_message values ('{id}', '{session}', '{kind}', 0, {at}, {at}, '{data}')"));
        }
        let sources = Sources { claude: vec![], opencode_db: db, codex: root.join("no-codex") };
        let out = render(&collect(&sources, 30, now), false, "");
        assert_eq!(row(&out, "OpenCode")[1..], ["3", "2", "0", "0", "0", "0", "2"], "{out}");
        assert!(out.contains("2 sessions"), "{out}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_foreign_opencode_database_and_codex_history_are_each_one_note() {
        let root = temp("foreign");
        let db = root.join("opencode.db");
        sqlite(&db, "create table other (x integer)");
        std::fs::create_dir_all(root.join("codex")).unwrap();
        let sources = Sources { claude: vec![], opencode_db: db, codex: root.join("codex") };
        let out = render(&collect(&sources, 30, feeds::now_ms()), false, "");
        let notes: Vec<&str> = out.lines().filter(|l| l.starts_with("note:")).collect();
        assert_eq!(notes.len(), 2, "{out}");
        assert!(notes[0].starts_with("note: OpenCode: database not read"), "{out}");
        assert!(notes[1].starts_with("note: Codex:"), "{out}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_database_sqlite3_cannot_open_is_a_note_with_no_path() {
        // verify-v2 #8: sqlite3's first error line names the file, and the note printed it.
        use std::os::unix::fs::PermissionsExt;
        let root = temp("private-name");
        let db = root.join("private-name.db");
        std::fs::write(&db, b"").unwrap();
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o000)).unwrap();
        let sources = Sources { claude: vec![], opencode_db: db.clone(), codex: root.join("no-codex") };
        let report = collect(&sources, 30, feeds::now_ms());
        let (text, json) = (render(&report, false, ""), to_json(&report, false, "").to_string());
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_dir_all(&root).ok();
        assert!(text.contains("note: OpenCode: database not read"), "{text}");
        for out in [&text, &json] {
            assert!(!out.contains("private-name") && !out.contains(root.to_str().unwrap()), "no path:\n{out}");
        }
    }
}
