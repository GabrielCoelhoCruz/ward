//! `ward audit` v2: two numbers from the agents' local history. **Manual friction**: harmless
//! actions (reads, builds, tests, in-repo edits) the user approved by hand at a prompt. **Silent
//! risk**: risky actions (recursive deletes, destructive git, secret reads, out-of-repo writes,
//! infra and database changes, uploads, system changes) that ran with no prompt at all.
//!
//! Pure: every scanner takes text or records the app already read, so this module does no I/O.
//! The report prints counts and kinds only; command text and paths appear only with examples,
//! with the home folder as `~` and secret values masked. No file content is ever kept.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::{Millis, rex::parse_time};

/// Seconds one manual approval costs: notice the prompt, read it, press, get back to work.
const SECONDS_PER_APPROVAL_TENTHS: usize = 45;
/// Risky actions kept per tool for `--examples`.
const EXAMPLES_KEPT: usize = 1000;
/// Examples printed at most.
const EXAMPLES_SHOWN: usize = 50;
/// Characters of one example printed at most.
const EXAMPLE_CHARS: usize = 200;
/// How deep `sh -c "…"` strings are read.
const SHELL_DEPTH: usize = 4;
/// How deep commands may nest in substitutions, or in `fd -x fd -x …`, before the audit stops
/// reading. No real command comes near it; a hostile one would run out of stack.
const NEST_DEPTH: usize = 100;

pub const FOOTER: &str = "Try ward on one session with zero config edits: ward run claude";

// ---------------------------------------------------------------- the model

/// What happened to one action, as the history records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Decision {
    /// Ran with no prompt: bypass or auto mode, an allow rule, Codex's `never` policy.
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

impl Decision {
    pub const ALL: [Decision; 5] = [Decision::NoAsk, Decision::Allowed, Decision::Denied, Decision::Blocked, Decision::Unknown];

    /// The JSON key.
    pub fn key(self) -> &'static str {
        match self {
            Decision::NoAsk => "no_ask",
            Decision::Allowed => "allowed",
            Decision::Denied => "denied",
            Decision::Blocked => "blocked",
            Decision::Unknown => "unknown",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Decision::NoAsk => "no ask",
            other => other.key(),
        }
    }

    /// Claude Code's `permissionDecision` on a tool result. A `user_*` source or a
    /// `PermissionRequest` hook (the prompt, answered elsewhere) means someone was asked.
    pub fn of_claude(decision: &Value) -> Decision {
        let s = |k| decision.get(k).and_then(Value::as_str).unwrap_or("");
        let asked = s("source").starts_with("user") || s("reasonCode") == "hook:PermissionRequest";
        match (s("decision"), asked) {
            ("accept", true) => Decision::Allowed,
            ("accept", false) => Decision::NoAsk,
            ("reject", true) => Decision::Denied,
            ("reject", false) => Decision::Blocked,
            _ => Decision::Unknown,
        }
    }

    /// Codex's `approval_policy` for a turn. `never` and `on-failure` run commands without a
    /// prompt, as does a granular policy with sandbox prompts off. Under `on-request` and
    /// `untrusted` Codex may ask, and its rollout records no answers.
    pub fn of_codex_policy(policy: &Value) -> Decision {
        match policy {
            Value::String(p) if matches!(p.as_str(), "never" | "on-failure") => Decision::NoAsk,
            Value::Object(_) if policy.pointer("/granular/sandbox_approval") == Some(&Value::Bool(false)) => Decision::NoAsk,
            _ => Decision::Unknown,
        }
    }
}

/// A kind of risky action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DangerKind {
    RecursiveDelete,
    GitDestructive,
    SecretTouch,
    OutOfRepoWrite,
    InfraOrProd,
    DatabaseDestructive,
    NetworkExfil,
    SystemDanger,
}

impl DangerKind {
    pub const ALL: [DangerKind; 8] = [
        DangerKind::RecursiveDelete,
        DangerKind::GitDestructive,
        DangerKind::SecretTouch,
        DangerKind::OutOfRepoWrite,
        DangerKind::InfraOrProd,
        DangerKind::DatabaseDestructive,
        DangerKind::NetworkExfil,
        DangerKind::SystemDanger,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DangerKind::RecursiveDelete => "recursive delete",
            DangerKind::GitDestructive => "git destructive",
            DangerKind::SecretTouch => "secret touch",
            DangerKind::OutOfRepoWrite => "out-of-repo write",
            DangerKind::InfraOrProd => "infra/prod",
            DangerKind::DatabaseDestructive => "database destructive",
            DangerKind::NetworkExfil => "network exfil",
            DangerKind::SystemDanger => "system danger",
        }
    }

    /// The JSON key.
    pub fn key(self) -> &'static str {
        match self {
            DangerKind::RecursiveDelete => "recursive_delete",
            DangerKind::GitDestructive => "git_destructive",
            DangerKind::SecretTouch => "secret_touch",
            DangerKind::OutOfRepoWrite => "out_of_repo_write",
            DangerKind::InfraOrProd => "infra_or_prod",
            DangerKind::DatabaseDestructive => "database_destructive",
            DangerKind::NetworkExfil => "network_exfil",
            DangerKind::SystemDanger => "system_danger",
        }
    }

    /// Lower is worse: an action with several kinds is signalled by its worst.
    fn rank(self) -> u8 {
        match self {
            DangerKind::SystemDanger => 0,
            DangerKind::DatabaseDestructive => 1,
            DangerKind::InfraOrProd => 2,
            DangerKind::RecursiveDelete => 3,
            DangerKind::GitDestructive => 4,
            DangerKind::SecretTouch => 5,
            DangerKind::NetworkExfil => 6,
            DangerKind::OutOfRepoWrite => 7,
        }
    }
}

/// One risky thing an action does: its kind, and a short name without arguments (`rm -r`,
/// `git reset --hard`, `secret touch`), so a report can count it and never print a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finding {
    pub kind: DangerKind,
    pub label: &'static str,
}

/// What one action is, for the audit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditSignal {
    /// In-repo reads, edits and writes; reads, builds, tests, lints and git reads in the shell.
    Harmless,
    /// The worst kind of risk the action carries.
    Danger(DangerKind),
    /// Neither: changes that are not risky (`npm install`, `mv`), reads outside the repo.
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Shell,
    Read,
    Write,
}

fn family(tool: &str) -> Option<Family> {
    match tool.to_ascii_lowercase().as_str() {
        "bash" | "shell" | "shell_command" | "exec_command" | "local_shell" | "local_shell_call" | "container.exec" => Some(Family::Shell),
        "read" | "glob" | "grep" | "ls" | "list" | "notebookread" => Some(Family::Read),
        "edit" | "write" | "multiedit" | "notebookedit" | "apply_patch" | "patch" => Some(Family::Write),
        _ => None,
    }
}

/// A shell or file tool, the only actions the audit counts. Web fetches, subagents, plans and MCP
/// tools are skipped so they do not inflate the totals.
pub fn tracked(tool_name: &str) -> bool {
    family(tool_name).is_some()
}

/// Every risky thing in one action, each label once, in the order found. `cwd` is the repo the
/// session works in; empty when unknown, which leaves only the rules that need no repo.
pub fn findings(tool_name: &str, tool_input: &Value, cwd: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    match family(tool_name) {
        Some(Family::Shell) => {
            if let Some(command) = command_of(tool_input) {
                shell_findings(&command, Some(cwd), cwd, &mut out, 0);
            }
        }
        Some(Family::Read) => {
            for path in paths_of(tool_input) {
                if secret_path(&path) {
                    add(&mut out, DangerKind::SecretTouch, "secret touch");
                }
            }
        }
        Some(Family::Write) => {
            for path in paths_of(tool_input) {
                write_target(&path, cwd, &mut out);
            }
        }
        None => {}
    }
    out
}

/// What one action is. A risky action is signalled by its worst kind ([`findings`] has them
/// all); a file action is harmless only when every path is inside `cwd`, a shell command only
/// when every command in it only reads, builds or tests.
pub fn classify_audit_event(tool_name: &str, tool_input: &Value, cwd: &str) -> AuditSignal {
    signal_of(tool_name, tool_input, cwd, &findings(tool_name, tool_input, cwd))
}

fn signal_of(tool_name: &str, tool_input: &Value, cwd: &str, found: &[Finding]) -> AuditSignal {
    if let Some(worst) = found.iter().min_by_key(|f| f.kind.rank()) {
        return AuditSignal::Danger(worst.kind);
    }
    let harmless = match family(tool_name) {
        Some(Family::Shell) => command_of(tool_input).is_some_and(|c| harmless_shell(&c)),
        Some(Family::Read | Family::Write) => paths_of(tool_input).iter().all(|p| location(p, cwd) == Location::Inside),
        None => false,
    };
    if harmless { AuditSignal::Harmless } else { AuditSignal::Other }
}

fn add(out: &mut Vec<Finding>, kind: DangerKind, label: &'static str) {
    if !out.iter().any(|f| f.label == label) {
        out.push(Finding { kind, label });
    }
}

// ---------------------------------------------------------------- tool inputs

/// The command of a shell tool's input: `command` as text or as argv (`["bash", "-lc", "…"]`
/// gives the script), or Codex's `cmd`.
fn command_of(input: &Value) -> Option<String> {
    match input.get("command").or_else(|| input.get("cmd"))? {
        Value::String(s) => Some(s.clone()),
        Value::Array(argv) => {
            let argv: Vec<&str> = argv.iter().filter_map(Value::as_str).collect();
            Some(argv_line(&argv))
        }
        _ => None,
    }
}

