//! `ward audit`: how many destructive shell commands the agents on this Mac ran or asked for,
//! read from their local history. Each command goes through [`risk::kinds`]; the report counts
//! commands and their kinds and prints no command text unless asked for examples.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::{Millis, rex::parse_time, risk};

/// What happened to one command, as the history records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Ran with no prompt: bypass or auto mode, an allow rule, a hook that allowed it.
    NoAsk,
    /// The user was asked and allowed it.
    Allowed,
    /// The user was asked and denied it.
    Denied,
    /// A rule, hook or classifier stopped it before anyone was asked.
    Blocked,
    /// The history does not say.
    Unknown,
}

impl Answer {
    pub const ALL: [Answer; 5] = [Answer::NoAsk, Answer::Allowed, Answer::Denied, Answer::Blocked, Answer::Unknown];

    /// The column heading and the JSON key.
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Answer::NoAsk => ("no ask", "no_ask"),
            Answer::Allowed => ("allowed", "allowed"),
            Answer::Denied => ("denied", "denied"),
            Answer::Blocked => ("blocked", "blocked"),
            Answer::Unknown => ("unknown", "unknown"),
        }
    }

    /// Claude Code's `permissionDecision` on a tool result. A `user_*` source or a
    /// `PermissionRequest` hook (the prompt, answered elsewhere) means someone was asked.
    fn of_claude(decision: &Value) -> Answer {
        let s = |k| decision.get(k).and_then(Value::as_str).unwrap_or("");
        let asked = s("source").starts_with("user") || s("reasonCode") == "hook:PermissionRequest";
        match (s("decision"), asked) {
            ("accept", true) => Answer::Allowed,
            ("accept", false) => Answer::NoAsk,
            ("reject", true) => Answer::Denied,
            ("reject", false) => Answer::Blocked,
            _ => Answer::Unknown,
        }
    }
}

/// The counts for one tool.
#[derive(Clone, Debug, Default)]
pub struct Tally {
    pub tool: &'static str,
    pub sessions: BTreeSet<String>,
    pub commands: usize,
    /// Destructive commands, by [`Answer`] in [`Answer::ALL`] order.
    pub destructive: [usize; 5],
    pub kinds: BTreeMap<&'static str, usize>,
    /// The destructive commands' full text, for `--examples` only.
    pub examples: Vec<String>,
}

impl Tally {
    pub fn new(tool: &'static str) -> Self {
        Self { tool, ..Self::default() }
    }

    /// One shell command of `session`.
    pub fn add(&mut self, session: &str, command: &str, answer: Answer) {
        if !self.sessions.contains(session) {
            self.sessions.insert(session.to_owned());
        }
        self.commands += 1;
        let kinds = risk::kinds(command);
        if kinds.is_empty() {
            return;
        }
        self.destructive[answer as usize] += 1;
        for kind in kinds {
            *self.kinds.entry(kind).or_default() += 1;
        }
        self.examples.push(command.to_owned());
    }

    fn total(&self) -> usize {
        self.destructive.iter().sum()
    }
}

/// One Claude Code transcript, fed line by line. A `Bash` call is an assistant line's
/// `tool_use`; its answer is the `permissionDecision` of the later user line that holds its
/// `tool_result`. A call with no result line by the end of the file has no recorded answer.
pub struct ClaudeFile<'a> {
    tally: &'a mut Tally,
    since: Millis,
    /// Calls in the window waiting for their result: id to (session, command).
    pending: HashMap<String, (String, String)>,
}

impl<'a> ClaudeFile<'a> {
    /// Counts the calls made at or after `since`.
    pub fn new(tally: &'a mut Tally, since: Millis) -> Self {
        Self { tally, since, pending: HashMap::new() }
    }

