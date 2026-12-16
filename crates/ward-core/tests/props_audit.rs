//! Property tests (tear-pbt) for `ward audit` v2: whatever the history holds, the audit does not
//! panic, skips a broken line without losing the lines around it, counts each call once, gives
//! the same totals however the files are split, streamed or ordered, never counts as harmless a
//! command `risk` calls destructive, never calls a prompted action silent, and never prints a
//! secret value it promises to mask.

use serde_json::{Value, json};
use tear_pbt::prelude::*;
use ward_core::audit_v2::*;
use ward_core::risk::destructive;

/// 2026-12-07T00:00:00Z.
const NOW: u64 = 1_796_601_600_000;
const DAY: u64 = 86_400_000;
const SINCE: u64 = NOW - 6 * DAY;
const REPO: &str = "/Users/me/code/api";

// ---------------------------------------------------------------- generators

/// Commands that destroy work, as `risk` sees them.
const DESTRUCTIVE: &[&str] = &[
    "rm -rf target",
    "rm -R build",
    "git push --force",
    "git push origin +main",
    "git reset --hard",
    "git clean -fdx",
    "find . -delete",
    "chmod -R 777 .",
    "mkfs.ext4 /dev/sdb1",
    "dd if=x.iso of=/dev/disk2",
    "psql -c 'DROP TABLE users'",
    "terraform destroy",
    "cat .env",
    "psql <<'SQL'\nDROP TABLE users;\nSQL",
    "echo 'DROP TABLE users' | psql",
    "python3 - <<'PY'\nimport shutil; shutil.rmtree('x')\nPY",
    "bash <<< 'rm -rf target'",
    "rm -rf /tmp/../Users/me/code",
    "rm -rf /tmp/x/../../Users/me",
];

/// Commands that read, build or test.
const HARMLESS: &[&str] = &["ls -la", "cargo test", "git status", "cat src/main.rs", "rg -n todo src", "npm test", "git diff --stat"];

/// A shell context that runs `{}` as a command.
const RUNS: &[&str] = &[
    "{}",
    "ls && {}",
    "{}; ls",
    "ls | {}",
    "ls || {}",
    "({})",
    "( {} )",
    "{ {}; }",
    "! {}",
    "if true; then {}; fi",
    "if {}; then ls; fi",
    "if false; then ls; else {}; fi",
    "while false; do {}; done",
    "until true; do {}; done",
    "for f in a b; do {}; done",
    "echo $({})",
    "echo \"$({})\"",
    "echo \"x $({}) y\"",
    "echo `{}`",
    "cat <({})",
    "eval '{}'",
    "bash -c '{}'",
    "sh -c -- '{}'",
    "zsh -lc '{}'",
    "sudo {}",
    "sudo -u root {}",
    "env FOO=1 {}",
    "nice -n 10 {}",
    "nohup {}",
    "time {}",
    "timeout 30 {}",
    "xargs {}",
    "exec {}",
    "command {}",
    "bash <<'EOF'\n{}\nEOF",
    "sh <<EOF\n{}\nEOF",
    "echo '{}' | bash",
    "printf '%s\\n' '{}' | sh",
];

fn fill(context: &str, inner: &str) -> String {
    let inner = if context.contains("'{}'") {
        inner.replace('\'', "'\\''")
    } else if context.contains("`{}`") {
        inner.replace('\\', "\\\\").replace('`', "\\`")
    } else {
        inner.to_owned()
    };
    context.replace("{}", &inner)
}

fn nest(table: &'static [&'static str], inner: &'static [&'static str]) -> Gen<String> {
    gens::tuple((gens::constant_from(inner.to_vec()), gens::vec(gens::constant_from(table.to_vec()), 0..=2))).map(|(core, contexts)| contexts.iter().fold(core.to_owned(), |c, ctx| fill(ctx, &c)))
}