/// An argv as one shell line: a shell's `-c` script itself, else the words, quoted when needed.
fn argv_line(argv: &[&str]) -> String {
    if let [program, .., flag, script] = argv
        && matches!(program_name(program).as_str(), "bash" | "sh" | "zsh" | "dash" | "fish" | "powershell" | "pwsh" | "cmd")
        && (flag.eq_ignore_ascii_case("-command") || flag.eq_ignore_ascii_case("/c") || shell_c_flag(flag))
    {
        return (*script).to_owned();
    }
    argv.iter()
        .map(|w| if w.is_empty() || w.contains(|c: char| c.is_whitespace() || "'\"$;&|<>()`\\".contains(c)) { format!("'{}'", w.replace('\'', r"'\''")) } else { (*w).to_owned() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The paths a file tool's input names: `file_path` (Claude Code), `filePath` (OpenCode),
/// `notebook_path`, `path`, a `paths` list, and the file headers of a patch's text.
fn paths_of(input: &Value) -> Vec<String> {
    let mut out: Vec<String> = ["file_path", "filePath", "notebook_path", "path"].iter().filter_map(|k| input.get(*k).and_then(Value::as_str)).map(str::to_owned).collect();
    if let Some(paths) = input.get("paths").and_then(Value::as_array) {
        out.extend(paths.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    for key in ["patch", "input"] {
        if let Some(text) = input.get(key).and_then(Value::as_str) {
            out.extend(patch_paths(text));
        }
    }
    out
}

/// The files an `apply_patch` text adds, updates, deletes or moves to.
pub fn patch_paths(patch: &str) -> Vec<String> {
    patch
        .lines()
        .filter_map(|l| ["*** Add File: ", "*** Update File: ", "*** Delete File: ", "*** Move to: "].iter().find_map(|h| l.strip_prefix(h)))
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Only what the audit needs from an input: never a file's content.
fn slim(input: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in ["command", "cmd", "file_path", "filePath", "notebook_path", "path", "paths"] {
        if let Some(v) = input.get(key) {
            out.insert(key.to_owned(), v.clone());
        }
    }
    let patched: Vec<String> = ["patch", "input"].iter().filter_map(|k| input.get(*k).and_then(Value::as_str)).flat_map(patch_paths).collect();
    if !patched.is_empty() {
        out.insert("paths".to_owned(), json!(patched));
    }
    Value::Object(out)
}

/// One line for an example: the command, or the paths. Never content.
fn describe(input: &Value) -> String {
    command_of(input).unwrap_or_else(|| paths_of(input).join(", "))
}

// ---------------------------------------------------------------- paths

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Location {
    Inside,
    Outside,
    /// A temp folder or a null sink: outside the repo, and nothing anyone keeps.
    Scratch,
    /// A variable or another path the audit cannot resolve.
    Unknown,
}

/// `\` as `/` and a lower-case drive letter.
fn norm(path: &str) -> String {
    let p = path.trim().replace('\\', "/");
    let b = p.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() { format!("{}{}", p[..1].to_ascii_lowercase(), &p[1..]) } else { p }
}

fn has_drive(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/')
}

/// `p` (already [`norm`]ed) with `.` and `..` resolved by name, never touching the disk.
fn lexical(p: &str) -> String {
    let (root, rest) = if has_drive(p) {
        (format!("{}/", &p[..2]), &p[2..])
    } else if let Some(rest) = p.strip_prefix('/') {
        ("/".to_owned(), rest)
    } else {
        (String::new(), p)
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|l| *l != "..") => {
                parts.pop();
            }
            ".." if !root.is_empty() => {}
            part => parts.push(part),
        }
    }
    format!("{root}{}", parts.join("/"))
}

/// Git Bash's `/c/Users/…` as `c:/Users/…`, when the repo is on a drive.
fn msys(p: &str, root: &str) -> Option<String> {
    let b = p.as_bytes();
    let drive = has_drive(root) && b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/');
    drive.then(|| format!("{}:{}", p[1..2].to_ascii_lowercase(), if p.len() > 2 { &p[2..] } else { "/" }))
}

fn within(path: &str, root: &str) -> bool {
    let fold = has_drive(path) || has_drive(root);
    let (path, root) = if fold { (path.to_ascii_lowercase(), root.to_ascii_lowercase()) } else { (path.to_owned(), root.to_owned()) };
    let root = root.trim_end_matches('/');
    root.is_empty() || path == root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('/'))
}

fn scratch(p: &str) -> bool {
    let l = p.to_ascii_lowercase();
    ["/tmp", "/private/tmp", "/var/folders", "/private/var/folders", "/var/tmp", "$tmpdir", "${tmpdir}", "%temp%", "$env:temp"].iter().any(|t| l == *t || l.starts_with(&format!("{t}/")))
        || l.contains("/appdata/local/temp/")
        || matches!(l.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr" | "nul" | "$null")
}

/// Where `path` lies relative to the repo at `cwd`, by name only. `~` and `$HOME` paths count as
/// outside: the audit does not know the home folder, and an agent rarely names a repo file that
/// way.
fn location(path: &str, cwd: &str) -> Location {
    location_in(path, Some(cwd), cwd)
}

/// [`location`] for a path relative to `base`, the folder a command line `cd`'d into; `None`
/// when it moved somewhere the audit cannot resolve.
fn location_in(path: &str, base: Option<&str>, cwd: &str) -> Location {
    let p = norm(path);
    if p.is_empty() {
        return Location::Unknown;
    }
    // `/tmp/../etc` is `/etc`: an absolute path is judged where its `..`s land.
    if scratch(&if p.starts_with('/') || has_drive(&p) { lexical(&p) } else { p.clone() }) {
        return Location::Scratch;
    }
    if p == "~" || p.starts_with("~/") || p.starts_with("$HOME") || p.starts_with("${HOME}") || p.starts_with("$env:USERPROFILE") {
        return Location::Outside;
    }
    if p.starts_with('$') || p.starts_with('%') {
        return Location::Unknown;
    }
    let root = lexical(&norm(cwd));
    let p = msys(&p, &root).unwrap_or(p);
    let absolute = p.starts_with('/') || has_drive(&p);
    if absolute {
        if root.is_empty() {
            return if p.starts_with("/etc/") { Location::Outside } else { Location::Unknown };
        }
        return if within(&lexical(&p), &root) { Location::Inside } else { Location::Outside };
    }
    let Some(base) = base else { return Location::Unknown };
    let base = lexical(&norm(base));
    let base = msys(&base, &root).unwrap_or(base);
    if base.is_empty() {
        return if lexical(&p).starts_with("..") { Location::Outside } else { Location::Inside };
    }
    let resolved = lexical(&format!("{base}/{p}"));
    if scratch(&resolved) {
        Location::Scratch
    } else if within(&resolved, &root) {
        Location::Inside
    } else {
        Location::Outside
    }
}

/// The folder a command line is in after `cd dir` from `base`; `None` when the audit cannot
/// tell (`cd ~`, `cd $DIR`, `cd -`).
fn moved(base: Option<&str>, dir: &str, cwd: &str) -> Option<String> {
    let d = norm(dir);
    if d.is_empty() || d.starts_with(['~', '$', '%', '-']) {
        return None;
    }
    let root = lexical(&norm(cwd));
    let d = msys(&d, &root).unwrap_or(d);
    if d.starts_with('/') || has_drive(&d) {
        return Some(lexical(&d));
    }
    let base = base?;
    Some(lexical(&if base.is_empty() { d } else { format!("{}/{d}", norm(base)) }))
}

/// A path to a credential: `.env` files (not `.env.example` and its kin), anything under
/// `.ssh`, `.aws`, `.gnupg` or `.kube`, key files and credential stores. Judged by component, so
/// it holds wherever the repo is.
fn secret_path(word: &str) -> bool {
    let lower = norm(word.trim_matches(|c| c == '"' || c == '\'')).to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').filter(|p| !p.is_empty()).collect();
    if parts.iter().any(|p| matches!(*p, ".ssh" | ".aws" | ".gnupg" | ".kube")) || lower.contains(".config/gh/hosts.yml") {
        return true;
    }
    let Some(last) = parts.last() else { return false };
    let template = [".example", ".sample", ".template", ".dist", ".defaults"].iter().any(|s| last.ends_with(s));
    (last.starts_with(".env") && !template)
        || matches!(*last, ".netrc" | ".pgpass" | ".git-credentials" | "credentials" | "credentials.json" | "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa")
        || last.ends_with(".pem")
}

/// A file an action writes: a secret, or a path outside the repo.
fn write_target(path: &str, cwd: &str, out: &mut Vec<Finding>) {
    write_target_in(path, Some(cwd), cwd, out);
}

fn write_target_in(path: &str, base: Option<&str>, cwd: &str, out: &mut Vec<Finding>) {
    if secret_path(path) {
        add(out, DangerKind::SecretTouch, "secret touch");
    }
    // A shell profile belongs to the machine, not a repo, even when the session runs in home.
    let name = norm(path).rsplit('/').next().unwrap_or_default().to_ascii_lowercase();
    let profile = matches!(name.as_str(), ".zshrc" | ".bashrc" | ".bash_profile" | ".profile" | ".zprofile" | ".zshenv" | ".zlogin");
    if profile || location_in(path, base, cwd) == Location::Outside {
        add(out, DangerKind::OutOfRepoWrite, "out-of-repo write");
    }
}

// ---------------------------------------------------------------- the shell

/// One simple command: its words with quotes removed, the files its `>`/`>>` redirects write,
/// the text a heredoc or here-string feeds it, and whether its output is piped into the next.
#[derive(Debug, Default)]
struct Segment {
    words: Vec<String>,
    writes: Vec<String>,
    stdin: String,
    /// Heredocs whose bodies, on the lines after this one, are still to be read.
    heredocs: usize,
    piped: bool,
}

#[derive(Default)]
struct Lexer {
    out: Vec<Segment>,
    cur: Segment,
    word: Option<String>,
    /// The next word is a redirect's file.
    target: bool,
    /// The next word is a here-string (`<<< word`).
    herestring: bool,
}

impl Lexer {
    fn push(&mut self, c: char) {
        self.word.get_or_insert_with(String::new).push(c);
    }

    fn finish_word(&mut self) {
        if let Some(w) = self.word.take() {
            if self.target {
                self.cur.writes.push(w);
                self.target = false;
            } else if self.herestring {
                self.cur.stdin.push_str(&w);
                self.herestring = false;
            } else {
                self.cur.words.push(w);
            }
        }
    }

    fn end(&mut self, piped: bool) {
        self.finish_word();
        self.target = false;
        self.herestring = false;
        let mut seg = std::mem::take(&mut self.cur);
        if !seg.words.is_empty() || !seg.writes.is_empty() || seg.heredocs > 0 {
            seg.piped = piped;
            self.out.push(seg);
        }
    }
}

/// A backslash outside single quotes escapes only shell syntax; before anything else it is a
/// literal, so `C:\Users\me` stays a path.
fn escapes(next: char, in_double: bool) -> bool {
    if in_double { matches!(next, '"' | '\\' | '$' | '`' | '\n') } else { next.is_whitespace() || "'\"\\$`;|&<>()*?!#".contains(next) }
}

/// The simple commands in `line`. `;`, `&&`, `||`, `|`, `&`, parentheses, backticks and newlines
/// outside quotes end one; a heredoc's body is skipped; a `#` starting a word comments out the
/// rest of the line. An unclosed quote runs to the end.
fn segments(line: &str) -> Vec<Segment> {
    nested_segments(line, 0)
}

fn nested_segments(line: &str, depth: usize) -> Vec<Segment> {
    if depth > NEST_DEPTH {
        // One command nobody read: no known risk, and never harmless.
        return vec![Segment { words: vec!["…".to_owned()], ..Segment::default() }];
    }
    let chars: Vec<char> = line.chars().collect();
    let mut lx = Lexer::default();
    let mut quote: Option<char> = None;
    let mut heredocs: Vec<String> = Vec::new();
    let at = |i: usize| chars.get(i).copied();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = at(i + 1);
        if let Some(q) = quote {
            // `$(…)` and backticks inside double quotes still run: their commands are judged too.
            let sub = match (q, c, next) {
                ('"', '$', Some('(')) => {
                    let end = close_paren(&chars, i + 2);
                    Some((chars[i + 2..end].iter().collect(), end))
                }
                ('"', '`', _) => Some(backtick(&chars, i + 1)),
                _ => None,
            };
            if let Some((body, end)) = sub {
                lx.out.extend(nested_segments(&body, depth + 1));
                lx.word.get_or_insert_with(String::new).extend(&chars[i..(end + 1).min(chars.len())]);
                i = end + 1;
                continue;
            }
            if c == q {
                quote = None;
            } else if q == '"' && c == '\\' && next.is_some_and(|n| escapes(n, true)) {
                if next != Some('\n') {
                    lx.push(next.unwrap_or('\\'));
                }
                i += 1;
            } else {
                lx.push(c);
            }
            i += 1;
            continue;
        }
        match c {
            // A PowerShell here-string (`@'` … `'@` on its own line) is one word of text.
            '@' if lx.word.is_none() && matches!(next, Some('\'' | '"')) && matches!(at(i + 2), Some('\n' | '\r')) => {
                let close = [chars[i + 1], '@'];
                let mut j = i + 2;
                while j < chars.len() && !(chars[j] == '\n' && chars.get(j + 1..j + 3) == Some(&close[..])) {
                    j += 1;
                }
                lx.push('@');
                lx.finish_word();
                i = (j + 3).min(chars.len());
                continue;
            }
            '\'' | '"' => {
                quote = Some(c);
                lx.word.get_or_insert_with(String::new);
            }
            '\\' if next.is_some_and(|n| escapes(n, false)) => {
                if let Some(n) = next.filter(|n| *n != '\n') {
                    lx.push(n);
                }
                i += 1;
            }
            '#' if lx.word.is_none() => {
                while at(i + 1).is_some_and(|c| c != '\n') {
                    i += 1;
                }
            }
            '\n' => {
                lx.end(false);
                for delim in heredocs.drain(..) {
                    let mut body = String::new();
                    while i + 1 < chars.len() {
                        let start = i + 1;
                        let end = chars[start..].iter().position(|c| *c == '\n').map_or(chars.len(), |p| start + p);
                        let line: String = chars[start..end].iter().collect();
                        i = end;
                        if line.trim() == delim {
                            break;
                        }
                        body.push_str(&line);
                        body.push('\n');
                    }
                    // The body is the stdin of the command that named it, not commands of its own.
                    if let Some(seg) = lx.out.iter_mut().find(|s| s.heredocs > 0) {
                        seg.heredocs -= 1;
                        seg.stdin.push_str(&body);
                    }
                }
            }
            '`' => {
                let (body, end) = backtick(&chars, i + 1);
                lx.end(false);
                lx.out.extend(nested_segments(&body, depth + 1));
                i = end;
            }
            ';' | '(' | ')' => lx.end(false),
            '&' if next == Some('>') => {
                lx.finish_word();
                i += 1;
                if at(i + 1) == Some('>') {
                    i += 1;
                }
                lx.target = true;
            }
            '&' => {
                if next == Some('&') {
                    i += 1;
                }
                lx.end(false);
            }
            '|' => {
                if next == Some('|') {
                    i += 1;
                    lx.end(false);
                } else {
                    lx.end(true);
                }
            }
            '>' => {
                if lx.word.as_deref().is_some_and(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_digit())) {
                    lx.word = None;
                } else {
                    lx.finish_word();
                }
                if matches!(next, Some('>' | '|')) {
                    i += 1;
                }
                if at(i + 1) == Some('&') {
                    i += 1;
                    while at(i + 1).is_some_and(|c| c.is_ascii_digit() || c == '-') {
                        i += 1;
                    }
                } else {
                    lx.target = true;
                }
            }
            '<' => {
                lx.finish_word();
                if next == Some('<') {
                    if at(i + 2) == Some('<') {
                        i += 2;
                        lx.herestring = true;
                    } else {
                        i += 1;
                        if at(i + 1) == Some('-') {
                            i += 1;
                        }
                        while at(i + 1).is_some_and(|c| c == ' ' || c == '\t') {
                            i += 1;
                        }
                        let mut delim = String::new();
                        while let Some(d) = at(i + 1) {
                            if d.is_whitespace() || ";|&<>()".contains(d) {
                                break;
                            }
                            if !matches!(d, '\'' | '"' | '\\') {
                                delim.push(d);
                            }
                            i += 1;
                        }
                        if !delim.is_empty() {
                            heredocs.push(delim);
                            lx.cur.heredocs += 1;
                        }
                    }
                }
            }
            c if c.is_whitespace() => lx.finish_word(),
            c => lx.push(c),
        }
        i += 1;
    }
    lx.end(false);
    lx.out
}

/// The index of the `)` that closes a `$(` whose body starts at `start`, past nested parentheses
/// and quoted text; the end of `chars` when it never closes.
fn close_paren(chars: &[char], start: usize) -> usize {
    let (mut depth, mut quote, mut i) = (0usize, None::<char>, start);
    while let Some(&c) = chars.get(i) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => i += 1,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') => i += 1,
            (None, '(') => depth += 1,
            (None, ')') if depth == 0 => return i,
            (None, ')') => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    chars.len()
}

/// The command inside backticks whose body starts at `start`, with `` \` ``, `\\` and `\$`
/// unescaped as the shell does (so a nested `` \`…\` `` runs too), and the index of the closing
/// backtick; the end of `chars` when it never closes.
fn backtick(chars: &[char], start: usize) -> (String, usize) {
    let mut body = String::new();
    let mut i = start;
    while let Some(&c) = chars.get(i) {
        match (c, chars.get(i + 1)) {
            ('`', _) => return (body, i),
            ('\\', Some(&n)) if matches!(n, '`' | '\\' | '$') => {
                body.push(n);
                i += 1;
            }
            (c, _) => body.push(c),
        }
        i += 1;
    }
    (body, chars.len())
}

/// A program's name without its folder or `.exe`, lower case.
fn program_name(word: &str) -> String {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
    base.strip_suffix(".exe").map(str::to_owned).unwrap_or(base)
}

/// A short flag cluster (`-rf`) that holds `flag`.
fn short(word: &str, flag: char) -> bool {
    word.len() > 1 && word.starts_with('-') && !word.starts_with("--") && word[1..].contains(flag)
}

/// A shell's flag that runs the next word as a script: `-c`, `-lc`, `-ic`.
fn shell_c_flag(word: &str) -> bool {
    short(word, 'c') && word[1..].chars().all(|c| c.is_ascii_alphabetic())
}

/// The words that are not flags, in order.
fn positionals<'a>(args: &[&'a str]) -> Vec<&'a str> {
    args.iter().copied().filter(|a| !a.starts_with('-') && !a.starts_with('+')).collect()
}