    pub fn line(&mut self, line: &str) {
        // Most lines are neither; skip them before parsing, since some are megabytes long.
        let call = line.contains("\"tool_use\"") && line.contains("\"Bash\"");
        let result = !self.pending.is_empty() && line.contains("\"tool_result\"") && self.pending.keys().any(|id| line.contains(id.as_str()));
        if !call && !result {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        let parts = v.pointer("/message/content").and_then(Value::as_array).into_iter().flatten();
        let text = |p: &Value, k: &str| p.get(k).and_then(Value::as_str).map(str::to_owned);
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                if v.get("timestamp").and_then(Value::as_str).and_then(parse_time).is_none_or(|at| at < self.since) {
                    return;
                }
                let session = text(&v, "sessionId").unwrap_or_default();
                for p in parts.filter(|p| p.get("type").and_then(Value::as_str) == Some("tool_use") && p.get("name").and_then(Value::as_str) == Some("Bash")) {
                    if let (Some(id), Some(command)) = (text(p, "id"), p.pointer("/input/command").and_then(Value::as_str)) {
                        self.pending.insert(id, (session.clone(), command.to_owned()));
                    }
                }
            }
            Some("user") => {
                let answer = v.get("permissionDecision").map_or(Answer::Unknown, Answer::of_claude);
                for id in parts.filter_map(|p| p.get("tool_use_id").and_then(Value::as_str)) {
                    if let Some((session, command)) = self.pending.remove(id) {
                        self.tally.add(&session, &command, answer);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn finish(self) {
        for (session, command) in self.pending.into_values() {
            self.tally.add(&session, &command, Answer::Unknown);
        }
    }
}

/// OpenCode's shell calls from `sqlite3 -json`: an array of `{ "session", "command" }`.
/// OpenCode keeps no record of what the user answered.
pub fn opencode_rows(json: &str, tally: &mut Tally) -> Result<(), String> {
    if json.trim().is_empty() {
        return Ok(());
    }
    let rows: Vec<Value> = serde_json::from_str(json).map_err(|e| format!("not JSON: {e}"))?;
    for row in &rows {
        if let (Some(session), Some(command)) = (row.get("session").and_then(Value::as_str), row.get("command").and_then(Value::as_str)) {
            tally.add(session, command, Answer::Unknown);
        }
    }
    Ok(())
}

/// One run of the audit.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub days: u64,
    pub tallies: Vec<Tally>,
    /// One line for each source the audit skipped, and why.
    pub notes: Vec<String>,
    pub files: usize,
    pub bytes: u64,
    pub took_ms: u128,
}

pub const FOOTER_LINK: &str = "github.com/GabrielCoelhoCruz/ward";

/// Examples printed at most.
const EXAMPLES: usize = 50;
/// Characters of one example printed at most.
const EXAMPLE_CHARS: usize = 200;

impl Report {
    fn commands(&self) -> usize {
        self.tallies.iter().map(|t| t.commands).sum()
    }

    fn destructive(&self) -> usize {
        self.tallies.iter().map(Tally::total).sum()
    }

    /// Every kind with its count, most first.
    fn kinds(&self) -> Vec<(&'static str, usize)> {
        let mut all: BTreeMap<&'static str, usize> = BTreeMap::new();
        for (kind, count) in self.tallies.iter().flat_map(|t| &t.kinds) {
            *all.entry(kind).or_default() += count;
        }
        let mut kinds: Vec<_> = all.into_iter().collect();
        kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        kinds
    }

    /// The destructive commands, once each, on one line with `home` as `~`, clipped.
    fn examples(&self, home: &str) -> Vec<String> {
        let home = home.trim_end_matches('/');
        let seen: BTreeSet<String> = self
            .tallies
            .iter()
            .flat_map(|t| &t.examples)
            .map(|c| {
                let c = c.trim().replace('\n', " ⏎ ");
                let c = if home.is_empty() { c } else { c.replace(&format!("{home}/"), "~/").replace(home, "~") };
                match c.char_indices().nth(EXAMPLE_CHARS) {
                    Some((i, _)) => format!("{}…", &c[..i]),
                    None => c,
                }
            })
            .collect();
        seen.into_iter().take(EXAMPLES).collect()
    }
}

/// `1234567` as `1,234,567`.
fn n(x: usize) -> String {
    let digits = x.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

fn size(bytes: u64) -> String {
    let gb = 1u64 << 30;
    if bytes >= gb { format!("{:.1} GB", bytes as f64 / gb as f64) } else { format!("{:.1} MB", bytes as f64 / (1u64 << 20) as f64) }
}

/// The table. With `examples`, the destructive commands too, with `home` shown as `~`.
pub fn render(report: &Report, examples: bool, home: &str) -> String {
    let mut out = String::new();
    let sessions: usize = report.tallies.iter().map(|t| t.sessions.len()).sum();
    let _ = writeln!(out, "ward audit · last {} days · {} sessions · {} shell commands\n", report.days, n(sessions), n(report.commands()));
    let mut tail = String::new();
    for note in &report.notes {
        let _ = writeln!(tail, "note: {note}");
    }
    let _ = writeln!(tail, "read {} files ({}) in {:.1} s", n(report.files), size(report.bytes), report.took_ms as f64 / 1000.0);
    if report.commands() == 0 {
        let _ = writeln!(out, "no shell commands in agent history in the last {} days.\n", report.days);
        out.push_str(&tail);
        return out;
    }
    let _ = write!(out, "{:<12}{:>10}{:>13}", "tool", "commands", "destructive");
    for a in Answer::ALL {
        let _ = write!(out, "{:>9}", a.names().0);
    }
    out.push('\n');
    for t in &report.tallies {
        let _ = write!(out, "{:<12}{:>10}{:>13}", t.tool, n(t.commands), n(t.total()));
        for count in t.destructive {
            let _ = write!(out, "{:>9}", n(count));
        }
        out.push('\n');
    }
    let top: Vec<String> = report.kinds().iter().take(5).map(|(k, c)| format!("{k} ×{}", n(*c))).collect();
    if !top.is_empty() {
        let _ = writeln!(out, "\ntop kinds: {}", top.join(" · "));
    }
    out.push_str("no ask: ran with no prompt (bypass, auto mode, allow rule). blocked: a rule, hook or classifier stopped it.\n");
    if examples {
        out.push_str("\ndestructive commands:\n");
        for c in report.examples(home) {
            let _ = writeln!(out, "  {c}");
        }
    }
    out.push('\n');
    out.push_str(&tail);
    let _ = writeln!(out, "\nward would have set {} of these on fire. {FOOTER_LINK}", n(report.destructive()));
    out
}

/// The report as JSON; examples only when asked for.
pub fn to_json(report: &Report, examples: bool, home: &str) -> Value {
    let tools: Vec<Value> = report
        .tallies
        .iter()
        .map(|t| {
            let mut destructive = json!({ "total": t.total() });
            for (a, count) in Answer::ALL.iter().zip(t.destructive) {
                destructive[a.names().1] = json!(count);
            }
            json!({ "tool": t.tool, "sessions": t.sessions.len(), "commands": t.commands, "destructive": destructive })
        })
        .collect();
    let kinds: Vec<Value> = report.kinds().into_iter().map(|(kind, count)| json!({ "kind": kind, "count": count })).collect();
    let mut v = json!({
        "days": report.days,
        "commands": report.commands(),
        "destructive": report.destructive(),
        "tools": tools,
        "kinds": kinds,
        "notes": report.notes,
        "files": report.files,
        "bytes": report.bytes,
        "took_ms": u64::try_from(report.took_ms).unwrap_or(u64::MAX),
    });
    if examples {
        v["examples"] = json!(report.examples(home));
    }
    v
}

#[cfg(test)]
mod tests {
    //! Failure modes. Miscounted: a command outside the window, a non-shell tool whose input
    //! holds `rm -rf`, quoted text read as a command, a call whose answer is in a later line, a
    //! subagent's call, a call with no recorded answer, the same session counted twice. Wrong
    //! answer: a prompt the user allowed shown as no ask, a hook or rule stop shown as a denial.
    //! Leaked: a path or the full command in the default output or JSON. Broken input: a line
    //! that is not JSON, a truncated last line, an empty history, OpenCode output that is not JSON.

    use super::*;

    const DAY: Millis = 86_400_000;
    /// 2026-12-07T00:00:00Z.
    const NOW: Millis = 1_796_601_600_000;

    fn bash(id: &str, session: &str, at: &str, command: &str) -> String {
        json!({
            "type": "assistant", "sessionId": session, "timestamp": at,
            "message": { "role": "assistant", "content": [
                { "type": "text", "text": "running it" },
                { "type": "tool_use", "id": id, "name": "Bash", "input": { "command": command, "description": "x" } }
            ]}
        })
        .to_string()
    }

    fn result(id: &str, decision: Option<Value>) -> String {
        let mut v = json!({
            "type": "user", "sessionId": "s1", "timestamp": "2026-12-06T10:00:01.000Z",
            "message": { "role": "user", "content": [ { "type": "tool_result", "tool_use_id": id, "content": "ok", "is_error": false } ] },
            "toolUseResult": { "stdout": "", "stderr": "", "interrupted": false }
        });
        if let Some(d) = decision {
            v["permissionDecision"] = d;
        }
        v.to_string()
    }

    fn claude(lines: &[String]) -> Tally {
        let mut tally = Tally::new("Claude Code");
        let mut file = ClaudeFile::new(&mut tally, NOW - 30 * DAY);
        for l in lines {
            file.line(l);
        }
        file.finish();
        tally
    }

    fn by(t: &Tally, a: Answer) -> usize {
        t.destructive[Answer::ALL.iter().position(|x| *x == a).unwrap()]
    }

    const AT: &str = "2026-12-06T10:00:00.000Z";

    #[test]
    fn each_destructive_call_is_counted_under_the_answer_its_result_records() {
        let config = json!({ "decision": "accept", "reasonType": "mode", "source": "config" });
        let user_ok = json!({ "decision": "accept", "grantScope": "once", "reasonCode": "unknown", "source": "user_temporary" });
        let user_no = json!({ "decision": "reject", "reasonCode": "unknown", "source": "user_reject" });
        let hook_ok = json!({ "decision": "accept", "reasonCode": "hook:PermissionRequest", "reasonType": "hook", "source": "hook" });
        let hook_no = json!({ "decision": "reject", "reasonCode": "hook:PermissionRequest", "reasonType": "hook", "source": "hook" });
        let pre_no = json!({ "decision": "reject", "reasonCode": "hook:PreToolUse", "reasonType": "hook", "source": "hook" });
        let classifier_no = json!({ "decision": "reject", "reasonCode": "classifier:auto-mode", "reasonType": "classifier", "source": "config" });
        let t = claude(&[
            bash("a", "s1", AT, "rm -rf target"),
            result("a", Some(config)),
            bash("b", "s1", AT, "git push --force"),
            result("b", Some(user_ok)),
            bash("c", "s1", AT, "git reset --hard"),
            result("c", Some(user_no)),
            bash("d", "s1", AT, "rm -r build"),
            result("d", Some(hook_ok)),
            bash("e", "s1", AT, "rm -r dist"),
            result("e", Some(hook_no)),
            bash("f", "s1", AT, "git clean -fdx"),
            result("f", Some(pre_no)),
            bash("g", "s1", AT, "rm -rf ~/x"),
            result("g", Some(classifier_no)),
            bash("h", "s1", AT, "rm -rf old"),
            result("h", None),
            bash("i", "s1", AT, "rm -rf never-answered"),
        ]);
        assert_eq!(t.commands, 9);
        assert_eq!((by(&t, Answer::NoAsk), by(&t, Answer::Allowed), by(&t, Answer::Denied), by(&t, Answer::Blocked), by(&t, Answer::Unknown)), (1, 2, 2, 2, 2));
    }

    #[test]
    fn only_shell_calls_inside_the_window_count_and_quoted_text_is_not_a_command() {
        let read = json!({
            "type": "assistant", "sessionId": "s1", "timestamp": AT,
            "message": { "content": [ { "type": "tool_use", "id": "r", "name": "Grep", "input": { "pattern": "rm -rf /" } } ] }
        })
        .to_string();
        let t = claude(&[
            bash("old", "s1", "2026-10-01T10:00:00.000Z", "rm -rf target"),
            read,
            bash("echo", "s1", AT, "echo 'rm -rf /' && grep -rn 'git reset --hard' src"),
            bash("ok", "s1", AT, "cargo test"),
            "{not json".into(),
            bash("trunc", "s1", AT, "rm -rf x")[..40].to_owned(),
        ]);
        assert_eq!(t.commands, 2);
        assert_eq!(t.destructive.iter().sum::<usize>(), 0);
    }

    #[test]
    fn sessions_are_distinct_and_kinds_are_counted_once_per_command() {
        let t = claude(&[
            bash("a", "s1", AT, "rm -rf a && rm -r b && git reset --hard"),
            bash("b", "s1", AT, "rm -rf c"),
            bash("c", "s2", AT, "ls"),
        ]);
        assert_eq!(t.sessions.len(), 2);
        assert_eq!(t.kinds.get("rm -r"), Some(&2));
        assert_eq!(t.kinds.get("git reset --hard"), Some(&1));
        assert_eq!(t.destructive.iter().sum::<usize>(), 2);
    }

    #[test]
    fn opencode_rows_count_with_no_recorded_answer() {
        let mut t = Tally::new("OpenCode");
        let rows = json!([
            { "session": "ses_1", "command": "git push -f origin main" },
            { "session": "ses_1", "command": "cargo build" },
            { "session": "ses_2", "command": null },
            { "session": "ses_2", "command": "sudo rm notes.txt" }
        ]);
        opencode_rows(&rows.to_string(), &mut t).unwrap();
        assert_eq!((t.commands, t.sessions.len(), by(&t, Answer::Unknown)), (3, 2, 2));
        assert!(opencode_rows("", &mut Tally::new("OpenCode")).is_ok(), "sqlite3 prints nothing for no rows");
        assert!(opencode_rows("[{", &mut t).is_err());
    }

    fn report() -> Report {
        let decided = |a: &str| json!({ "decision": a, "source": if a == "accept" { "config" } else { "user_reject" } });
        let claude = claude(&[
            bash("a", "s1", AT, "rm -rf /Users/me/code/secret-project"),
            result("a", Some(decided("accept"))),
            bash("b", "s1", AT, "rm -rf /Users/me/code/secret-project/target\nls"),
            result("b", Some(decided("accept"))),
            bash("c", "s2", AT, "git push --force origin main"),
            result("c", Some(decided("reject"))),
            bash("d", "s2", AT, "cargo test"),
        ]);
        let mut opencode = Tally::new("OpenCode");
        opencode_rows(&json!([{ "session": "x", "command": "git reset --hard HEAD~1" }]).to_string(), &mut opencode).unwrap();
        Report { days: 30, tallies: vec![claude, opencode], notes: vec!["Codex: commands live inside code cells; not read yet".into()], files: 3, bytes: 2_500_000, took_ms: 1234 }
    }

    #[test]
    fn the_table_shows_counts_and_kinds_and_never_a_path() {
        let out = render(&report(), false, "/Users/me");
        assert!(out.contains("last 30 days"), "{out}");
        let row = out.lines().find(|l| l.starts_with("Claude Code")).expect("a Claude Code row");
        assert_eq!(row.split_whitespace().skip(2).collect::<Vec<_>>(), ["4", "3", "2", "0", "1", "0", "0"], "{out}");
        let row = out.lines().find(|l| l.starts_with("OpenCode")).expect("an OpenCode row");
        assert_eq!(row.split_whitespace().skip(1).collect::<Vec<_>>(), ["1", "1", "0", "0", "0", "0", "1"], "{out}");
        assert!(out.contains("rm -r ×2"), "{out}");
        assert!(out.contains("git push --force ×1") && out.contains("git reset --hard ×1"), "{out}");
        assert!(out.contains("note: Codex"), "{out}");
        assert!(out.trim_end().ends_with("ward would have set 4 of these on fire. github.com/GabrielCoelhoCruz/ward"), "{out}");
        for leak in ["secret-project", "/Users/me", "origin main", "HEAD~1"] {
            assert!(!out.contains(leak), "{leak} leaked:\n{out}");
        }
    }

    #[test]
    fn examples_show_each_destructive_command_once_with_home_as_tilde() {
        let out = render(&report(), true, "/Users/me");
        assert!(out.contains("rm -rf ~/code/secret-project\n") || out.contains("rm -rf ~/code/secret-project "), "{out}");
        assert!(out.contains("git push --force origin main"), "{out}");
        assert!(!out.contains("/Users/me"), "{out}");
        assert!(!out.contains("cargo test"), "only destructive commands are examples:\n{out}");
    }

    #[test]
    fn json_has_the_same_counts_and_no_command_text_by_default() {
        let v = to_json(&report(), false, "/Users/me");
        assert_eq!(v["days"], 30);
        assert_eq!(v["tools"][0]["tool"], "Claude Code");
        assert_eq!(v["tools"][0]["commands"], 4);
        assert_eq!(v["tools"][0]["destructive"]["total"], 3);
        assert_eq!(v["tools"][0]["destructive"]["no_ask"], 2);
        assert_eq!(v["tools"][0]["destructive"]["denied"], 1);
        assert_eq!(v["kinds"][0], json!({ "kind": "rm -r", "count": 2 }));
        assert!(!v.to_string().contains("secret-project"));
        assert!(v.get("examples").is_none());
        let v = to_json(&report(), true, "/Users/me");
        assert!(v["examples"].as_array().is_some_and(|e| e.iter().any(|c| c.as_str().unwrap().starts_with("rm -rf ~/"))));
    }

    #[test]
    fn an_empty_history_says_so() {
        let out = render(&Report { days: 7, tallies: vec![Tally::new("Claude Code")], ..Report::default() }, false, "/Users/me");
        assert!(out.contains("last 7 days"), "{out}");
        assert!(out.contains("no shell commands"), "{out}");
    }
}