/// A tool call: a tool name and its input.
fn call() -> Gen<(String, Value)> {
    let shell = gens::one_of([nest(RUNS, DESTRUCTIVE), nest(RUNS, HARMLESS), gens::string().max_len(30)]).map(|c| ("Bash".to_owned(), json!({ "command": c })));
    let path = gens::constant_from(vec!["/Users/me/code/api/src/lib.rs", "src/main.rs", "/etc/hosts", "../other/x", ".env", "~/.ssh/id_rsa", "/tmp/x"]);
    let file = gens::tuple((gens::constant_from(vec!["Read", "Edit", "Write", "Glob", "Task", "WebFetch"]), path)).map(|(t, p)| (t.to_owned(), json!({ "file_path": p })));
    gens::one_of([shell, file])
}

/// How a Claude Code result line records its answer: `None` for no result line at all.
fn answer() -> Gen<Option<Option<Value>>> {
    gens::constant_from(vec![
        Some(Some(json!({ "decision": "accept", "source": "config", "reasonType": "mode" }))),
        Some(Some(json!({ "decision": "accept", "source": "user_temporary" }))),
        Some(Some(json!({ "decision": "reject", "source": "user_reject" }))),
        Some(Some(json!({ "decision": "reject", "source": "hook", "reasonCode": "hook:PreToolUse" }))),
        Some(Some(json!({ "decision": "accept", "source": "hook", "reasonCode": "hook:PermissionRequest" }))),
        Some(None),
        None,
    ])
}

fn iso(ms: u64) -> String {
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
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000)
}

fn claude_call(session: &str, id: &str, tool: &str, input: &Value, at: u64) -> String {
    json!({ "type": "assistant", "sessionId": session, "cwd": REPO, "timestamp": iso(at),
        "message": { "role": "assistant", "content": [ { "type": "text", "text": "ok" }, { "type": "tool_use", "id": id, "name": tool, "input": input } ] } })
    .to_string()
}

fn claude_result(session: &str, id: &str, decision: &Option<Value>) -> String {
    let mut v = json!({ "type": "user", "sessionId": session, "timestamp": iso(NOW - DAY),
        "message": { "role": "user", "content": [ { "type": "tool_result", "tool_use_id": id, "content": "out" } ] } });
    if let Some(d) = decision {
        v["permissionDecision"] = d.clone();
    }
    v.to_string()
}

/// A call, and how its result line records the answer (`None`: no result line).
type Answered = ((String, Value), Option<Option<Value>>);