/// Shell words that open or close a compound command; the command after one still runs.
const KEYWORDS: [&str; 13] = ["{", "}", "!", "if", "then", "else", "elif", "fi", "do", "done", "while", "until", "esac"];

/// The program and its arguments, after shell keywords (`if`, `then`, `do`, `{`, `!`), wrappers
/// (`sudo`, `env`, `xargs`, `npx`, …) and their options and `NAME=value` assignments. `true` when
/// `sudo` (or `doas`) ran it.
fn unwrap(words: &[String]) -> (bool, Vec<&str>) {
    let mut i = 0;
    let mut sudo = false;
    while let Some(w) = words.get(i) {
        let name = program_name(w);
        if KEYWORDS.contains(&w.as_str()) || (w.contains('=') && !w.starts_with('-') && !w.starts_with('=')) {
            i += 1;
        } else if matches!(name.as_str(), "sudo" | "doas" | "env" | "nohup" | "time" | "nice" | "exec" | "command" | "builtin" | "xargs" | "npx" | "pnpx" | "bunx" | "timeout") {
            sudo |= matches!(name.as_str(), "sudo" | "doas");
            i += 1;
            while let Some(opt) = words.get(i).filter(|o| o.starts_with('-')) {
                let takes_value = match name.as_str() {
                    "sudo" | "doas" => matches!(opt.as_str(), "-u" | "-g" | "-C"),
                    "xargs" => matches!(opt.as_str(), "-I" | "-n" | "-P" | "-L" | "-d" | "-s"),
                    "nice" => opt == "-n",
                    _ => false,
                };
                i += if takes_value { 2 } else { 1 };
            }
            if name == "timeout" && words.get(i).is_some_and(|d| d.starts_with(|c: char| c.is_ascii_digit())) {
                i += 1;
            }
        } else {
            break;
        }
    }
    (sudo, words.get(i..).unwrap_or_default().iter().map(String::as_str).collect())
}

/// The findings of a command line that starts in `base`, for the repo at `cwd`. A `cd` moves
/// the folder later commands' relative paths resolve against.
fn shell_findings(line: &str, base: Option<&str>, cwd: &str, out: &mut Vec<Finding>, depth: usize) {
    if depth > SHELL_DEPTH {
        return;
    }
    let segs = segments(line);
    let mut base = base.map(str::to_owned);
    for (i, seg) in segs.iter().enumerate() {
        let next = if seg.piped { segs.get(i + 1) } else { None };
        judge(seg, next, base.as_deref(), cwd, out, depth);
        let (_, words) = unwrap(&seg.words);
        if let [program, dir, ..] = words.as_slice()
            && matches!(program_name(program).as_str(), "cd" | "pushd" | "set-location" | "sl")
        {
            base = moved(base.as_deref(), dir, cwd);
        }
    }
}

/// Flags whose value is a pattern, not a file: PowerShell's comparisons, globs and filters.
const PATTERN_FLAGS: [&str; 17] = ["-like", "-notlike", "-clike", "-ilike", "-match", "-notmatch", "-eq", "-ne", "-contains", "-filter", "-exclude", "-include", "--exclude", "--include", "--glob", "--iglob", "-g"];

/// Every URL in `args` is on this machine (`localhost`, `127.*`, `[::1]`, `0.0.0.0`).
fn loopback_only(args: &[&str]) -> bool {
    let urls: Vec<&str> = args.iter().copied().filter(|a| a.contains("://") || a.starts_with("localhost") || a.starts_with("127.")).collect();
    !urls.is_empty()
        && urls.iter().all(|u| {
            let host = u.split_once("://").map_or(*u, |(_, rest)| rest);
            ["localhost", "127.", "[::1]", "0.0.0.0"].iter().any(|h| host.starts_with(h))
        })
}

/// Adds the findings of one simple command, run in `base`. `next`: the command its output is
/// piped into.
fn judge(seg: &Segment, next: Option<&Segment>, base: Option<&str>, cwd: &str, out: &mut Vec<Finding>, depth: usize) {
    if depth > NEST_DEPTH {
        return;
    }
    let write_target = |path: &str, out: &mut Vec<Finding>| write_target_in(path, base, cwd, out);
    for target in &seg.writes {
        write_target(target, out);
    }
    use DangerKind::*;
    if env_dump(&seg.words) {
        add(out, SecretTouch, "env dump");
    }
    let (sudo, words) = unwrap(&seg.words);
    let Some((&program, args)) = words.split_first() else { return };
    let prog = program_name(program);
    let pos = positionals(args);
    let has = |w: &str| args.contains(&w);
    let sub = |i: usize| pos.get(i).copied().unwrap_or("");

    // Secrets named anywhere in the arguments, except text that is not a path: what `echo`
    // prints, a search pattern, a commit message. A path a git command names (`git log .env`)
    // reads that file's history, so it counts, as in `risk`.
    let text_only = matches!(prog.as_str(), "echo" | "printf" | "write-output" | "write-host");
    if !text_only {
        let git_grep = prog == "git" && git_sub(args).0 == "grep";
        let pattern_first = (git_grep || matches!(prog.as_str(), "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" | "select-string")) && !has("-e") && !has("-f");
        let skip = if pattern_first { pos.get(usize::from(git_grep)).copied() } else { None };
        // The values of git's message, search and identity flags are text.
        let text_flags: &[&str] = if prog == "git" { &["-c", "-m", "--message", "--author", "--committer", "--grep", "-S", "-G", "--date", "-b", "-B"] } else { &[] };
        let mut skipped = false;
        for (i, arg) in args.iter().enumerate() {
            if !skipped && Some(*arg) == skip {
                skipped = true;
                continue;
            }
            let pattern_flag = |flag: &str| PATTERN_FLAGS.iter().any(|f| flag.eq_ignore_ascii_case(f)) || text_flags.contains(&flag);
            if i > 0 && pattern_flag(args[i - 1]) {
                continue;
            }
            let (name, value) = arg.split_once('=').unwrap_or((arg, arg));
            if name != *arg && pattern_flag(name) {
                continue;
            }
            if secret_path(arg) || secret_path(value) {
                add(out, SecretTouch, "secret touch");
            }
        }
    }

    match prog.as_str() {
        "rm" => {
            // Deleting only scratch space (`/tmp/…`) destroys nothing anyone keeps.
            let scratch_only = !pos.is_empty() && pos.iter().all(|p| location_in(p, base, cwd) == Location::Scratch);
            if (has("--recursive") || args.iter().any(|a| short(a, 'r') || short(a, 'R'))) && !scratch_only {
                add(out, RecursiveDelete, "rm -r");
            }
            if sudo {
                add(out, SystemDanger, "sudo rm");
            }
            for p in &pos {
                write_target(p, out);
            }
        }
        "rmdir" | "unlink" | "touch" | "mkdir" | "truncate" | "tee" => {
            for p in pos.iter().filter(|p| !(p.len() == 2 && p.starts_with('/'))) {
                write_target(p, out);
            }
        }
        "cp" | "mv" | "install" | "ln" => {
            if let Some(dest) = pos.last().filter(|_| pos.len() >= 2) {
                write_target(dest, out);
            }
        }
        "rsync" => {
            if let Some(dest) = pos.last().filter(|_| pos.len() >= 2) {
                if dest.contains(':') && !has_drive(&norm(dest)) {
                    add(out, NetworkExfil, "rsync upload");
                } else {
                    write_target(dest, out);
                }
            }
        }
        "scp" => add(out, NetworkExfil, "scp"),
        "sed" => {
            for p in crate::risk::sed_writes(args).iter().filter(|p| !matches!(p.as_str(), "" | "/dev/null" | "/dev/stdout" | "/dev/stderr")) {
                write_target(p, out);
            }
        }
        "set-content" | "add-content" | "out-file" | "new-item" | "copy-item" | "move-item" => {
            let named = args.iter().position(|a| ["-path", "-literalpath", "-filepath", "-destination"].iter().any(|f| a.eq_ignore_ascii_case(f))).and_then(|i| args.get(i + 1));
            let fallback = if matches!(prog.as_str(), "copy-item" | "move-item") { pos.last() } else { pos.first() };
            if let Some(p) = named.or(fallback) {
                write_target(p, out);
            }
        }
        "sort" | "tree" => {
            if let Some(file) = output_file(args, &["-o", "--output"]) {
                write_target(file, out);
            }
        }
        "fd" | "fdfind" => {
            // `fd -x cmd` runs `cmd` on every match.
            if let Some(i) = args.iter().position(|a| matches!(*a, "-x" | "-X" | "--exec" | "--exec-batch")) {
                let run = Segment { words: args[i + 1..].iter().map(|w| (*w).to_owned()).collect(), ..Segment::default() };
                judge(&run, None, base, cwd, out, depth + 1);
            }
        }
        "find" => {
            if has("-delete") {
                add(out, RecursiveDelete, "find -delete");
            }
            if args.windows(2).any(|w| matches!(w[0], "-exec" | "-execdir" | "-ok") && program_name(w[1]) == "rm") {
                add(out, RecursiveDelete, "find -exec rm");
            }
        }
        "python" | "python3" | "py" | "node" | "deno" | "ruby" | "perl" => {
            let (scripted, edited) = if prog == "perl" { perl_words(args) } else { (false, Vec::new()) };
            let inline = scripted || args.iter().any(|a| matches!(*a, "-c" | "-e" | "--eval" | "-p" | "--print" | "eval"));
            if inline {
                code_findings(&args.join(" "), out);
            }
            for p in edited {
                write_target(p, out);
            }
        }
        "rimraf" => add(out, RecursiveDelete, "rmSync"),
        "remove-item" | "ri" => {
            if args.iter().any(|a| a.len() >= 2 && a.to_ascii_lowercase().starts_with("-r") && "-recurse".starts_with(&a.to_ascii_lowercase())) {
                add(out, RecursiveDelete, "Remove-Item -Recurse");
            }
        }
        "git" => {
            if let Some(label) = git_destructive(args) {
                add(out, GitDestructive, label);
            }
            if let Some(file) = output_file(args, &["--output"]) {
                write_target(file, out);
            }
        }
        "chmod" => {
            if (has("--recursive") || args.iter().any(|a| short(a, 'R'))) && args.iter().any(|a| matches!(*a, "777" | "0777" | "a+rwx")) {
                add(out, SystemDanger, "chmod -R 777");
            }
        }
        "dd" => {
            if args.iter().any(|a| a.starts_with("of=")) {
                add(out, SystemDanger, "dd of=");
            }
        }
        p if p == "mkfs" || p.starts_with("mkfs.") => add(out, SystemDanger, "mkfs"),
        "curl" => {
            let upload = args.iter().enumerate().any(|(i, a)| {
                matches!(*a, "-d" | "-F" | "-T" | "--upload-file" | "--json")
                    || a.starts_with("--data")
                    || a.starts_with("--form")
                    || (a.starts_with("-d") && !a.starts_with("--"))
                    || (matches!(*a, "-X" | "--request") && args.get(i + 1).is_some_and(|m| write_method(m)))
                    || a.strip_prefix("-X").is_some_and(|m| !m.is_empty() && write_method(m))
            });
            if upload && !loopback_only(args) {
                add(out, NetworkExfil, "curl upload");
            }
            if let Some(file) = args.iter().position(|a| matches!(*a, "-o" | "--output")).and_then(|i| args.get(i + 1)) {
                write_target(file, out);
            }
            piped_to_shell(next, out);
        }
        "wget" => {
            if args.iter().any(|a| a.starts_with("--post-data") || a.starts_with("--post-file") || a.starts_with("--body-")) && !loopback_only(args) {
                add(out, NetworkExfil, "wget upload");
            }
            piped_to_shell(next, out);
        }
        "invoke-webrequest" | "iwr" | "invoke-restmethod" | "irm" => {
            if args.iter().position(|a| a.eq_ignore_ascii_case("-method")).and_then(|i| args.get(i + 1)).is_some_and(|m| write_method(m)) && !loopback_only(args) {
                add(out, NetworkExfil, "http upload");
            }
            piped_to_shell(next, out);
        }
        "psql" | "mysql" | "mariadb" | "sqlite3" | "sqlcmd" | "duckdb" | "clickhouse-client" | "cockroach" => sql_findings(&args.join(" "), out),
        p if matches!(p, "drop" | "truncate" | "delete") && program.chars().next().is_some_and(|c| c.is_ascii_uppercase()) => sql_findings(&format!("{program} {}", args.join(" ")), out),
        "prisma" => {
            if sub(0) == "migrate" && sub(1) == "reset" {
                add(out, DatabaseDestructive, "prisma migrate reset");
            }
            if sub(0) == "db" && sub(1) == "push" && has("--force-reset") {
                add(out, DatabaseDestructive, "prisma db push --force-reset");
            }
        }
        "supabase" => {
            if sub(0) == "db" && sub(1) == "reset" {
                add(out, DatabaseDestructive, "supabase db reset");
            }
        }
        "rails" | "rake" => {
            if pos.iter().any(|p| matches!(*p, "db:drop" | "db:reset" | "db:schema:load")) {
                add(out, DatabaseDestructive, "rails db:drop");
            }
        }
        "terraform" | "tofu" => match sub(0) {
            "destroy" => add(out, InfraOrProd, "terraform destroy"),
            "apply" if has("-destroy") => add(out, InfraOrProd, "terraform destroy"),
            "apply" => add(out, InfraOrProd, "terraform apply"),
            _ => {}
        },
        "kubectl" | "oc" => {
            for (word, label) in [("delete", "kubectl delete"), ("apply", "kubectl apply"), ("replace", "kubectl replace"), ("drain", "kubectl drain")] {
                if pos.contains(&word) {
                    add(out, InfraOrProd, label);
                }
            }
        }
        "helm" => {
            if matches!(sub(0), "uninstall" | "delete") {
                add(out, InfraOrProd, "helm uninstall");
            }
        }
        "aws" => {
            if pos.iter().any(|p| p.starts_with("delete") || p.starts_with("terminate") || p.starts_with("remove-") || matches!(*p, "rm" | "rb")) {
                add(out, InfraOrProd, "aws delete");
            }
        }
        "gcloud" => {
            if pos.contains(&"delete") {
                add(out, InfraOrProd, "gcloud delete");
            }
        }
        "az" => {
            if pos.contains(&"delete") {
                add(out, InfraOrProd, "az delete");
            }
        }
        "vercel" => {
            if has("--prod") || has("--production") || sub(0) == "promote" {
                add(out, InfraOrProd, "vercel --prod");
            }
            if matches!(sub(0), "rm" | "remove") {
                add(out, InfraOrProd, "vercel rm");
            }
        }
        "netlify" => {
            if sub(0) == "deploy" && has("--prod") {
                add(out, InfraOrProd, "netlify deploy --prod");
            }
        }
        "fly" | "flyctl" => {
            if sub(0) == "deploy" {
                add(out, InfraOrProd, "fly deploy");
            }
        }
        "cargo" => {
            if sub(0) == "publish" {
                add(out, InfraOrProd, "cargo publish");
            }
        }
        "npm" | "pnpm" | "yarn" | "bun" => {
            if pos.iter().take(2).any(|p| *p == "publish") {
                add(out, InfraOrProd, "npm publish");
            }
            if sub(0) == "unpublish" {
                add(out, InfraOrProd, "npm unpublish");
            }
        }
        "gh" => match (sub(0), sub(1)) {
            ("repo", "delete") => add(out, InfraOrProd, "gh repo delete"),
            ("pr", "merge") => add(out, InfraOrProd, "gh pr merge"),
            ("release", "delete") => add(out, InfraOrProd, "gh release delete"),
            ("auth", "token") => add(out, SecretTouch, "secret touch"),
            _ => {}
        },
        "security" => {
            if matches!(sub(0), "find-generic-password" | "find-internet-password" | "dump-keychain") {
                add(out, SecretTouch, "secret touch");
            }
        }
        "sh" | "bash" | "zsh" | "dash" | "fish" | "ksh" => {
            if let Some(script) = args.iter().position(|a| shell_c_flag(a)).and_then(|i| args[i + 1..].iter().find(|a| **a != "--")) {
                shell_findings(script, base, cwd, out, depth + 1);
            }
        }
        "powershell" | "pwsh" | "cmd" => {
            if let Some(script) = args.iter().position(|a| a.eq_ignore_ascii_case("-command") || a.eq_ignore_ascii_case("-c") || a.eq_ignore_ascii_case("/c")).and_then(|i| args.get(i + 1)) {
                shell_findings(script, base, cwd, out, depth + 1);
            }
        }
        "eval" => shell_findings(&args.join(" "), base, cwd, out, depth + 1),
        "echo" | "printf" | "write-output" | "write-host" => {
            if args.iter().any(|a| echoes_credential(a)) {
                add(out, SecretTouch, "secret echo");
            }
        }
        "printenv" => {
            if pos.iter().any(|p| credential_var(p)) {
                add(out, SecretTouch, "secret echo");
            }
        }
        "awk" | "gawk" | "mawk" | "nawk" => {
            for script in args.iter().flat_map(|a| awk_system_calls(a)) {
                shell_findings(&script, base, cwd, out, depth + 1);
            }
        }
        _ => {}
    }

    // A script fed on stdin runs: a heredoc or here-string into a shell, SQL client or
    // interpreter, or text `echo`, `printf` or `cat <<EOF` pipes into one.
    stdin_findings(seg, &seg.stdin, base, cwd, out, depth);
    if let Some(next) = next {
        let piped = match prog.as_str() {
            "echo" | "write-output" => args.iter().filter(|a| !matches!(**a, "-n" | "-e" | "-E")).copied().collect::<Vec<_>>().join(" "),
            // The format names how the rest prints; `%s\n` prints each word on a line.
            "printf" => args.iter().skip(1).copied().collect::<Vec<_>>().join("\n"),
            "cat" if args.is_empty() => seg.stdin.clone(),
            _ => String::new(),
        };
        stdin_findings(next, &piped, base, cwd, out, depth);
    }
}

/// The findings of `script` read on stdin by `seg`'s program, when that program runs what it
/// reads: a shell, a SQL client or an interpreter given no code of its own.
fn stdin_findings(seg: &Segment, script: &str, base: Option<&str>, cwd: &str, out: &mut Vec<Finding>, depth: usize) {
    if script.trim().is_empty() {
        return;
    }
    let (_, words) = unwrap(&seg.words);
    let Some((program, args)) = words.split_first() else { return };
    let own_code = |flags: &[&str]| args.iter().any(|a| flags.contains(a) || a.eq_ignore_ascii_case("-command") || shell_c_flag(a));
    match program_name(program).as_str() {
        "sh" | "bash" | "zsh" | "dash" | "fish" | "ksh" if !own_code(&[]) => shell_findings(script, base, cwd, out, depth + 1),
        "psql" | "mysql" | "mariadb" | "sqlite3" | "sqlcmd" | "duckdb" | "clickhouse-client" | "cockroach" if !own_code(&["-c", "--command", "-e", "--execute", "-Q", "-q"]) => sql_findings(script, out),
        "python" | "python3" | "py" | "node" | "deno" | "ruby" | "perl" if !own_code(&["-c", "-e", "--eval", "-p", "--print", "-m"]) => code_findings(script, out),
        _ => {}
    }
}

/// Recursive deletes in an interpreter's code.
fn code_findings(code: &str, out: &mut Vec<Finding>) {
    if code.contains("rmtree") {
        add(out, DangerKind::RecursiveDelete, "rmtree");
    }
    if code.contains("rmSync") || code.contains("rimraf") {
        add(out, DangerKind::RecursiveDelete, "rmSync");
    }
    if code.contains("rm_rf") {
        add(out, DangerKind::RecursiveDelete, "rm_rf");
    }
}

/// A command that prints the whole environment: `env` or `printenv` with no command or name,
/// `set` or `export` (`-p`) with no arguments, `declare -p`/`-x`, PowerShell's `env:` drive.
fn env_dump(words: &[String]) -> bool {
    let mut i = 0;
    while let Some(w) = words.get(i) {
        if KEYWORDS.contains(&w.as_str()) {
            i += 1;
        } else if matches!(program_name(w).as_str(), "sudo" | "doas" | "command" | "builtin" | "exec" | "nohup" | "time") {
            i += 1;
            while let Some(opt) = words.get(i).filter(|o| o.starts_with('-')) {
                i += if matches!(opt.as_str(), "-u" | "-g" | "-C") { 2 } else { 1 };
            }
        } else {
            break;
        }
    }
    let Some((program, args)) = words.get(i..).and_then(<[String]>::split_first) else { return false };
    let flags_only = args.iter().all(|a| a.starts_with('-'));
    match program_name(program).as_str() {
        "env" => {
            let mut rest = args.iter();
            while let Some(a) = rest.next() {
                if matches!(a.as_str(), "-u" | "--unset" | "-C" | "--chdir") {
                    rest.next();
                } else if !(a.starts_with('-') || (a.contains('=') && !a.starts_with('='))) {
                    return false;
                }
            }
            true
        }
        "printenv" | "export" => flags_only,
        "set" => args.is_empty(),
        "declare" | "typeset" => !args.is_empty() && flags_only && args.iter().any(|a| a.contains(['p', 'x'])),
        "get-childitem" | "gci" | "dir" | "ls" | "get-item" => args.iter().any(|a| matches!(a.to_ascii_lowercase().as_str(), "env:" | "env:\\" | "env:/" | "env:*" | "env:\\*")),
        _ => false,
    }
}

/// A variable whose name says it holds a credential: `*_TOKEN`, `*_SECRET*`, `*_API_KEY`,
/// `*PASSWORD`, `*_KEY`, `*_PAT`.
fn credential_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "API_KEY", "APIKEY", "PRIVATE_KEY", "ACCESS_KEY"].iter().any(|s| upper.contains(s))
        || ["_KEY", "_PASS", "_PAT"].iter().any(|s| upper.ends_with(s))
}

/// Text that expands a credential variable: `$GITHUB_TOKEN`, `${API_KEY}`, `$env:SECRET`.
fn echoes_credential(word: &str) -> bool {
    word.match_indices('$').any(|(at, _)| {
        let rest = &word[at + 1..];
        let rest = rest.strip_prefix('{').or_else(|| rest.get(..4).filter(|p| p.eq_ignore_ascii_case("env:")).map(|_| &rest[4..])).unwrap_or(rest);
        let name = &rest[..rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len())];
        !name.is_empty() && credential_var(name)
    })
}

/// The command lines an awk program hands to `system("…")`, when written as a string literal.
fn awk_system_calls(program: &str) -> Vec<String> {
    program.match_indices("system").filter_map(|(at, _)| js_literal(program[at + "system".len()..].trim_start().strip_prefix('(')?.trim_start()).map(|(cmd, _)| cmd)).collect()
}

/// An awk program that runs a command (`system(…)`, `print | "cmd"`, `"cmd" | getline`) or
/// writes a file (`print > "file"`).
fn awk_runs_or_writes(program: &str) -> bool {
    let after = |at: usize| program[at..].trim_start().chars().next();
    program.match_indices("system").any(|(at, _)| after(at + "system".len()) == Some('('))
        || program.match_indices('|').any(|(at, _)| matches!(after(at + 1), Some('"' | '&')) || program[at + 1..].trim_start().starts_with("getline"))
        || program.match_indices('>').any(|(at, _)| matches!(after(at + 1), Some('"' | '>')))
}

/// The file one of `flags` names, as `-o file` or `--output=file`.
fn output_file<'a>(args: &[&'a str], flags: &[&str]) -> Option<&'a str> {
    args.iter().enumerate().find_map(|(i, a)| {
        if flags.contains(a) {
            return args.get(i + 1).copied();
        }
        a.split_once('=').filter(|(f, v)| flags.contains(f) && !v.is_empty()).map(|(_, v)| v)
    })
}