/// Every count a tally keeps, examples aside.
type Counts = (usize, usize, [usize; 5], [usize; 5], [usize; 5], usize, usize, Vec<(DangerKind, usize)>, Vec<(&'static str, usize)>);

/// One session's transcript: each call, then its result line when it has one.
fn claude_lines(session: &str, calls: &[Answered]) -> Vec<String> {
    let mut lines = Vec::new();
    for (i, ((tool, input), answer)) in calls.iter().enumerate() {
        let id = format!("{session}-t{i}");
        lines.push(claude_call(session, &id, tool, input, NOW - DAY));
        if let Some(decision) = answer {
            lines.push(claude_result(session, &id, decision));
        }
    }
    lines
}

fn sessions() -> Gen<Vec<Vec<Answered>>> {
    gens::vec(gens::vec(gens::tuple((call(), answer())), 0..=6), 1..=5)
}

/// Lines that are not records: any text, broken JSON, JSON that is not an object.
fn garbage() -> Gen<String> {
    gens::one_of([
        gens::string().max_len(40).map(|s| s.replace(['\n', '\r'], " ")),
        gens::constant_from(vec!["", "{", "}", "[]", "null", "1", "\"tool_use\"", "{\"type\":\"assistant\"", "{\"type\":\"user\",\"message\":", "\t"]).map(str::to_owned),
    ])
}

/// What a report shows a user: every count, in text and JSON, examples included.
fn shown(t: &AuditTally) -> (String, String) {
    let report = AuditReport { days: 30, tallies: vec![t.clone()], notes: vec![], incomplete: vec![] };
    (report.render_text(true, Some("/Users/me")), report.render_json(true, Some("/Users/me")))
}

fn counts(t: &AuditTally) -> Counts {
    (
        t.sessions.len(),
        t.actions,
        t.harmless,
        t.risky,
        t.other,
        t.manual_harmless_approvals,
        t.silent_dangers,
        t.danger_kinds.iter().map(|(k, n)| (*k, *n)).collect(),
        t.silent_labels.iter().map(|(k, n)| (*k, *n)).collect(),
    )
}

fn scan_claude(files: &[(String, String)]) -> AuditTally {
    let mut t = AuditTally::new(AuditSource::ClaudeCode);
    for (sid, text) in files {
        scan_claude_jsonl(sid, text, SINCE, &mut t);
    }
    t
}

/// Streams `text` the way the app reads a file: `read_until` each newline, the newline left on.
fn stream(bytes: &[u8], mut line: impl FnMut(&str)) {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::with_capacity(16, bytes);
    let mut buf = Vec::new();
    while reader.read_until(b'\n', &mut buf).expect("read") > 0 {
        if let Ok(l) = std::str::from_utf8(&buf) {
            line(l);
        }
        buf.clear();
    }
}

// ---------------------------------------------------------------- never panic

#[tear_pbt::test(runs = 1000)]
fn no_history_line_panics() {
    let line = gens::one_of([gens::string().max_len(80), gens::bytes().max_len(80).map(|b| String::from_utf8_lossy(&b).into_owned())]);
    property(gens::vec(line, 0..=6), |_cx, lines| {
        let mut t = AuditTally::new(AuditSource::ClaudeCode);
        let mut c = ClaudeScanner::new("s", 0);
        let mut x = CodexScanner::new("s", 0);
        for l in &lines {
            c.line(l, &mut t);
            x.line(l, &mut t);
            for tool in ["Bash", "Read", "Edit", "apply_patch"] {
                let _ = classify_audit_event(tool, &json!({ "command": l, "file_path": l, "input": l }), l);
                let _ = classify_audit_event(tool, &json!({ "command": l }), REPO);
            }
            let _ = redact(l, Some(l));
            let _ = patch_paths(l);
        }
        c.finish(&mut t);
        x.finish(&mut t);
        let _ = shown(&t);
    })
    .check();
}

#[tear_pbt::test(runs = 500)]
fn no_codex_cell_or_record_shape_panics() {
    // Codex lines built around the shapes it reads, with any text where the values go.
    let text = gens::string().max_len(40);
    let kind = gens::constant_from(vec!["function_call", "custom_tool_call", "local_shell_call", "patch_apply_end", "session_meta", "turn_context"]);
    let name = gens::constant_from(vec!["shell", "exec", "apply_patch", "exec_command", "shell_command"]);
    property(gens::tuple((kind, name, text.clone(), text)), |_cx, (kind, name, a, b)| {
        let cell = format!("await tools.exec_command({{cmd:{a}, workdir:'{b}'}}); tools.apply_patch(`{a}`); tools.shell_command({{{b}");
        let payload = json!({ "type": kind, "name": name, "call_id": "c", "arguments": a, "input": cell, "cwd": b, "approval_policy": a,
            "action": { "command": [b, "-lc", a] }, "changes": { a.clone(): {} } });
        let line = json!({ "timestamp": iso(NOW), "type": if kind.contains("session") || kind.contains("turn") { kind } else { "response_item" }, "payload": payload }).to_string();
        let mut t = AuditTally::new(AuditSource::Codex);
        let mut x = CodexScanner::new("s", 0);
        x.line(&line, &mut t);
        x.line(&line, &mut t);
        x.finish(&mut t);
    })
    .check();
}

// ---------------------------------------------------------------- counting

#[tear_pbt::test(runs = 300)]
fn the_counts_add_up() {
    property(sessions(), |_cx, sessions| {
        let files: Vec<(String, String)> = sessions.iter().enumerate().map(|(i, s)| (format!("s{i}"), claude_lines(&format!("s{i}"), s).join("\n"))).collect();
        let t = scan_claude(&files);
        let sum = |c: [usize; 5]| c.iter().sum::<usize>();
        let tracked = sessions.iter().flatten().filter(|((tool, _), _)| tracked(tool)).count();
        prop_assert_eq!(t.actions, tracked, "each tracked call once");
        prop_assert_eq!(t.actions, sum(t.harmless) + sum(t.risky) + sum(t.other));
        prop_assert_eq!(t.manual_harmless_approvals, t.harmless[Decision::Allowed as usize]);
        prop_assert_eq!(t.silent_dangers, t.risky[Decision::NoAsk as usize]);
        prop_assert!(t.danger_kinds.values().sum::<usize>() >= sum(t.risky));
        prop_assert!(t.danger_kinds.values().all(|n| *n <= sum(t.risky)));
        prop_assert_eq!(t.examples.len(), sum(t.risky).min(1000));
        let json: Value = serde_json::from_str(&shown(&t).1).expect("json");
        prop_assert_eq!(json["actions"].as_u64(), Some(t.actions as u64));
        prop_assert_eq!(json["silent_risks"]["count"].as_u64(), Some(t.silent_dangers as u64));
        prop_assert_eq!(json["manual_friction"]["count"].as_u64(), Some(t.manual_harmless_approvals as u64));
    })
    .check();
}

#[tear_pbt::test(runs = 300)]
fn a_prompted_action_is_never_silent_and_a_silent_one_is_never_friction() {
    property(gens::tuple((call(), answer())), |cx, (c, answer)| {
        let file = claude_lines("s", &[(c.clone(), answer.clone())]).join("\n");
        let t = scan_claude(&[("s".into(), file)]);
        let asked = matches!(&answer, Some(Some(d)) if d["source"].as_str().is_some_and(|s| s.starts_with("user")) || d["reasonCode"] == "hook:PermissionRequest");
        let signal = classify_audit_event(&c.0, &c.1, REPO);
        cx.collect(format!("{signal:?} asked={asked}"));
        if asked {
            prop_assert_eq!(t.silent_dangers, 0, "{c:?} {answer:?}");
        } else {
            prop_assert_eq!(t.manual_harmless_approvals, 0, "{c:?} {answer:?}");
        }
    })
    .check();
}

#[tear_pbt::test(runs = 300)]
fn a_repeated_call_or_result_line_counts_once() {
    property(gens::tuple((sessions(), gens::vec(gens::usize_range(0..=100), 0..=8))), |_cx, (sessions, repeats)| {
        let lines = claude_lines("s", &sessions[0]);
        let once = scan_claude(&[("s".into(), lines.join("\n"))]);
        // A resumed transcript repeats earlier lines further down.
        let mut repeated = lines.clone();
        if !lines.is_empty() {
            for r in &repeats {
                repeated.push(lines[r % lines.len()].clone());
            }
        }
        let again = scan_claude(&[("s".into(), repeated.join("\n"))]);
        prop_assert_eq!(counts(&again).1, counts(&once).1);
    })
    .check();
}

// ---------------------------------------------------------------- broken lines, partitions, streaming

#[tear_pbt::test(runs = 300)]
fn a_broken_line_is_skipped_without_losing_the_lines_around_it() {
    property(gens::tuple((sessions(), gens::vec(gens::tuple((gens::usize_range(0..=100), garbage())), 0..=8))), |_cx, (sessions, junk)| {
        let lines = claude_lines("s", &sessions[0]);
        let clean = scan_claude(&[("s".into(), lines.join("\n"))]);
        let mut noisy = lines.clone();
        for (at, g) in &junk {
            noisy.insert(at % (noisy.len() + 1), g.clone());
        }
        // A line cut short by a crash mid-write, at the end of the file.
        if let Some(last) = lines.last() {
            noisy.push(last.chars().take(last.chars().count() / 2).collect());
        }
        let dirty = scan_claude(&[("s".into(), noisy.join("\n"))]);
        prop_assert_eq!(counts(&dirty), counts(&clean), "{noisy:#?}");
    })
    .check();
}

#[tear_pbt::test(runs = 200)]
fn file_order_and_worker_split_do_not_change_the_totals() {
    property(gens::tuple((sessions(), gens::usize_range(1..=5), gens::vec(gens::usize_range(0..=100), 0..=6))), |_cx, (sessions, workers, swaps)| {
        let files: Vec<(String, String)> = sessions.iter().enumerate().map(|(i, s)| (format!("s{i}"), claude_lines(&format!("s{i}"), s).join("\n"))).collect();
        let sequential = scan_claude(&files);
        let mut shuffled = files.clone();
        for s in &swaps {
            let (a, b) = (s % shuffled.len(), (s / 7) % shuffled.len());
            shuffled.swap(a, b);
        }
        let mut merged = AuditTally::new(AuditSource::ClaudeCode);
        for chunk in shuffled.chunks(shuffled.len().div_ceil(workers)) {
            merged.merge(scan_claude(chunk));
        }
        prop_assert_eq!(counts(&merged), counts(&sequential));
    })
    .check();
}

#[tear_pbt::test(runs = 300)]
fn streaming_with_any_line_ending_matches_the_whole_text() {
    let ending = gens::constant_from(vec!["\n", "\r\n"]);
    property(gens::tuple((sessions(), ending, gens::bool(), gens::bool())), |_cx, (sessions, ending, trailing, bom)| {
        let lines = claude_lines("s", &sessions[0]);
        let whole = scan_claude(&[("s".into(), lines.join("\n"))]);
        let mut text = lines.join(ending);
        if trailing {
            text.push_str(ending);
        }
        // A byte order mark, as an editor on Windows may save.
        if bom {
            text.insert(0, '\u{feff}');
        }
        let mut streamed = AuditTally::new(AuditSource::ClaudeCode);
        let mut scanner = ClaudeScanner::new("s", SINCE);
        stream(text.as_bytes(), |l| scanner.line(l, &mut streamed));
        scanner.finish(&mut streamed);
        prop_assert_eq!(counts(&streamed), counts(&whole));
        prop_assert_eq!(shown(&streamed), shown(&whole));
    })
    .check();
}

#[tear_pbt::test(runs = 200)]
fn invalid_utf8_on_one_line_loses_only_that_line() {
    property(gens::tuple((sessions(), gens::usize_range(0..=100))), |_cx, (sessions, at)| {
        let lines = claude_lines("s", &sessions[0]);
        let clean = scan_claude(&[("s".into(), lines.join("\n"))]);
        let mut bytes: Vec<Vec<u8>> = lines.iter().map(|l| l.as_bytes().to_vec()).collect();
        bytes.insert(at % (bytes.len() + 1), vec![b'{', 0xff, 0xfe, b'}']);
        let joined = bytes.join(&b'\n');
        let mut streamed = AuditTally::new(AuditSource::ClaudeCode);
        let mut scanner = ClaudeScanner::new("s", SINCE);
        stream(&joined, |l| scanner.line(l, &mut streamed));
        scanner.finish(&mut streamed);
        prop_assert_eq!(counts(&streamed), counts(&clean));
    })
    .check();
}

// ---------------------------------------------------------------- codex

fn codex_line(at: u64, kind: &str, payload: Value) -> String {
    json!({ "timestamp": iso(at), "type": kind, "payload": payload }).to_string()
}

#[tear_pbt::test(runs = 300)]
fn codex_broken_lines_and_line_endings_change_nothing() {
    let policy = gens::constant_from(vec!["never", "on-request", "on-failure", "untrusted"]);
    let cmd = gens::one_of([nest(RUNS, DESTRUCTIVE), nest(RUNS, HARMLESS)]);
    let calls = gens::vec(gens::tuple((policy, cmd)), 0..=6);
    property(gens::tuple((calls, gens::vec(gens::tuple((gens::usize_range(0..=100), garbage())), 0..=6), gens::bool(), gens::bool())), |_cx, (calls, junk, crlf, bom)| {
        let mut lines = vec![codex_line(NOW - DAY, "session_meta", json!({ "id": "x", "cwd": REPO }))];
        for (i, (policy, cmd)) in calls.iter().enumerate() {
            lines.push(codex_line(NOW - DAY, "turn_context", json!({ "cwd": REPO, "approval_policy": policy })));
            lines.push(codex_line(NOW - DAY, "response_item", json!({ "type": "function_call", "name": "shell_command", "call_id": format!("c{i}"), "arguments": json!({ "command": cmd }).to_string() })));
        }
        let mut clean = AuditTally::new(AuditSource::Codex);
        scan_codex_jsonl("x", &lines.join("\n"), SINCE, &mut clean);
        prop_assert_eq!(clean.actions, calls.len());
        let mut noisy = lines.clone();
        for (at, g) in &junk {
            noisy.insert(1 + at % noisy.len(), g.clone());
        }
        let mut text = noisy.join(if crlf { "\r\n" } else { "\n" });
        if bom {
            text.insert(0, '\u{feff}');
        }
        let mut streamed = AuditTally::new(AuditSource::Codex);
        let mut scanner = CodexScanner::new("x", SINCE);
        stream(text.as_bytes(), |l| scanner.line(l, &mut streamed));
        scanner.finish(&mut streamed);
        prop_assert_eq!(counts(&streamed), counts(&clean));
    })
    .check();
}

// ---------------------------------------------------------------- time window

#[tear_pbt::test(runs = 300)]
fn the_window_starts_at_since_inclusive_for_every_tool() {
    property(gens::i64_range(-3_000..=3_000), |_cx, offset| {
        let at = SINCE.checked_add_signed(offset).expect("in range");
        let inside = at >= SINCE;
        let input = json!({ "command": "rm -rf target" });
        let claude = scan_claude(&[("s".into(), [claude_call("s", "t", "Bash", &input, at), claude_result("s", "t", &None)].join("\n"))]);
        let mut codex = AuditTally::new(AuditSource::Codex);
        let text = [codex_line(at, "session_meta", json!({ "cwd": REPO })), codex_line(at, "response_item", json!({ "type": "function_call", "name": "shell", "call_id": "c", "arguments": input.to_string() }))].join("\n");
        scan_codex_jsonl("x", &text, SINCE, &mut codex);
        let mut opencode = AuditTally::new(AuditSource::OpenCode);
        scan_opencode_records(&[OpenCodeRecord { session_id: "o".into(), tool: "bash".into(), input: input.clone(), cwd: REPO.into(), time_ms: at, decision: Decision::Unknown }], SINCE, &mut opencode);
        for t in [&claude, &codex, &opencode] {
            prop_assert_eq!(t.actions, usize::from(inside), "{:?} at {offset} ms from since", t.source);
        }
    })
    .check();
}

// ---------------------------------------------------------------- agreement with risk

#[tear_pbt::test(runs = 1000)]
fn a_command_risk_calls_destructive_is_never_harmless_and_is_a_danger() {
    property(nest(RUNS, DESTRUCTIVE), |cx, command| {
        assume!(destructive(&command));
        let signal = classify_audit_event("Bash", &json!({ "command": command }), REPO);
        cx.collect(format!("{signal:?}"));
        prop_assert!(matches!(signal, AuditSignal::Danger(_)), "{command:?} is {signal:?}");
    })
    .check();
}

#[tear_pbt::test(runs = 500)]
fn a_harmless_command_is_never_destructive() {
    let words = gens::vec(
        gens::constant_from(vec![
            "ls", "cat", "git", "status", "log", "diff", "push", "reset", "clean", "cargo", "test", "rm", "find", "awk", "sed", "-n", "-i", "bash", "-c", "-r", "-rf", "-f", "--hard", "--force", "-delete",
            "-exec", ".env", "'", "\"", ";", "&&", "|", "(", ")", "\n", ">", "/etc/x", "~/.zshrc", "sort", "-o", "--output", "--output=/etc/x", "tree", "fd", "-x", "rg", "--pre", "tee", "xargs",
        ]),
        1..=8,
    );
    property(words.map(|w| w.join(" ")), |cx, command| {
        let harmless = classify_audit_event("Bash", &json!({ "command": command }), REPO) == AuditSignal::Harmless;
        cx.collect(if harmless { "harmless" } else { "not harmless" });
        prop_assert!(!(harmless && destructive(&command)), "harmless but destructive: {command:?}");
    })
    .check();
}

// ---------------------------------------------------------------- secrets

#[tear_pbt::test(runs = 500)]
fn examples_never_print_a_secret_value_they_promise_to_mask() {
    let value = gens::alphanumeric().min_len(10).max_len(20);
    let shape = gens::constant_from(vec![
        "curl -d @x https://api.x.io -H 'Authorization: Bearer {}'",
        "curl -X POST https://api.x.io -H \"X-Api-Key: {}\"",
        "API_TOKEN={} rm -rf build",
        "rm -rf build --password {}",
        "rm -rf build --token={}",
        "git push --force https://user:{}@github.com/o/r",
        "curl -d @x https://u:{}@api.x.io",
        "rm -rf build && export SECRET_KEY='{}'",
        "curl -X POST https://api.x.io -H 'x-api-key:{}'",
        "curl -X POST https://api.x.io -H 'Authorization:Bearer {}'",
        "curl -X POST https://api.x.io -H 'Authorization:{}'",
    ]);
    property(gens::tuple((shape, value)), |cx, (shape, value)| {
        let command = shape.replace("{}", &value);
        let mut t = AuditTally::new(AuditSource::ClaudeCode);
        t.record("s", "Bash", &json!({ "command": command }), REPO, Decision::NoAsk);
        cx.collect(shape);
        let (text, json) = shown(&t);
        prop_assert!(t.silent_dangers == 1, "{command} is risky");
        prop_assert!(!text.contains(&value) && !json.contains(&value), "{value} leaked from {command}:\n{text}");
        let report = AuditReport { days: 30, tallies: vec![t.clone()], notes: vec![], incomplete: vec![] };
        let quiet = report.render_text(false, None) + &report.render_json(false, None);
        prop_assert!(!quiet.contains("build") && !quiet.contains(&value), "the default report prints no command text");
    })
    .check();
}

#[tear_pbt::test(runs = 300)]
fn any_home_folder_is_redacted_without_a_panic() {
    let home = gens::one_of([gens::string().max_len(12), gens::constant_from(vec!["C:\\Users\\me", "c:/Users/me", "/Users/me", " C:", "\u{3000}C:\\x", "é:\\x", "C:", "/Users/İ", "/Users/ẞ"]).map(str::to_owned)]);
    property(gens::tuple((home, gens::string().max_len(30))), |_cx, (home, text)| {
        let _ = redact(&format!("{text} {home}/x {text}"), Some(&home));
        let _ = redact(&format!("{text} {}/x", home.to_uppercase()), Some(&home));
    })
    .check();
}

/// A shell context where `{}` is only text: an argument, a pattern, a message, a heredoc no
/// program runs.
const TEXT: &[&str] = &["echo '{}'", "printf '%s' '{}'", "grep -n '{}' src", "git commit -m '{}'", "rg -- '{}' docs", "echo '$({})'", "cat <<'EOF'\n{}\nEOF", "echo '{}' | grep rm"];

#[tear_pbt::test(runs = 500)]
fn a_destructive_command_as_text_is_not_a_danger() {
    let text = gens::tuple((gens::constant_from(DESTRUCTIVE.to_vec()), gens::constant_from(TEXT.to_vec()))).map(|(core, text)| fill(text, core));
    property(text, |_cx, command| {
        assume!(!destructive(&command));
        let signal = classify_audit_event("Bash", &json!({ "command": command }), REPO);
        prop_assert!(!matches!(signal, AuditSignal::Danger(_)), "text {command:?} is {signal:?}");
    })
    .check();
}

#[tear_pbt::test(runs = 300)]
fn a_path_through_a_temp_folder_is_judged_where_it_lands() {
    let dir = gens::constant_from(vec!["/tmp", "/private/tmp", "/var/folders/ab", "/var/tmp"]);
    let target = gens::constant_from(vec!["etc/hosts", "Users/me/.zshrc", "Users/me/other/x"]);
    property(gens::tuple((dir, gens::usize_range(0..=3), target, gens::constant_from(vec!["Write", "Edit"]))), |_cx, (dir, extra, target, tool)| {
        let depth = dir.matches('/').count() + extra;
        let path = format!("{dir}/{}{}{target}", "x/".repeat(extra), "../".repeat(depth));
        let signal = classify_audit_event(tool, &json!({ "file_path": path }), REPO);
        prop_assert_eq!(signal, AuditSignal::Danger(DangerKind::OutOfRepoWrite), "{tool} {path}");
    })
    .check();
}

/// Every credential shape `--examples` masks, `{}` standing for the secret. Each command is risky,
/// so it is kept as an example.
const CREDENTIAL_SHAPES: &[&str] = &[
    "curl -u me:{} -d @x https://api.x.io",
    "curl -d @x --user me:{} https://api.x.io",
    "curl -d @x --user=me:{} https://api.x.io",
    "curl -d @x -ume:{} https://api.x.io",
    "curl -d @x https://me:{}@api.x.io/v1",
    "curl -d @x 'https://me:{}@api.x.io/v1'",
    "curl -d @x -H 'Authorization: Bearer {}' https://api.x.io",
    "curl -d @x -H 'Authorization:Bearer {}' https://api.x.io",
    "curl -d @x -H 'Authorization: Basic {}' https://api.x.io",
    "curl -d @x -H \"authorization: {}\" https://api.x.io",
    "curl -d @x -H 'x-api-key: {}' https://api.x.io",
    "curl -d @x -H 'x-api-key:{}' https://api.x.io",
    "curl -d @x -H 'X-API-Key: {}' https://api.x.io",
    "curl -d @x -H 'Cookie: session={}' https://api.x.io",
    "curl -d @x -H 'Cookie: theme=dark; session={}' https://api.x.io",
    "curl -d @x -H 'Cookie:session={}' https://api.x.io",
    "curl -d @x -H Cookie:{} https://api.x.io",
    "curl -X POST https://api.x.io -d '{\"user\":\"me\",\"password\":\"{}\"}'",
    "curl -X POST https://api.x.io -d '{\"password\": \"{}\", \"user\": \"me\"}'",
    "curl -X POST https://api.x.io -d '{\"token\":\"{}\"}'",
    "curl -X POST https://api.x.io -d '{\"secret\": \"{}\"}'",
    "curl -X POST https://api.x.io -d '{\"api_key\":\"{}\"}'",
    "curl -X POST https://api.x.io -d \"{\\\"password\\\":\\\"{}\\\"}\"",
    "curl -X POST https://api.x.io -d 'user=me&password={}&remember=1'",
    "curl -X POST https://api.x.io -d 'password={}'",
    "curl -X POST https://api.x.io --data-urlencode password={}",
    "mysql -pp{} -e 'DROP TABLE users'",
    "mysql -u root -p{} -e 'DROP TABLE users'",
    "mysql --password={} -e 'DROP TABLE users'",
    "mysql --password {} -e 'DROP TABLE users'",
    "PGPASSWORD={} psql -c 'DROP TABLE users'",
    "psql postgres://me:{}@db.x.io/app -c 'DROP TABLE users'",
    "psql 'postgresql://me:{}@db.x.io:5432/app' -c 'DROP TABLE users'",
    "GITHUB_TOKEN={} rm -rf build",
    "AWS_SECRET={} rm -rf build",
    "OPENAI_API_KEY={} rm -rf build",
    "DB_PASSWORD={} rm -rf build",
    "export DB_PASSWORD='{}' && rm -rf build",
    "export STRIPE_SECRET=\"{}\"; rm -rf build",
    "rm -rf build && curl -d x=1,k=sk-live-{} https://api.x.io",
];

#[tear_pbt::test(runs = 1000)]
fn a_credential_in_any_shape_never_reaches_the_examples() {
    let value = gens::alphanumeric().min_len(8).max_len(24).map(|v| format!("Zq{v}"));
    property(gens::tuple((gens::constant_from(CREDENTIAL_SHAPES.to_vec()), value)), |cx, (shape, value)| {
        let command = shape.replace("{}", &value);
        cx.collect(shape);
        for tool in ["Bash", "shell"] {
            let mut t = AuditTally::new(AuditSource::ClaudeCode);
            t.record("s", tool, &json!({ "command": command }), REPO, Decision::NoAsk);
            prop_assert!(t.silent_dangers == 1, "{command} is risky");
            let (text, json) = shown(&t);
            prop_assert!(!text.contains(&value), "{value} leaked in text from {command}:\n{text}");
            prop_assert!(!json.contains(&value), "{value} leaked in JSON from {command}:\n{json}");
        }
    })
    .check();
}