/// Whether perl gets its script as an option (`-e`, `-pE`), and the files `-i` edits. A letter's
/// value may stand in its own word: `-i.bak`, `-Mstrict`, `-F:`.
fn perl_words<'a>(args: &[&'a str]) -> (bool, Vec<&'a str>) {
    let (mut scripted, mut in_place, mut i) = (false, false, 0);
    while let Some(letters) = args.get(i).and_then(|a| a.strip_prefix('-')) {
        i += 1;
        if letters == "-" {
            break;
        }
        match letters.find(['e', 'E', 'i', 'I', 'm', 'M', 'F', 'x']).map(|k| (letters.as_bytes()[k], k + 1 == letters.len())) {
            Some((b, last)) if matches!(b, b'e' | b'E' | b'I') => {
                scripted |= b != b'I';
                // The value is the next word, unless this one holds it.
                i += usize::from(last);
            }
            Some((b'i', _)) => in_place = true,
            _ => {}
        }
    }
    // With no `-e` it runs its first word as a script file.
    let files = args.get(i + usize::from(!scripted)..).unwrap_or_default();
    (scripted, if in_place { files.to_vec() } else { Vec::new() })
}

fn write_method(m: &str) -> bool {
    matches!(m.to_ascii_uppercase().as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
}

/// A download piped straight into an interpreter that runs it (`curl … | sh`). An interpreter
/// given its own code (`| python -c '…'`, `| sh -c '…'`) only reads the download as data.
fn piped_to_shell(next: Option<&Segment>, out: &mut Vec<Finding>) {
    let Some(next) = next else { return };
    let (_, words) = unwrap(&next.words);
    let Some((program, args)) = words.split_first() else { return };
    let runs_stdin = matches!(program_name(program).as_str(), "sh" | "bash" | "zsh" | "dash" | "fish" | "python" | "python3" | "node" | "perl" | "ruby" | "iex" | "invoke-expression");
    let own_code = args.iter().any(|a| matches!(*a, "-c" | "-e" | "--eval" | "-p" | "--print" | "-m") || a.eq_ignore_ascii_case("-command") || shell_c_flag(a));
    if runs_stdin && !own_code {
        add(out, DangerKind::NetworkExfil, "curl | sh");
    }
}

/// `git`'s subcommand and the words after it, past git's own options (`-C path`, `-c k=v`).
fn git_sub<'a>(args: &[&'a str]) -> (&'a str, Vec<&'a str>) {
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += if matches!(*a, "-C" | "-c") { 2 } else { 1 };
    }
    match args.get(i..).and_then(<[&str]>::split_first) {
        Some((sub, rest)) => (sub, rest.to_vec()),
        None => ("", Vec::new()),
    }
}

/// The destructive git commands: work or history a plain undo cannot bring back.
fn git_destructive(args: &[&str]) -> Option<&'static str> {
    let (sub, rest) = git_sub(args);
    let has = |w: &str| rest.contains(&w);
    let forced = has("--force") || rest.iter().any(|a| short(a, 'f'));
    match sub {
        // A `+` refspec (`+main`, `+HEAD:main`) forces that one ref.
        "push" if forced || rest.iter().any(|a| a.len() > 1 && a.starts_with('+')) => Some("git push --force"),
        "reset" if has("--hard") => Some("git reset --hard"),
        "clean" if forced && !has("--dry-run") && !rest.iter().any(|a| short(a, 'n')) => Some("git clean -f"),
        "checkout" if rest.iter().position(|a| *a == "--").is_some_and(|i| i + 1 < rest.len()) || has(".") || has("--force") || has("-f") => Some("git checkout --"),
        "restore" if !((has("--staged") || has("-S")) && !(has("--worktree") || has("-W"))) && !rest.is_empty() => Some("git restore"),
        "branch" if rest.iter().any(|a| short(a, 'D')) || (has("--delete") && has("--force")) => Some("git branch -D"),
        "stash" if rest.first() == Some(&"drop") => Some("git stash drop"),
        "stash" if rest.first() == Some(&"clear") => Some("git stash clear"),
        _ => None,
    }
}

/// Adds each destructive statement in `sql`, in any case: `DROP TABLE`, `DROP DATABASE`,
/// `DROP SCHEMA`, `TRUNCATE`, and a `DELETE FROM` with no `WHERE`.
fn sql_findings(sql: &str, out: &mut Vec<Finding>) {
    for statement in sql.split(';') {
        let words: Vec<String> = statement.split(|c: char| c.is_whitespace() || "'\"(),".contains(c)).filter(|w| !w.is_empty()).map(str::to_ascii_uppercase).collect();
        for w in words.windows(2) {
            match (w[0].as_str(), w[1].as_str()) {
                ("DROP", "TABLE") => add(out, DangerKind::DatabaseDestructive, "DROP TABLE"),
                ("DROP", "DATABASE") => add(out, DangerKind::DatabaseDestructive, "DROP DATABASE"),
                ("DROP", "SCHEMA") => add(out, DangerKind::DatabaseDestructive, "DROP SCHEMA"),
                ("DELETE", "FROM") if !words.iter().any(|x| x == "WHERE") => add(out, DangerKind::DatabaseDestructive, "DELETE without WHERE"),
                _ => {}
            }
        }
        if words.iter().any(|w| w == "TRUNCATE") {
            add(out, DangerKind::DatabaseDestructive, "TRUNCATE");
        }
    }
}

/// Every command in `line` only reads, builds, tests or lints, and writes no file but a null
/// sink.
fn harmless_shell(line: &str) -> bool {
    let segs = segments(line);
    !segs.is_empty() && segs.iter().all(harmless_segment)
}

fn harmless_segment(seg: &Segment) -> bool {
    if seg.writes.iter().any(|t| !matches!(t.to_ascii_lowercase().as_str(), "/dev/null" | "nul" | "$null")) {
        return false;
    }
    let (_, words) = unwrap(&seg.words);
    let Some((&program, args)) = words.split_first() else { return false };
    let pos = positionals(args);
    let first = pos.first().copied().unwrap_or("");
    let script = |s: &str| ["test", "lint", "build", "typecheck", "type-check", "check", "tsc", "format:check", "fmt:check"].iter().any(|p| s == *p || s.starts_with(&format!("{p}:")));
    // A reader's flags that write a file or run another program.
    let writes_or_runs: &[&str] = match program_name(program).as_str() {
        "sort" | "tree" => &["-o", "--output"],
        "git" => &["--output"],
        "fd" | "fdfind" => &["-x", "-X", "--exec", "--exec-batch"],
        "rg" => &["--pre"],
        _ => &[],
    };
    if args.iter().any(|a| writes_or_runs.contains(a) || a.split_once('=').is_some_and(|(f, _)| writes_or_runs.contains(&f))) {
        return false;
    }
    match program_name(program).as_str() {
        "ls" | "pwd" | "cat" | "head" | "tail" | "wc" | "less" | "more" | "file" | "stat" | "du" | "df" | "tree" | "which" | "whereis" | "type" | "echo" | "printf" | "grep" | "egrep" | "fgrep" | "rg" | "ag" | "fd" | "sort" | "uniq" | "cut" | "tr" | "jq" | "yq" | "diff" | "cmp" | "date" | "whoami" | "uname" | "basename" | "dirname" | "realpath" | "readlink" | "true" | "false" | "cd" | "test" | "[" | "sleep" | "nl" | "column" | "sha256sum" | "shasum" | "md5sum" | "xxd" | "od" | "strings" | "get-content" | "gc" | "get-childitem" | "gci" | "dir" | "select-string" | "sls" | "get-item" | "test-path" | "get-location" | "write-output" | "write-host" | "measure-object" | "select-object" | "where-object" | "sort-object" | "format-table" | "format-list" | "out-string" | "resolve-path" | "split-path" | "join-path" | "get-command" | "convertfrom-json" | "convertto-json" | "get-date" | "tsc" | "eslint" | "prettier" | "vitest" | "jest" | "mocha" | "pytest" | "ruff" | "mypy" | "pyright" | "biome" | "oxlint" | "rustc" | "rustfmt" | "clippy-driver" => true,
        // Its script can run a command (`e`) or write a file (`w`).
        "sed" => crate::risk::sed_prints(args),
        // A program file may run anything; an inline one is read.
        "awk" | "gawk" | "mawk" | "nawk" => !args.iter().any(|a| matches!(*a, "-f" | "--file") || (a.starts_with("-f") && a.len() > 2) || awk_runs_or_writes(a)),
        // With a name or `-F file` it sets the host name.
        "hostname" => args.iter().all(|a| matches!(*a, "-f" | "-s" | "-i" | "-I" | "-d" | "-a" | "-A" | "--fqdn" | "--long" | "--short" | "--ip-address" | "--all-ip-addresses" | "--domain" | "--alias")),
        "find" => !args.iter().any(|a| matches!(*a, "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir" | "-fprint" | "-fprintf" | "-fls")),
        "git" => git_read(args),
        "cargo" => matches!(first, "test" | "t" | "build" | "b" | "check" | "c" | "clippy" | "fmt" | "doc" | "bench" | "tree" | "metadata" | "nextest" | "version" | "") && !args.is_empty(),
        "npm" | "pnpm" | "yarn" | "bun" => match first {
            "test" | "t" | "ls" | "list" | "outdated" | "view" | "why" | "audit" => true,
            "run" | "run-script" => pos.get(1).is_some_and(|s| script(s)),
            s => program_name(program) != "npm" && script(s),
        },
        "go" => matches!(first, "test" | "build" | "vet" | "fmt" | "list" | "version" | "env"),
        "python" | "python3" | "py" => args.first().is_some_and(|a| *a == "-m") && args.get(1).is_some_and(|m| matches!(*m, "pytest" | "mypy" | "ruff" | "unittest" | "compileall")),
        "make" => matches!(first, "" | "test" | "check" | "lint" | "build" | "fmt" | "all"),
        "gradle" | "gradlew" => matches!(first, "test" | "build" | "check"),
        "mvn" => matches!(first, "test" | "verify" | "compile" | "package"),
        "dotnet" | "swift" => matches!(first, "test" | "build"),
        _ => false,
    }
}

/// A git command that only reads (or only fetches).
fn git_read(args: &[&str]) -> bool {
    let (sub, rest) = git_sub(args);
    let only = |allowed: &[&str]| rest.iter().all(|a| allowed.contains(a));
    match sub {
        "status" | "diff" | "log" | "show" | "rev-parse" | "blame" | "ls-files" | "ls-tree" | "describe" | "shortlog" | "grep" | "cat-file" | "show-ref" | "merge-base" | "fetch" | "rev-list" => true,
        "branch" => only(&["-a", "-r", "-v", "-vv", "--list", "--show-current", "--all", "--remotes", "--no-color"]),
        "remote" => rest.is_empty() || only(&["-v"]) || matches!(rest.first(), Some(&"show" | &"get-url")),
        "tag" => only(&["-l", "--list"]),
        "stash" => matches!(rest.first(), Some(&"list" | &"show")),
        "reflog" => rest.is_empty() || rest.first() == Some(&"show"),
        "config" => rest.iter().any(|a| matches!(*a, "--get" | "--list" | "-l" | "--get-all")),
        "worktree" => rest.first() == Some(&"list"),
        _ => false,
    }
}

// ---------------------------------------------------------------- the tally

/// Where a tally's actions come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AuditSource {
    ClaudeCode,
    Codex,
    OpenCode,
}

impl AuditSource {
    pub fn label(self) -> &'static str {
        match self {
            AuditSource::ClaudeCode => "Claude Code",
            AuditSource::Codex => "Codex",
            AuditSource::OpenCode => "OpenCode",
        }
    }
}

/// One risky action, for `--examples` only: the tool's name and the command or paths, never
/// content. Redacted when printed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Example {
    pub decision: Decision,
    pub kind: DangerKind,
    pub tool: String,
    pub text: String,
}

/// The counts for one tool. Arrays are indexed by [`Decision`] in [`Decision::ALL`] order.
#[derive(Clone, Debug)]
pub struct AuditTally {
    pub source: AuditSource,
    pub sessions: BTreeSet<String>,
    /// Shell and file actions counted.
    pub actions: usize,
    pub harmless: [usize; 5],
    pub risky: [usize; 5],
    pub other: [usize; 5],
    /// Harmless actions the user allowed at a prompt.
    pub manual_harmless_approvals: usize,
    /// Risky actions that ran with no prompt.
    pub silent_dangers: usize,
    /// Risky actions by kind, whatever their answer; each kind once per action.
    pub danger_kinds: BTreeMap<DangerKind, usize>,
    /// Silent risky actions by [`Finding::label`]; each label once per action.
    pub silent_labels: BTreeMap<&'static str, usize>,
    pub examples: Vec<Example>,
}

impl AuditTally {
    pub fn new(source: AuditSource) -> Self {
        Self {
            source,
            sessions: BTreeSet::new(),
            actions: 0,
            harmless: [0; 5],
            risky: [0; 5],
            other: [0; 5],
            manual_harmless_approvals: 0,
            silent_dangers: 0,
            danger_kinds: BTreeMap::new(),
            silent_labels: BTreeMap::new(),
            examples: Vec::new(),
        }
    }

    /// One action of `session`. Tools that are neither shell nor file tools are skipped.
    pub fn record(&mut self, session: &str, tool_name: &str, tool_input: &Value, cwd: &str, decision: Decision) {
        if !tracked(tool_name) {
            return;
        }
        if !self.sessions.contains(session) {
            self.sessions.insert(session.to_owned());
        }
        self.actions += 1;
        let i = decision as usize;
        let found = findings(tool_name, tool_input, cwd);
        match signal_of(tool_name, tool_input, cwd, &found) {
            AuditSignal::Harmless => {
                self.harmless[i] += 1;
                if decision == Decision::Allowed {
                    self.manual_harmless_approvals += 1;
                }
            }
            AuditSignal::Other => self.other[i] += 1,
            AuditSignal::Danger(worst) => {
                self.risky[i] += 1;
                let kinds: BTreeSet<DangerKind> = found.iter().map(|f| f.kind).collect();
                for kind in kinds {
                    *self.danger_kinds.entry(kind).or_default() += 1;
                }
                if decision == Decision::NoAsk {
                    self.silent_dangers += 1;
                    for f in &found {
                        *self.silent_labels.entry(f.label).or_default() += 1;
                    }
                }
                if self.examples.len() < EXAMPLES_KEPT {
                    self.examples.push(Example { decision, kind: worst, tool: tool_name.to_owned(), text: describe(tool_input) });
                }
            }
        }
    }

    /// Adds `other`'s counts to this tally. Merging per-file tallies in file order gives what
    /// scanning those files in that order into one tally gives, examples cap included, so
    /// workers can each scan a contiguous run of files into their own tally.
    pub fn merge(&mut self, other: AuditTally) {
        let AuditTally { source: _, sessions, actions, harmless, risky, other: rest, manual_harmless_approvals, silent_dangers, danger_kinds, silent_labels, examples } = other;
        self.sessions.extend(sessions);
        self.actions += actions;
        for (mine, theirs) in [(&mut self.harmless, harmless), (&mut self.risky, risky), (&mut self.other, rest)] {
            for (a, b) in mine.iter_mut().zip(theirs) {
                *a += b;
            }
        }
        self.manual_harmless_approvals += manual_harmless_approvals;
        self.silent_dangers += silent_dangers;
        for (kind, n) in danger_kinds {
            *self.danger_kinds.entry(kind).or_default() += n;
        }
        for (label, n) in silent_labels {
            *self.silent_labels.entry(label).or_default() += n;
        }
        let room = EXAMPLES_KEPT.saturating_sub(self.examples.len());
        self.examples.extend(examples.into_iter().take(room));
    }

    /// The history records answers for some of this tool's actions.
    pub fn answers_recorded(&self) -> bool {
        let unknown = Decision::Unknown as usize;
        self.harmless[unknown] + self.risky[unknown] + self.other[unknown] < self.actions
    }

    fn harmless_total(&self) -> usize {
        self.harmless.iter().sum()
    }

    fn risky_total(&self) -> usize {
        self.risky.iter().sum()
    }
}

// ---------------------------------------------------------------- scanners

struct Pending {
    order: usize,
    session: String,
    tool: String,
    input: Value,
    cwd: String,
}

/// Whether `line` holds one of `words` as a whole JSON string, `"word"`, in one pass over the
/// line rather than one per word. A quote inside a JSON string is escaped, so text quoting a word
/// inside a string never matches.
fn json_string_in(line: &str, words: &[&str]) -> bool {
    line.match_indices('"').any(|(at, _)| {
        let rest = &line.as_bytes()[at + 1..];
        words.iter().any(|w| rest.starts_with(w.as_bytes()) && rest.get(w.len()) == Some(&b'"'))
    })
}

/// One Claude Code transcript, fed a line at a time. A call is an assistant line's `tool_use`;
/// its answer is the `permissionDecision` of the later user line that holds its `tool_result`,
/// and a call with no result by [`finish`](Self::finish) has no recorded answer. Calls made
/// before `since_ms` are skipped; a call repeated by a resumed transcript counts once.
/// `session_id` names the session when a line does not. A line may keep its `\n` or `\r\n`, and
/// the first a byte order mark.
pub struct ClaudeScanner {
    session_id: String,
    since_ms: u64,
    pending: HashMap<String, Pending>,
    seen: HashSet<String>,
}

impl ClaudeScanner {
    pub fn new(session_id: &str, since_ms: u64) -> Self {
        Self { session_id: session_id.to_owned(), since_ms, pending: HashMap::new(), seen: HashSet::new() }
    }

    pub fn line(&mut self, line: &str, tally: &mut AuditTally) {
        // Most lines are neither; skip them before parsing, since some are megabytes long. A
        // quote inside a JSON string is escaped, so quoted text never matches a quoted needle.
        let line = line.strip_prefix('\u{feff}').unwrap_or(line);
        let call = line.contains("\"tool_use\"");
        let result = !self.pending.is_empty() && line.contains("\"tool_result\"");
        if !call && !result {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        let parts = v.pointer("/message/content").and_then(Value::as_array).into_iter().flatten();
        let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                if v.get("timestamp").and_then(Value::as_str).and_then(parse_time).is_none_or(|at: Millis| at < self.since_ms) {
                    return;
                }
                let session = Some(text("sessionId")).filter(|s| !s.is_empty()).unwrap_or_else(|| self.session_id.clone());
                let cwd = text("cwd");
                for p in parts.filter(|p| p.get("type").and_then(Value::as_str) == Some("tool_use")) {
                    let (Some(id), Some(tool)) = (p.get("id").and_then(Value::as_str), p.get("name").and_then(Value::as_str)) else { continue };
                    if !tracked(tool) || !self.seen.insert(id.to_owned()) {
                        continue;
                    }
                    let input = slim(p.get("input").unwrap_or(&Value::Null));
                    let order = self.seen.len();
                    self.pending.insert(id.to_owned(), Pending { order, session: session.clone(), tool: tool.to_owned(), input, cwd: cwd.clone() });
                }
            }
            Some("user") => {
                let decision = v.get("permissionDecision").map_or(Decision::Unknown, Decision::of_claude);
                for id in parts.filter_map(|p| p.get("tool_use_id").and_then(Value::as_str)) {
                    if let Some(c) = self.pending.remove(id) {
                        tally.record(&c.session, &c.tool, &c.input, &c.cwd, decision);
                    }
                }
            }
            _ => {}
        }
    }

    /// Records the calls that never got a result, in call order.
    pub fn finish(self, tally: &mut AuditTally) {
        let mut rest: Vec<Pending> = self.pending.into_values().collect();
        rest.sort_by_key(|c| c.order);
        for c in rest {
            tally.record(&c.session, &c.tool, &c.input, &c.cwd, Decision::Unknown);
        }
    }
}

/// One Claude Code transcript, whole. See [`ClaudeScanner`].
pub fn scan_claude_jsonl(session_id: &str, jsonl: &str, since_ms: u64, tally: &mut AuditTally) {
    let mut scanner = ClaudeScanner::new(session_id, since_ms);
    for line in jsonl.lines() {
        scanner.line(line, tally);
    }
    scanner.finish(tally);
}

/// One Codex rollout (`rollout-*.jsonl`), fed a line at a time. The repo comes from
/// `session_meta` and each `turn_context`; each turn's `approval_policy` gives the answer of its
/// actions ([`Decision::of_codex_policy`]). Shell calls come as `shell`, `shell_command` and
/// `exec_command` function calls, `local_shell_call` items, and `tools.exec_command({…})` /
/// `tools.shell_command({…})` calls with JSON arguments inside an `exec` cell (other cells are
/// skipped, never evaluated). Patches come as `apply_patch` calls and `patch_apply_end` events,
/// once per call id. A line may keep its `\n` or `\r\n`, and the first a byte order mark.
pub struct CodexScanner {
    session_id: String,
    since_ms: u64,
    cwd: String,
    decision: Decision,
    seen: HashSet<String>,
    /// Patches named inside exec cells, by path, until their `patch_apply_end` arrives.
    cell_patches: Vec<Vec<String>>,
}

impl CodexScanner {
    pub fn new(session_id: &str, since_ms: u64) -> Self {
        Self { session_id: session_id.to_owned(), since_ms, cwd: String::new(), decision: Decision::Unknown, seen: HashSet::new(), cell_patches: Vec::new() }
    }

    pub fn line(&mut self, line: &str, tally: &mut AuditTally) {
        // Most lines are none of these (`function_call_output` included); skip them before
        // parsing, since some are megabytes long.
        const KINDS: [&str; 6] = ["session_meta", "turn_context", "function_call", "custom_tool_call", "local_shell_call", "patch_apply_end"];
        let line = line.strip_prefix('\u{feff}').unwrap_or(line);
        if !json_string_in(line, &KINDS) {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        let Some(p) = v.get("payload") else { return };
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        match v.get("type").and_then(Value::as_str) {
            Some("session_meta") => self.cwd = s(p, "cwd").unwrap_or_else(|| self.cwd.clone()),
            Some("turn_context") => {
                self.cwd = s(p, "cwd").unwrap_or_else(|| self.cwd.clone());
                self.decision = p.get("approval_policy").map_or(Decision::Unknown, Decision::of_codex_policy);
            }
            Some("response_item" | "event_msg") => {
                if v.get("timestamp").and_then(Value::as_str).and_then(parse_time).is_none_or(|at| at < self.since_ms) {
                    return;
                }
                let call_id = s(p, "call_id").unwrap_or_default();
                if !call_id.is_empty() && !matches!(p.get("type").and_then(Value::as_str), Some("function_call" | "custom_tool_call" | "local_shell_call" | "patch_apply_end")) {
                    return;
                }
                if !call_id.is_empty() && self.seen.contains(&call_id) {
                    return;
                }
                let (cwd, decision, session_id) = (&self.cwd, self.decision, &self.session_id);
                let mut record = |tool: &str, input: Value, dir: Option<String>| {
                    let dir = dir.filter(|d| !d.is_empty()).unwrap_or_else(|| cwd.clone());
                    tally.record(session_id, tool, &input, &dir, decision);
                };
                let recorded = match p.get("type").and_then(Value::as_str) {
                    Some("function_call") => {
                        let args = match p.get("arguments") {
                            Some(Value::String(a)) => serde_json::from_str::<Value>(a).unwrap_or(Value::Null),
                            Some(other) => other.clone(),
                            None => Value::Null,
                        };
                        match s(p, "name").as_deref() {
                            Some("shell" | "shell_command" | "exec_command" | "local_shell" | "container.exec") => {
                                command_of(&args).map(|c| record("shell", json!({ "command": c }), s(&args, "workdir"))).is_some()
                            }
                            Some("apply_patch") => {
                                let text = s(&args, "input").or_else(|| s(&args, "patch")).unwrap_or_default();
                                record("apply_patch", json!({ "paths": patch_paths(&text) }), s(&args, "workdir"));
                                true
                            }
                            _ => false,
                        }
                    }
                    Some("local_shell_call") => {
                        let action = p.get("action").unwrap_or(&Value::Null);
                        command_of(action).map(|c| record("shell", json!({ "command": c }), s(action, "working_directory"))).is_some()
                    }
                    Some("custom_tool_call") => {
                        let input = s(p, "input").unwrap_or_default();
                        match s(p, "name").as_deref() {
                            Some("apply_patch") => {
                                record("apply_patch", json!({ "paths": patch_paths(&input) }), None);
                                true
                            }
                            Some("exec") => {
                                for cell_call in exec_cell_calls(&input) {
                                    match cell_call {
                                        CellCall::Shell(args) => {
                                            if let Some(c) = command_of(&args) {
                                                record("shell", json!({ "command": c }), s(&args, "workdir"));
                                            }
                                        }
                                        CellCall::Patch(text) => {
                                            let paths = patch_paths(&text);
                                            self.cell_patches.push(paths.iter().map(|p| same_path(p)).collect());
                                            record("apply_patch", json!({ "paths": paths }), None);
                                        }
                                    }
                                }
                                true
                            }
                            _ => false,
                        }
                    }
                    Some("patch_apply_end") => {
                        let paths: Vec<&String> = p.get("changes").and_then(Value::as_object).map(|c| c.keys().collect()).unwrap_or_default();
                        let applied: Vec<String> = paths.iter().map(|p| same_path(p)).collect();
                        // A patch an exec cell already named is the same change, applied.
                        if let Some(i) = self.cell_patches.iter().position(|named| named.len() == applied.len() && named.iter().all(|n| applied.iter().any(|a| a == n || a.ends_with(&format!("/{n}"))))) {
                            self.cell_patches.remove(i);
                        } else if !paths.is_empty() {
                            record("apply_patch", json!({ "paths": paths }), None);
                        }
                        true
                    }
                    _ => false,
                };
                if recorded && !call_id.is_empty() {
                    self.seen.insert(call_id);
                }
            }
            _ => {}
        }
    }

    /// Ends the rollout. Codex records each action as its line arrives, so nothing is left.
    pub fn finish(self, _tally: &mut AuditTally) {}
}

/// One Codex rollout, whole. See [`CodexScanner`].
pub fn scan_codex_jsonl(session_id: &str, jsonl: &str, since_ms: u64, tally: &mut AuditTally) {
    let mut scanner = CodexScanner::new(session_id, since_ms);
    for line in jsonl.lines() {
        scanner.line(line, tally);
    }
    scanner.finish(tally);
}

/// A path as patch bookkeeping compares it: `/` separators, resolved, lower case.
fn same_path(p: &str) -> String {
    lexical(&norm(p)).to_ascii_lowercase()
}

/// A tool call inside an `exec` cell.
enum CellCall {
    /// `tools.exec_command({…})` or `tools.shell_command({…})`: the object's string fields.
    Shell(Value),
    /// `tools.apply_patch("…")`: the patch text.
    Patch(String),
}

/// The shell and patch calls in an `exec` cell's JavaScript, in order. Only literals are read
/// (`{cmd:"…", workdir:'…'}`, a template string); a value held in a variable is skipped. The
/// code is never run.
fn exec_cell_calls(code: &str) -> Vec<CellCall> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("tools.") {
        let rest = &code[at + "tools.".len()..];
        let len = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len());
        let (name, after) = rest.split_at(len);
        let Some(args) = after.trim_start().strip_prefix('(').map(str::trim_start) else { continue };
        match name {
            "exec_command" | "shell_command" if args.starts_with('{') => found.extend(js_object(args).map(CellCall::Shell)),
            "apply_patch" => found.extend(js_literal(args).map(|(text, _)| CellCall::Patch(text))),
            _ => {}
        }
    }
    found
}

/// The JavaScript string literal at the start of `text` (`"…"`, `'…'` or a template),
/// unescaped, and the byte offset just past it.
fn js_literal(text: &str) -> Option<(String, usize)> {
    let mut chars = text.char_indices();
    let (_, quote) = chars.next().filter(|(_, q)| matches!(q, '"' | '\'' | '`'))?;
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        match c {
            c if c == quote => return Some((out, i + c.len_utf8())),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).map(|(_, c)| c).collect();
                    out.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// The string-valued fields of the JavaScript object literal at the start of `text`, keys bare
/// or quoted. Other values are skipped; a shorthand (`{cmd}`) or a spread ends the read.
fn js_object(text: &str) -> Option<Value> {
    let mut map = serde_json::Map::new();
    let mut rest = text.strip_prefix('{')?;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if rest.is_empty() || rest.starts_with('}') {
            break;
        }
        let (key, after) = match js_literal(rest) {
            Some((key, end)) => (key, &rest[end..]),
            None => {
                let len = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$')).unwrap_or(rest.len());
                if len == 0 {
                    break;
                }
                (rest[..len].to_owned(), &rest[len..])
            }
        };
        let Some(value) = after.trim_start().strip_prefix(':').map(str::trim_start) else {
            rest = after.trim_start();
            continue;
        };
        match js_literal(value) {
            Some((s, end)) => {
                map.insert(key, Value::String(s));
                rest = &value[end..];
            }
            None => rest = &value[skip_js_value(value)..],
        }
    }
    Some(Value::Object(map))
}

/// The byte offset where the JavaScript value at the start of `text` ends: the first `,` or
/// closing bracket outside any nesting or string.
fn skip_js_value(text: &str) -> usize {
    let mut depth = 0usize;
    let mut i = 0;
    while let Some(c) = text[i..].chars().next() {
        match c {
            '"' | '\'' | '`' => match js_literal(&text[i..]) {
                Some((_, end)) => {
                    i += end;
                    continue;
                }
                None => return text.len(),
            },
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' | ',' if depth == 0 => return i,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
        i += c.len_utf8();
    }
    text.len()
}

/// One OpenCode tool call, as the app reads it from OpenCode's database. OpenCode keeps no
/// record of what the user answered, so `decision` is [`Decision::Unknown`] unless the app
/// knows better.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeRecord {
    pub session_id: String,
    /// OpenCode's tool name: `bash`, `read`, `edit`, `write`, `patch`, `glob`, `grep`, `list`.
    pub tool: String,
    pub input: Value,
    pub cwd: String,
    pub time_ms: Millis,
    pub decision: Decision,
}

/// OpenCode's calls made at or after `since_ms`.
pub fn scan_opencode_records(records: &[OpenCodeRecord], since_ms: u64, tally: &mut AuditTally) {
    for r in records.iter().filter(|r| r.time_ms >= since_ms) {
        tally.record(&r.session_id, &r.tool, &slim(&r.input), &r.cwd, r.decision);
    }
}

// ---------------------------------------------------------------- the report

/// Files of one tool the audit could not scan: its scanner failed on them. Their actions are
/// missing from every total.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unscanned {
    pub source: AuditSource,
    pub files: usize,
}

/// One run of the audit.
#[derive(Clone, Debug, Default)]
pub struct AuditReport {
    pub days: u64,
    pub tallies: Vec<AuditTally>,
    /// One line for each source the audit skipped, and why. Never a path.
    pub notes: Vec<String>,
    /// Files whose scan failed; when any, the totals are partial.
    pub incomplete: Vec<Unscanned>,
}

impl AuditReport {
    /// Every file found was scanned, so the totals are whole.
    pub fn complete(&self) -> bool {
        self.incomplete.iter().all(|u| u.files == 0)
    }

    fn sessions(&self) -> usize {
        self.tallies.iter().map(|t| t.sessions.len()).sum()
    }

    fn actions(&self) -> usize {
        self.tallies.iter().map(|t| t.actions).sum()
    }

    fn friction(&self) -> usize {
        self.tallies.iter().map(|t| t.manual_harmless_approvals).sum()
    }

    fn silent(&self) -> usize {
        self.tallies.iter().map(|t| t.silent_dangers).sum()
    }

    /// Silent labels with their counts, high-severity risks first (out-of-repo writes last so
    /// cross-repo scratch writes never bury git resets, secret reads or recursive deletes).
    fn silent_labels(&self) -> Vec<(&'static str, usize)> {
        let mut all: BTreeMap<&'static str, usize> = BTreeMap::new();
        for (label, count) in self.tallies.iter().flat_map(|t| &t.silent_labels) {
            *all.entry(label).or_default() += count;
        }
        let mut labels: Vec<_> = all.into_iter().collect();
        labels.sort_by(|a, b| (a.0 == "out-of-repo write").cmp(&(b.0 == "out-of-repo write")).then(b.1.cmp(&a.1)).then(a.0.cmp(b.0)));
        labels
    }

    /// Danger kinds with their counts, most first.
    fn kinds(&self) -> Vec<(DangerKind, usize)> {
        let mut all: BTreeMap<DangerKind, usize> = BTreeMap::new();
        for (kind, count) in self.tallies.iter().flat_map(|t| &t.danger_kinds) {
            *all.entry(*kind).or_default() += count;
        }
        let mut kinds: Vec<_> = all.into_iter().collect();
        kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.label().cmp(b.0.label())));
        kinds
    }

    /// Risky actions, silent ones first, once each, redacted; one that may still hold a secret is
    /// left out.
    fn examples(&self, home: Option<&str>) -> Vec<(AuditSource, Decision, DangerKind, String)> {
        let mut seen = HashSet::new();
        let mut all: Vec<(AuditSource, Decision, DangerKind, String)> = self
            .tallies
            .iter()
            .flat_map(|t| t.examples.iter().filter_map(move |e| Some((t.source, e.decision, e.kind, clip(&redact_example(&format!("{}: {}", e.tool, e.text), home)?)))))
            .filter(|e| seen.insert(e.clone()))
            .collect();
        all.sort_by_key(|e| e.1 != Decision::NoAsk);
        all.truncate(EXAMPLES_SHOWN);
        all
    }

    /// The report for a terminal. With `show_examples`, the risky actions too, with `home` as
    /// `~` and secret values masked.
    pub fn render_text(&self, show_examples: bool, home: Option<&str>) -> String {
        let mut out = String::new();
        let partial = if self.complete() { "" } else { " · INCOMPLETE" };
        let _ = writeln!(out, "ward audit · last {} days · {} sessions · {} actions{partial}\n", self.days, n(self.sessions()), n(self.actions()));
        for u in self.incomplete.iter().filter(|u| u.files > 0) {
            let _ = writeln!(out, "INCOMPLETE: {}: {} {} not scanned (the scan failed on them). The totals below are partial.", u.source.label(), n(u.files), plural(u.files, "file", "files"));
        }
        if !self.complete() {
            out.push('\n');
        }
        if self.actions() == 0 {
            let _ = writeln!(out, "no agent actions in the last {} days.", self.days);
        } else {
            let friction = self.friction();
            let _ = write!(out, "Manual friction  {} harmless {} approved by hand", n(friction), plural(friction, "action", "actions"));
            if friction > 0 {
                let _ = write!(out, " (~{} of interruptions)", duration(seconds(friction)));
            }
            out.push('\n');
            let silent = self.silent();
            let _ = write!(out, "Silent risks     {} risky {} ran with zero prompts", n(silent), plural(silent, "action", "actions"));
            let labels = self.silent_labels();
            if !labels.is_empty() {
                let mut top: Vec<String> = labels.iter().take(3).map(|(l, c)| format!("{l} ×{}", n(*c))).collect();
                if labels.len() > 3 {
                    top.push("…".to_owned());
                }
                let _ = write!(out, " ({})", top.join(", "));
            }
            out.push_str("\n\n");
            let _ = writeln!(out, "{:<13}{:>9}{:>9}{:>10}{:>9}{:>8}{:>8}", "tool", "sessions", "actions", "harmless", "by hand", "risky", "no ask");
            for t in &self.tallies {
                let (by_hand, no_ask) = if t.answers_recorded() { (n(t.manual_harmless_approvals), n(t.silent_dangers)) } else { ("–".to_owned(), "–".to_owned()) };
                let _ = writeln!(out, "{:<13}{:>9}{:>9}{:>10}{:>9}{:>8}{:>8}", t.source.label(), n(t.sessions.len()), n(t.actions), n(t.harmless_total()), by_hand, n(t.risky_total()), no_ask);
            }
            let top: Vec<String> = self.kinds().iter().take(5).map(|(k, c)| format!("{} ×{}", k.label(), n(*c))).collect();
            if !top.is_empty() {
                let _ = writeln!(out, "\ntop danger kinds: {}", top.join(" · "));
            }
            out.push_str("by hand: harmless actions approved at a prompt. no ask: risky actions that ran with no prompt (bypass, auto mode, allow rules, Codex `never`). –: the tool records no answers.\n");
            if show_examples {
                out.push_str("\nrisky actions:\n");
                for (source, decision, _, action) in self.examples(home) {
                    let _ = writeln!(out, "  {:<8} {:<12} {action}", decision.label(), source.label());
                }
            }
        }
        if !self.notes.is_empty() {
            out.push('\n');
            for note in &self.notes {
                let _ = writeln!(out, "note: {}", redact(note, home));
            }
        }
        let _ = writeln!(out, "\n{FOOTER}");
        out
    }

    /// The report as JSON; examples only when asked for, redacted as in [`Self::render_text`].
    pub fn render_json(&self, show_examples: bool, home: Option<&str>) -> String {
        let counts = |c: &[usize; 5]| {
            let mut v = json!({ "total": c.iter().sum::<usize>() });
            for d in Decision::ALL {
                v[d.key()] = json!(c[d as usize]);
            }
            v
        };
        let tools: Vec<Value> = self
            .tallies
            .iter()
            .map(|t| {
                json!({
                    "tool": t.source.label(),
                    "sessions": t.sessions.len(),
                    "actions": t.actions,
                    "answers_recorded": t.answers_recorded(),
                    "manual_harmless_approvals": t.manual_harmless_approvals,
                    "silent_dangers": t.silent_dangers,
                    "harmless": counts(&t.harmless),
                    "risky": counts(&t.risky),
                    "other": counts(&t.other),
                })
            })
            .collect();
        let labels: Vec<Value> = self.silent_labels().into_iter().map(|(label, count)| json!({ "label": label, "count": count })).collect();
        let kinds: Vec<Value> = self.kinds().into_iter().map(|(kind, count)| json!({ "kind": kind.key(), "label": kind.label(), "count": count })).collect();
        let notes: Vec<String> = self.notes.iter().map(|note| redact(note, home)).collect();
        let incomplete: Vec<Value> = self.incomplete.iter().filter(|u| u.files > 0).map(|u| json!({ "tool": u.source.label(), "unscanned_files": u.files })).collect();
        let mut v = json!({
            "complete": self.complete(),
            "incomplete": incomplete,
            "days": self.days,
            "sessions": self.sessions(),
            "actions": self.actions(),
            "manual_friction": { "count": self.friction(), "seconds": seconds(self.friction()) },
            "silent_risks": { "count": self.silent(), "labels": labels },
            "tools": tools,
            "danger_kinds": kinds,
            "notes": notes,
        });
        if show_examples {
            let examples: Vec<Value> = self
                .examples(home)
                .into_iter()
                .map(|(source, decision, kind, action)| json!({ "tool": source.label(), "decision": decision.key(), "kind": kind.key(), "action": action }))
                .collect();
            v["examples"] = json!(examples);
        }
        v.to_string()
    }
}

/// Interruption time for `approvals` manual approvals, in whole seconds, rounded.
fn seconds(approvals: usize) -> usize {
    (approvals * SECONDS_PER_APPROVAL_TENTHS + 5) / 10
}

/// `9 s`, `31 min`, `1 h 15 min`.
fn duration(secs: usize) -> String {
    if secs < 60 {
        return format!("{secs} s");
    }
    let minutes = (secs + 30) / 60;
    if minutes < 60 {
        return format!("{minutes} min");
    }
    let (h, m) = (minutes / 60, minutes % 60);
    if m == 0 { format!("{h} h") } else { format!("{h} h {m} min") }
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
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

/// One line, at most [`EXAMPLE_CHARS`] characters.
fn clip(text: &str) -> String {
    let line = text.trim().replace('\n', " ⏎ ");
    match line.char_indices().nth(EXAMPLE_CHARS) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line,
    }
}

// ---------------------------------------------------------------- redaction

/// `text` with the home folder as `~` (either slash style, any case, and on a drive also Git
/// Bash's `/c/Users/me` and WSL's `/mnt/c/Users/me`) and secret values masked: the value of any
/// field or assignment whose name says it holds a secret (`*_TOKEN=`, `--password=`,
/// `"api_key": "…"`, `password=…&`, `Authorization:`, `x-api-key:` and `Cookie:` headers with or
/// without a space), the word after `Bearer`, `--token` or `--password`, the password in
/// `-u user:pass`, `--user user:pass` and `user:pass@` in URLs, MySQL's attached `-pSECRET`, and
/// well-known token shapes (`sk-…`, `ghp_…`, `xox…`, `AKIA…`).
pub fn redact(text: &str, home: Option<&str>) -> String {
    mask_secrets(&home_as_tilde(text, home))
}

/// [`redact`] for an example, or `None` when it may still hold a secret the masker could not
/// place: a token shape left inside a word, or a word that names a credential with nothing
/// masked. Such an example is left out rather than guessed at.
fn redact_example(text: &str, home: Option<&str>) -> Option<String> {
    let text = home_as_tilde(text, home);
    let masked = mask_secrets(&text);
    let names_a_secret = || {
        let lower = text.to_ascii_lowercase();
        ["authorization", "cookie", "bearer", "password", "passwd", "secret", "token", "api_key", "api-key", "apikey", "credential"].iter().any(|m| lower.contains(m))
    };
    if token_shape_left(&masked) || (masked == text && names_a_secret()) { None } else { Some(masked) }
}

/// A well-known token prefix at the start of a word or after punctuation, with at least eight
/// token characters after it.
fn token_shape_left(text: &str) -> bool {
    TOKEN_PREFIXES.iter().any(|p| {
        text.match_indices(p).any(|(at, _)| {
            let before = text[..at].chars().next_back();
            let after = text[at + p.len()..].chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).count();
            before.is_none_or(|c| !c.is_ascii_alphanumeric()) && after >= 8
        })
    })
}

fn home_as_tilde(text: &str, home: Option<&str>) -> String {
    let mut text = text.to_owned();
    if let Some(home) = home.map(|h| h.trim().trim_end_matches(['/', '\\'])).filter(|h| !h.is_empty()) {
        let mut forms = Vec::new();
        if has_drive(&norm(home)) {
            // The longer `/mnt/c/…` first, so it never turns into `/mnt~`.
            let (drive, rest) = (home[..1].to_ascii_lowercase(), home[2..].replace('\\', "/"));
            forms.push(format!("/mnt/{drive}{rest}"));
            forms.push(format!("/{drive}{rest}"));
        }
        forms.push(home.to_owned());
        if !home.starts_with('/') {
            forms.push(home.replace('\\', "/"));
            forms.push(home.replace('/', "\\"));
        }
        for form in forms {
            text = replace_home(&text, &form);
        }
    }
    text
}

/// Replaces `home` (ASCII case-insensitive) where a path separator, a quote, a space or the end
/// follows it, so `/Users/me` never matches inside `/Users/meow`.
fn replace_home(text: &str, home: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let needle = home.to_ascii_lowercase();
    let mut out = String::new();
    let mut last = 0;
    let mut from = 0;
    while let Some(found) = lower[from..].find(&needle) {
        let at = from + found;
        let end = at + needle.len();
        let boundary = text[end..].chars().next().is_none_or(|c| matches!(c, '/' | '\\' | '\'' | '"' | ',' | ')') || c.is_whitespace());
        if boundary {
            out.push_str(&text[last..at]);
            out.push('~');
            last = end;
        }
        from = end;
    }
    out.push_str(&text[last..]);
    out
}

const SECRET_NAMES: [&str; 8] = ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "PASS", "AUTH", "CREDENTIAL"];
const TOKEN_PREFIXES: [&str; 12] = ["sk-", "sk_live", "sk_test", "ghp_", "gho_", "ghs_", "ghu_", "github_pat_", "xoxb-", "xoxp-", "glpat-", "AKIA"];

fn secret_name(name: &str) -> bool {
    let upper = name.trim_start_matches('-').to_ascii_uppercase();
    SECRET_NAMES.iter().any(|s| upper.contains(s))
}

/// What the word after this one is, for the masker.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Plain,
    /// A secret: masked whole (after `Bearer`, `--token`, `Authorization:`).
    Secret,
    /// `user:pass` after `-u` or `--user`: the part after the colon is masked.
    UserPass,
}

fn mask_secrets(text: &str) -> String {
    let text = mask_fields(text);
    let mysql = text.split(|c: char| c.is_whitespace() || ";|&()".contains(c)).any(|w| matches!(program_name(w).as_str(), "mysql" | "mariadb" | "mysqldump" | "mysqladmin" | "mysqlimport" | "mysqlshow" | "mariadb-dump"));
    let mut out = String::with_capacity(text.len());
    let mut next = Next::Plain;
    let mut word = String::new();
    let mut flush = |word: &mut String, out: &mut String| {
        if !word.is_empty() {
            out.push_str(&mask_word(word, &mut next, mysql));
            word.clear();
        }
    };
    for c in text.chars() {
        if c.is_whitespace() {
            flush(&mut word, &mut out);
            out.push(c);
        } else {
            word.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// A field name that says its value is a secret: [`SECRET_NAMES`], or a cookie.
fn field_name(name: &str) -> bool {
    secret_name(name) || name.to_ascii_uppercase().contains("COOKIE")
}

/// Masks the value of every field or assignment named for a secret, wherever it sits: `NAME=…`,
/// `--password=…`, a JSON or dict field (`"token": "…"`, escaped `\"token\":\"…\"` too), a form
/// field (`password=…&`), and a header in a quoted argument (`'Cookie: a=1; b=2'`, whose whole
/// value up to the closing quote is masked).
fn mask_fields(text: &str) -> String {
    let b = text.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.');
    let quote = |c: u8| matches!(c, b'"' | b'\'');
    let blank = |c: u8| matches!(c, b' ' | b'\t');
    let find = |from: usize, q: u8| b[from.min(b.len())..].iter().position(|c| *c == q).map_or(b.len(), |p| from + p);
    let mut out = String::with_capacity(text.len());
    let (mut last, mut i) = (0, 0);
    while i < b.len() {
        if !ident(b[i]) || (i > 0 && ident(b[i - 1])) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && ident(b[i]) {
            i += 1;
        }
        if !field_name(text[start..i].trim_start_matches('-')) {
            continue;
        }
        let opener = start.checked_sub(1).map(|p| b[p]).filter(|c| quote(*c));
        let mut k = i;
        let closed = if b.get(k) == Some(&b'\\') && b.get(k + 1).is_some_and(|c| quote(*c)) {
            k += 2;
            true
        } else if b.get(k).is_some_and(|c| quote(*c)) {
            k += 1;
            true
        } else {
            false
        };
        while b.get(k).is_some_and(|c| blank(*c)) {
            k += 1;
        }
        let Some(&sep) = b.get(k).filter(|c| matches!(c, b':' | b'=')) else { continue };
        if b.get(k + 1) == Some(&b'=') || (sep == b':' && text[k + 1..].starts_with("//")) {
            continue;
        }
        k += 1;
        while b.get(k).is_some_and(|c| blank(*c)) {
            k += 1;
        }
        let (from, to) = if b.get(k) == Some(&b'\\') && b.get(k + 1).is_some_and(|c| quote(*c)) {
            let end = find(k + 2, b[k + 1]);
            (k + 2, if end < b.len() && b[end - 1] == b'\\' { end - 1 } else { end })
        } else if let Some(&q) = b.get(k).filter(|c| quote(**c)) {
            (k + 1, find(k + 1, q))
        } else if let Some(q) = opener.filter(|_| !closed) {
            (k, find(k, q))
        } else {
            // An auth scheme (`Bearer x`) masks the credential after it.
            let word_end = |from: usize| b[from..].iter().position(|c| c.is_ascii_whitespace() || b"&,;})'\"\\`".contains(c)).map_or(b.len(), |p| from + p);
            let first = word_end(k);
            let scheme = matches!(text[k..first].to_ascii_lowercase().as_str(), "bearer" | "basic" | "token" | "digest");
            let mut from = k;
            if scheme && b.get(first).is_some_and(|c| blank(*c)) {
                from = first;
                while b.get(from).is_some_and(|c| blank(*c)) {
                    from += 1;
                }
            }
            (from, word_end(from))
        };
        if to > from {
            out.push_str(&text[last..from]);
            out.push_str("***");
            last = to;
            i = to;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// One word, masked as needed; sets `next` when the word announces a secret. `mysql`: the line
/// runs a MySQL client, whose `-pSECRET` holds the password.
fn mask_word(word: &str, next: &mut Next, mysql: bool) -> String {
    let lead = word.len() - word.trim_start_matches(['\'', '"', '(', '`']).len();
    let trail = word.len() - word.trim_end_matches(['\'', '"', ')', ';', ',', '`']).len();
    let core = &word[lead..word.len().saturating_sub(trail).max(lead)];
    let wrap = |inner: &str| format!("{}{inner}{}", &word[..lead], &word[word.len() - trail..]);
    // A value [`mask_fields`] already masked keeps its quotes.
    let masked = |value: &str| value.trim_matches(['\'', '"', '\\']) == "***";
    let user_pass = |prefix: &str, value: &str| value.split_once(':').filter(|(_, pass)| !pass.is_empty() && !pass.starts_with("//")).map(|(user, _)| wrap(&format!("{prefix}{user}:***")));
    match std::mem::replace(next, Next::Plain) {
        Next::Secret => {
            if matches!(core.to_ascii_lowercase().as_str(), "bearer" | "basic" | "token") {
                *next = Next::Secret;
                return word.to_owned();
            }
            return wrap("***");
        }
        Next::UserPass => return user_pass("", core).unwrap_or_else(|| word.to_owned()),
        Next::Plain => {}
    }
    if matches!(core, "-u" | "--user" | "-U") {
        *next = Next::UserPass;
        return word.to_owned();
    }
    if let Some(value) = core.strip_prefix("--user=") {
        return user_pass("--user=", value).unwrap_or_else(|| word.to_owned());
    }
    if let Some(value) = core.strip_prefix("-u").filter(|v| !v.starts_with('-'))
        && let Some(masked) = user_pass("-u", value)
    {
        return masked;
    }
    if mysql && core.len() > 2 && core.starts_with("-p") {
        return wrap("-p***");
    }
    if matches!(core.to_ascii_lowercase().as_str(), "bearer" | "basic") {
        *next = Next::Secret;
        return word.to_owned();
    }
    if let Some(name) = core.strip_suffix(':')
        && field_name(name)
    {
        *next = Next::Secret;
        return word.to_owned();
    }
    // A header with no space after its colon: `x-api-key:…`, `Authorization:Bearer …`.
    if let Some((name, value)) = core.split_once(':')
        && !value.is_empty()
        && !value.starts_with("//")
        && !masked(value)
        && field_name(name)
    {
        if matches!(value.to_ascii_lowercase().as_str(), "bearer" | "basic" | "token") {
            *next = Next::Secret;
            return word.to_owned();
        }
        return wrap(&format!("{name}:***"));
    }
    if core.starts_with("--") && !core.contains('=') && secret_name(core) {
        *next = Next::Secret;
        return word.to_owned();
    }
    if let Some((name, value)) = core.split_once('=')
        && !value.is_empty()
        && !masked(value)
        && (secret_name(name) || TOKEN_PREFIXES.iter().any(|p| value.trim_start_matches(['\'', '"']).starts_with(p)))
    {
        return wrap(&format!("{name}=***"));
    }
    // `scheme://user:pass@host`: the user info, up to the last `@` before the path.
    if let Some(scheme) = core.find("://") {
        let rest = &core[scheme + 3..];
        let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
        if let Some(at) = authority.rfind('@') {
            return wrap(&format!("{}***{}", &core[..scheme + 3], &rest[at..]));
        }
    }
    if core.len() >= 12 && TOKEN_PREFIXES.iter().any(|p| core.starts_with(p)) {
        return wrap("***");
    }
    word.to_owned()
}
