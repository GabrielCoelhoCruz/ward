//! What a shell command risks, so the rail marks its ask and [`crate::policy`] stops it: deleting
//! work, losing git history, pushing to a protected branch, dropping data, touching production,
//! reading secrets, sending data out, or writing outside the repo. And which commands are routine,
//! so one-click Allow may send them on the first press.
//!
//! A command is split into words as a shell would, so quoted text (an `echo`, a `grep` pattern, a
//! commit message) stays an argument and is never read as a command. What the shell runs on its
//! own is read too: `$(…)`, backticks, `<(…)`, `sh -c` and `eval` strings, heredocs, a pipe into a
//! shell, an SQL client or an interpreter, `find -exec`, `xargs`, `npx`, and commands sent over
//! `ssh` or `docker exec`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use serde::{Deserialize, Serialize};

/// How much a command risks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RiskLevel {
    Safe,
    /// Worth a look: it reaches the network, reads outside the repo, or deletes one file.
    Caution,
    /// Loses work or data, leaks a secret, or escapes the repo. Never allowed unseen.
    RedZone,
}

/// What a finding risks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RiskCategory {
    DestructiveFs,
    DestructiveGit,
    ProtectedBranchPush,
    ScriptDestructive,
    DatabaseDestructive,
    InfraProd,
    SecretAccess,
    NetworkExfil,
    ScopeEscape,
    /// Nothing known is wrong with it, and nothing known makes it safe: an unknown program or tool.
    Unclassified,
}

impl RiskCategory {
    /// The category in words: `destructive git`, `secret access`.
    pub fn label(self) -> &'static str {
        match self {
            RiskCategory::DestructiveFs => "destructive fs",
            RiskCategory::DestructiveGit => "destructive git",
            RiskCategory::ProtectedBranchPush => "protected branch push",
            RiskCategory::ScriptDestructive => "destructive script",
            RiskCategory::DatabaseDestructive => "destructive database",
            RiskCategory::InfraProd => "infra/prod",
            RiskCategory::SecretAccess => "secret access",
            RiskCategory::NetworkExfil => "network exfil",
            RiskCategory::ScopeEscape => "scope escape",
            RiskCategory::Unclassified => "unclassified",
        }
    }
}

/// One risk in a command. `kind` names it without its arguments (`rm -r`), so a report can count
/// kinds and never print a path; `detail` says what it does, in words a person reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RiskFinding {
    pub level: RiskLevel,
    pub category: RiskCategory,
    pub kind: &'static str,
    pub detail: String,
}

/// Every risk in `command`, once each, in the order the shell meets them. `cwd` is where it runs;
/// writes outside `repo_root` (or `cwd` when there is no repo) are [`RiskCategory::ScopeEscape`].
/// A push to one of `protected_branches` is [`RiskCategory::ProtectedBranchPush`].
pub fn analyze_shell(command: &str, cwd: Option<&str>, repo_root: Option<&str>, protected_branches: &[String]) -> Vec<RiskFinding> {
    let mut out: Vec<RiskFinding> = Vec::new();
    for p in assess(command, cwd, repo_root, protected_branches, &[]) {
        for f in p.commands.into_iter().flat_map(|c| c.findings).chain(p.findings) {
            push(&mut out, f.level, f.category, f.kind, f.detail);
        }
    }
    out
}

/// True when `command` has a [`RiskLevel::RedZone`] risk that needs no context: `rm -r`, any
/// `sudo rm`, `rm` of a glob or several files, `find -delete`, `git reset --hard`, `git push
/// --force`, `DROP TABLE`, `terraform destroy`, `cat .env`, `curl … | sh`, a write to `~/.zshrc`.
/// A push to `main` needs the branch list, so only [`analyze_shell`] sees it.
pub fn destructive(command: &str) -> bool {
    !kinds(command).is_empty()
}

/// The kinds of [`destructive`] risk in `command`, once each in the order they appear, named
/// without their arguments (`rm -r`, `git push --force`), so a report can count them and never
/// print a path.
pub fn kinds(command: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    for f in analyze_shell(command, None, None, &[]) {
        if f.level == RiskLevel::RedZone && !out.contains(&f.kind) {
            out.push(f.kind);
        }
    }
    out
}

// ---- Routine commands ------------------------------------------------------------------------

/// A command "Allow routine commands in one click" sends on the first press: a program, the
/// words that must follow it, a flag it must carry, and whether more words may follow (`exact`:
/// flags only, so `git branch` lists and `git branch x` takes two presses). Each only reads, or
/// builds and tests.
struct Routine {
    program: &'static str,
    words: &'static [&'static str],
    needs: Option<&'static str>,
    exact: bool,
}

const fn r(program: &'static str, words: &'static [&'static str]) -> Routine {
    Routine { program, words, needs: None, exact: false }
}

const fn only(program: &'static str, words: &'static [&'static str]) -> Routine {
    Routine { program, words, needs: None, exact: true }
}

/// The routine commands, in one table.
const ROUTINE: &[Routine] = &[
    r("ls", &[]),
    r("pwd", &[]),
    r("cat", &[]),
    r("head", &[]),
    r("tail", &[]),
    r("wc", &[]),
    r("rg", &[]),
    r("fd", &[]),
    r("find", &[]),
    r("grep", &[]),
    r("tree", &[]),
    r("which", &[]),
    r("echo", &[]),
    r("git", &["status"]),
    r("git", &["diff"]),
    r("git", &["log"]),
    r("git", &["show"]),
    only("git", &["branch"]),
    r("git", &["rev-parse"]),
    only("git", &["remote"]),
    r("git", &["stash", "list"]),
    r("cargo", &["test"]),
    r("cargo", &["check"]),
    r("cargo", &["build"]),
    r("cargo", &["clippy"]),
    Routine { program: "cargo", words: &["fmt"], needs: Some("--check"), exact: false },
    r("npm", &["test"]),
    r("npm", &["run", "test"]),
    r("npm", &["run", "lint"]),
    r("npm", &["run", "typecheck"]),
    r("npm", &["run", "check"]),
    r("pnpm", &["test"]),
    r("pnpm", &["run", "test"]),
    r("pnpm", &["lint"]),
    r("pnpm", &["run", "lint"]),
    r("pnpm", &["typecheck"]),
    r("pnpm", &["run", "typecheck"]),
    r("pnpm", &["check"]),
    r("pnpm", &["run", "check"]),
    r("yarn", &["test"]),
    r("yarn", &["run", "test"]),
    r("yarn", &["lint"]),
    r("yarn", &["run", "lint"]),
    r("yarn", &["typecheck"]),
    r("yarn", &["run", "typecheck"]),
    r("yarn", &["check"]),
    r("yarn", &["run", "check"]),
    r("bun", &["test"]),
    r("bun", &["run", "test"]),
    r("bun", &["run", "lint"]),
    r("bun", &["run", "typecheck"]),
    r("bun", &["run", "check"]),
    r("go", &["test"]),
    r("go", &["vet"]),
    r("go", &["build"]),
    r("pytest", &[]),
    r("mypy", &[]),
    r("ruff", &["check"]),
    Routine { program: "tsc", words: &[], needs: Some("--noEmit"), exact: false },
    only("make", &["test"]),
    only("make", &["check"]),
    only("just", &["test"]),
    only("just", &["check"]),
];

/// The only flags each routine program may carry, with or without `=value`. Any other flag takes
/// two presses: some write files (`cargo clippy --fix`, `tree -o`), some run another program
/// (`go test -exec`, `go vet -vettool`, `cargo --config`, `pytest -p`, `rg --pre`, `fd -x`,
/// `find -exec`), some delete (`find -delete`). `-5` style counts pass. For cargo, the words after
/// `--` follow [`cargo_passes`].
const FLAGS: &[(&str, &[&str])] = &[
    ("ls", &["-l", "-a", "-la", "-al", "-lh", "-lah", "-h", "-1", "-R", "-t", "-r", "-S", "-A", "-F", "-d"]),
    ("pwd", &[]),
    ("cat", &["-n"]),
    ("head", &["-n"]),
    ("tail", &["-n"]),
    ("wc", &["-l", "-w", "-c"]),
    (
        "rg",
        &[
            "-n", "-i", "-S", "-s", "-w", "-l", "-c", "-v", "-F", "-e", "-g", "-t", "-T", "-A", "-B", "-C", "-o", "-U", "-N", "-H", "-m", "-L", "-u", "-uu",
            "--hidden", "--no-ignore", "--glob", "--type", "--type-not", "--files", "--json", "--multiline", "--no-heading", "--heading", "--max-count",
            "--context", "--before-context", "--after-context", "--sort", "--count", "--line-number", "--ignore-case", "--smart-case", "--fixed-strings",
            "--word-regexp", "--files-with-matches", "--color", "--follow", "--max-depth", "--column", "--vimgrep", "--stats", "--only-matching",
        ],
    ),
    (
        "fd",
        &[
            "-e", "-t", "-H", "-I", "-g", "-d", "-a", "-l", "-p", "-E", "-s", "-i", "-F", "-L", "-0", "-1", "--type", "--extension", "--hidden",
            "--no-ignore", "--glob", "--max-depth", "--exclude", "--absolute-path", "--full-path", "--follow", "--color", "--max-results", "--size",
            "--changed-within", "--changed-before",
        ],
    ),
    (
        "find",
        &[
            "-name", "-iname", "-type", "-path", "-ipath", "-maxdepth", "-mindepth", "-print", "-print0", "-newer", "-mtime", "-mmin", "-size", "-not",
            "-o", "-a", "-and", "-or", "-empty", "-regex", "-iregex", "-perm", "-user", "-group", "-L", "-H", "-P", "-follow", "-prune", "-depth", "-ls",
            "-wholename", "-iwholename", "-links", "-readable", "-writable", "-executable", "-true", "-false", "-atime", "-ctime", "-amin", "-cmin",
        ],
    ),
    (
        "grep",
        &[
            "-r", "-R", "-n", "-i", "-l", "-L", "-c", "-v", "-w", "-x", "-E", "-F", "-P", "-e", "-o", "-h", "-H", "-s", "-q", "-A", "-B", "-C", "-m",
            "-z", "-a", "-I", "--include", "--exclude", "--exclude-dir", "--color", "--recursive", "--line-number", "--ignore-case",
            "--files-with-matches", "--count", "--invert-match", "--word-regexp", "--extended-regexp", "--fixed-strings", "--only-matching",
            "--max-count", "--null", "--no-messages", "--binary-files",
        ],
    ),
    ("tree", &["-L", "-a", "-d", "-f", "-I", "-P", "-C", "-h", "-s", "-D", "-F", "-i", "-J", "--gitignore", "--dirsfirst", "--noreport", "--charset"]),
    ("which", &["-a", "-s"]),
    ("echo", &["-n", "-e", "-E"]),
    (
        "git",
        &[
            "--stat", "--oneline", "--name-only", "--name-status", "-p", "--patch", "--short", "-s", "-b", "--porcelain", "--cached", "--staged", "--graph",
            "--decorate", "--all", "-n", "-a", "-r", "-v", "-vv", "-l", "--list", "--show-current", "--show-toplevel", "--abbrev-ref", "--git-dir",
            "--verify", "--is-inside-work-tree", "--merged", "--no-merged", "--format", "--pretty", "--max-count", "--since", "--until", "--author",
            "--reverse",
        ],
    ),
    ("cargo", &["-p", "--package", "--workspace", "--all", "--all-targets", "--all-features", "--no-default-features", "-F", "--features", "--lib", "--bins", "--tests", "--release", "-q", "--quiet", "-v", "--verbose", "--check", "--no-fail-fast", "--locked", "--frozen", "--offline"]),
    ("npm", &[]),
    ("pnpm", &[]),
    ("yarn", &[]),
    ("bun", &[]),
    ("go", &["-v", "-race", "-count", "-run", "-short", "-cover"]),
    ("pytest", &["-q", "-x", "-v", "-k", "-s", "--maxfail"]),
    ("mypy", &["--strict", "--pretty", "--no-error-summary", "--ignore-missing-imports", "--show-error-codes", "--no-incremental", "--check-untyped-defs", "--python-version", "--no-color-output", "-p", "--package", "-m", "--module"]),
    ("ruff", &["--select", "--ignore", "--extend-select", "-q", "--quiet", "--statistics", "--output-format", "--show-fixes", "--diff", "--no-cache", "--exit-zero", "--line-length", "--target-version", "-n"]),
    ("tsc", &["--noEmit", "-p", "--project", "--pretty", "--strict", "--skipLibCheck", "--listFiles", "--extendedDiagnostics", "--noErrorTruncation"]),
    ("make", &[]),
    ("just", &[]),
];

/// Programs whose single-letter flags combine (`grep -rn`, `rg -iw`): a cluster passes when each
/// of its letters is an allowed flag on its own.
const CLUSTERS: &[&str] = &["ls", "grep", "rg", "fd", "tree"];

/// The words after cargo's `--` that a routine command may pass on: anything to the test
/// harness, only `--check` to rustfmt, only lint levels (`-D warnings`) to clippy, none elsewhere.
fn cargo_passes(sub: Option<&str>, passed: &[String]) -> bool {
    match sub {
        Some("test") => true,
        Some("fmt") => passed.iter().all(|a| a == "--check"),
        Some("clippy") => passed.iter().all(|a| matches!(a.as_str(), "-D" | "-W" | "-A") || !a.starts_with('-')),
        _ => passed.is_empty(),
    }
}

/// `arg` is a flag `program` may carry on a routine command.
fn allowed_flag(program: &str, arg: &str) -> bool {
    let name = arg.split_once('=').map_or(arg, |(n, _)| n);
    let count = arg.len() > 1 && arg[1..].bytes().all(|b| b.is_ascii_digit());
    let flags = FLAGS.iter().find(|(p, _)| *p == program).map_or(&[][..], |(_, f)| *f);
    let cluster = CLUSTERS.contains(&program) && !name.starts_with("--") && name.len() > 2 && name[1..].chars().all(|c| flags.contains(&format!("-{c}").as_str()));
    count || cluster || flags.contains(&name)
}

/// True when every command in `command` is on [`ROUTINE`], with no redirection (`>`, `<`), no
/// expansion or substitution (`$`, backticks), no comment (`#`) or line continuation (`\`), no
/// `sudo`, `NAME=value` or path to the program, no flag outside [`FLAGS`], and nothing
/// [`destructive`] (`cat .env`). Anything else takes two presses.
pub fn routine(command: &str) -> bool {
    routine_within(command, &Budget::new(None))
}

/// [`routine`], its work counted in `budget`.
pub(crate) fn routine_within(command: &str, budget: &Budget) -> bool {
    let commands = commands(command);
    !commands.is_empty()
        && !command.contains(['>', '<', '$', '`', '#', '\\'])
        && commands.iter().all(|words| {
            let (program, args) = words.split_first().expect("commands are not empty");
            let (checked, passed) = match args.iter().position(|a| a == "--") {
                Some(i) if *program == "cargo" => (&args[..i], &args[i + 1..]),
                _ => (args, &args[..0]),
            };
            let writes = checked.iter().any(|a| a.starts_with('+') || (a.starts_with('-') && !allowed_flag(program, a)))
                || !cargo_passes(args.first().map(String::as_str), passed);
            let listed = |r: &Routine| {
                *program == r.program
                    && args.len() >= r.words.len()
                    && args.iter().zip(r.words).all(|(a, w)| a == w)
                    && r.needs.is_none_or(|n| args.iter().any(|a| a == n))
                    && (!r.exact || args[r.words.len()..].iter().all(|a| a.starts_with('-')))
            };
            !writes && ROUTINE.iter().any(listed)
        })
        && !assess_within(command, None, None, &[], &[], budget).iter().any(|p| p.commands.iter().flat_map(|c| &c.findings).chain(&p.findings).any(|f| f.level == RiskLevel::RedZone))
}

/// True when every command in `command` only reads: a reader on [`reader`]'s list with no flag
/// that writes or runs another program, no command substitution (`$(…)`, backticks, `<(…)`), and
/// no redirection that writes a file (`2>&1` and `> /dev/null` pass). The hooks take no
/// checkpoint before such a command.
pub fn read_only(command: &str) -> bool {
    let simples = lex(command);
    let quiet = |(op, target): &(String, Word)| !op.contains('>') || target.text == "/dev/null" || (op.ends_with('&') && target.text.bytes().all(|b| b.is_ascii_digit() || b == b'-'));
    !simples.is_empty() && simples.iter().all(|s| s.subs().next().is_none() && s.redirects.iter().all(quiet) && reader(&s.texts()))
}

/// `words` run a program that only reads: listing, printing, searching, and git's read-only
/// subcommands, with each program's writing flags ruled out. A git option before the subcommand
/// (`-C`, `-c core.pager=…`) is not read.
fn reader(words: &[String]) -> bool {
    let Some((program, args)) = words.split_first() else { return false };
    let flag = |names: &[&str]| args.iter().any(|a| names.iter().any(|n| a == n || a.strip_prefix(n).is_some_and(|rest| rest.starts_with('='))));
    let positional = || args.iter().skip(1).any(|a| !a.starts_with('-'));
    match program.as_str() {
        "ls" | "pwd" | "cat" | "head" | "tail" | "wc" | "grep" | "egrep" | "fgrep" | "which" | "stat" | "echo" | "printf" | "cd" | "true" => true,
        "rg" | "fd" | "fdfind" => !launches(program, args),
        "tree" => !args.iter().any(|a| short(a, 'o')) && !flag(&["--output"]),
        "file" => !args.iter().any(|a| short(a, 'C')) && !flag(&["--compile"]),
        "find" => !args.iter().any(|a| a == "-delete" || a.starts_with("-exec") || a.starts_with("-ok") || a.starts_with("-fprint") || a == "-fls"),
        "git" => match args.first().map(String::as_str) {
            Some("status" | "rev-parse" | "ls-files" | "blame") => true,
            Some("diff" | "log" | "show") => !args.iter().any(|a| option(a, &["--output"], false).is_some()),
            Some("stash") => args.get(1).is_some_and(|a| a == "list"),
            Some("branch") => !positional() && !flag(&["-d", "-D", "-m", "-M", "-c", "-C", "-f", "--delete", "--move", "--copy", "--force", "-u", "--set-upstream-to", "--unset-upstream", "--edit-description"]),
            _ => false,
        },
        _ => false,
    }
}

/// The simple commands in `line`, each as its words with quotes removed.
fn commands(line: &str) -> Vec<Vec<String>> {
    lex(line).iter().map(Simple::texts).filter(|w| !w.is_empty()).collect()
}

// ---- Lexing ----------------------------------------------------------------------------------

/// One word as the shell sees it: its text with quotes removed, the commands substituted into it
/// (`$(…)`, backticks, `<(…)`), whether an unquoted `*`, `?` or `[` makes it a glob, the variables
/// the shell expands in it (`$X`, `"${X}"`; never one in single quotes), and whether any of it was
/// quoted or escaped.
#[derive(Clone, Debug, Default)]
struct Word {
    text: String,
    subs: Vec<String>,
    glob: bool,
    vars: Vec<String>,
    quoted: bool,
    /// What the shell does with the word: its literal characters, with each expansion, glob,
    /// tilde, brace and substitution marked by how it is quoted. Two words with the same shape
    /// expand the same way ([`same_command`]).
    shape: String,
}

impl Word {
    fn plain(text: &str) -> Self {
        Self { text: text.to_owned(), ..Self::default() }
    }

    /// A character the shell takes as it is.
    fn lit(&mut self, c: char) {
        self.text.push(c);
        if c <= '\u{8}' {
            self.shape.push('\u{0}');
        }
        self.shape.push(c);
    }

    /// Text the shell expands, marked in the shape by `marker`.
    fn special(&mut self, marker: char, text: &str) {
        self.text.push_str(text);
        self.shape.push(marker);
        self.shape.push_str(text);
    }
}

/// Shape markers: an unquoted `$`, a `$` in double quotes, an unquoted glob character, an unquoted
/// `~`, `{` or `}`, an unquoted substitution, a substitution in double quotes, a `$"…"` locale
/// string (which bash may translate).
const BARE_VAR: char = '\u{1}';
const QUOTED_VAR: char = '\u{2}';
const GLOB: char = '\u{3}';
const TILDE_BRACE: char = '\u{4}';
const BARE_SUB: char = '\u{5}';
const QUOTED_SUB: char = '\u{6}';
const LOCALE: char = '\u{7}';

/// One simple command: its words, its redirections (`2>&1`, `> out`, `<<EOF`), what a heredoc or
/// `<<<` feeds it, and whether a `|` feeds it the previous command's output.
#[derive(Clone, Debug, Default)]
struct Simple {
    words: Vec<Word>,
    redirects: Vec<(String, Word)>,
    stdin: Option<String>,
    /// The variables a heredoc with an unquoted delimiter expands, and the commands it runs.
    stdin_vars: Vec<String>,
    stdin_subs: Vec<String>,
    piped: bool,
    /// The operators and block keywords before it (`&&`, `;`, `(`, `then`).
    sep: String,
}

impl Simple {
    fn is_empty(&self) -> bool {
        self.words.is_empty() && self.redirects.is_empty()
    }

    fn texts(&self) -> Vec<String> {
        self.words.iter().map(|w| w.text.clone()).collect()
    }

    /// The command written back as one line, quoted so it splits into the same words.
    fn text(&self) -> String {
        let words = self.words.iter().map(|w| if w.glob { w.text.clone() } else { quote(&w.text) });
        let redirects = self.redirects.iter().map(|(op, t)| format!("{op}{}", quote(&t.text)));
        words.chain(redirects).collect::<Vec<_>>().join(" ")
    }

    fn subs(&self) -> impl Iterator<Item = &String> {
        self.words.iter().chain(self.redirects.iter().map(|(_, t)| t)).flat_map(|w| &w.subs).chain(&self.stdin_subs)
    }
}

/// `word` as a shell word: bare when it has only plain characters, else in single quotes.
pub(crate) fn quote(word: &str) -> String {
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,~^".contains(c)) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// `line` written back as [`Simple::text`]s: ` | ` inside a pipeline, ` ; ` between pipelines.
/// Two lines that split into the same words read the same.
pub fn canonical(line: &str) -> String {
    let simples = lex(line);
    let mut out = String::new();
    for (i, s) in simples.iter().enumerate() {
        if i > 0 {
            out.push_str(if s.piped { " | " } else { " ; " });
        }
        out.push_str(&s.text());
    }
    out
}

struct Lexer {
    c: Vec<char>,
    i: usize,
    /// A quote, substitution or heredoc ran to the end unclosed.
    broken: bool,
}

/// Splits `line` into simple commands as a shell would. `;`, `&`, `&&`, `||`, `|`, parentheses and
/// newlines outside quotes end a command; `#` at the start of a word runs to the end of the line;
/// a backslash before a newline joins the lines; a heredoc's body is read after its line ends. An
/// unclosed quote or substitution runs to the end.
fn lex(line: &str) -> Vec<Simple> {
    lex_full(line).simples
}

/// A line split as [`lex`] splits it, with the operators after its last command and whether
/// anything in it ran to the end unclosed.
struct Lexed {
    simples: Vec<Simple>,
    tail: String,
    broken: bool,
}

fn lex_full(line: &str) -> Lexed {
    let mut lx = Lexer { c: line.chars().collect(), i: 0, broken: false };
    let mut out = vec![Simple::default()];
    let mut heredocs: Vec<Heredoc> = Vec::new();
    while let Some(c) = lx.peek() {
        match c {
            ' ' | '\t' | '\r' => lx.i += 1,
            '\\' if lx.at(1) == Some('\n') => lx.i += 2,
            '\n' => {
                lx.i += 1;
                for h in std::mem::take(&mut heredocs) {
                    let body = lx.heredoc(&h.delim, h.tabs);
                    if h.expands {
                        let read = heredoc_word(&body);
                        out[h.at].stdin_vars.extend(read.vars);
                        out[h.at].stdin_subs.extend(read.subs);
                    }
                    out[h.at].stdin = Some(body);
                }
                cut(&mut out, false, ";");
            }
            '#' => {
                while lx.peek().is_some_and(|c| c != '\n') {
                    lx.i += 1;
                }
            }
            ';' | '(' | ')' => {
                lx.i += 1;
                cut(&mut out, false, &c.to_string());
            }
            '&' if lx.at(1) == Some('>') => lx.redirect(&mut out, &mut heredocs),
            '&' => {
                let both = lx.at(1) == Some('&');
                lx.i += if both { 2 } else { 1 };
                cut(&mut out, false, if both { "&&" } else { "&" });
            }
            '|' => match lx.at(1) {
                Some('|') => {
                    lx.i += 2;
                    cut(&mut out, false, "||");
                }
                Some('&') => {
                    lx.i += 2;
                    cut(&mut out, true, "|&");
                }
                _ => {
                    lx.i += 1;
                    cut(&mut out, true, "|");
                }
            },
            '<' | '>' if lx.at(1) != Some('(') => lx.redirect(&mut out, &mut heredocs),
            c if c.is_ascii_digit() && lx.fd_redirect() => lx.redirect(&mut out, &mut heredocs),
            _ => {
                let w = lx.word();
                let words = &mut out.last_mut().expect("never empty").words;
                // `function f { …; }`, `function f for …`: the body starts here.
                let body = matches!(w.text.as_str(), "{" | "if" | "while" | "until" | "for" | "select" | "case");
                if body && matches!(&words[..], [before @ .., function, _] if function.text == "function" && before.iter().all(|w| KEYWORDS.contains(&w.text.as_str()))) {
                    out.push(Simple { words: vec![w], ..Simple::default() });
                } else {
                    words.push(w);
                }
            }
        }
    }
    if !heredocs.is_empty() {
        lx.broken = true;
    }
    let mut simples = Vec::with_capacity(out.len());
    let (mut carry, mut piped) = (String::new(), false);
    for mut s in out {
        let keywords = s.words.iter().take_while(|w| KEYWORDS.contains(&w.text.as_str())).count();
        for k in s.words.drain(..keywords) {
            s.sep.push(' ');
            s.sep.push_str(&k.shape);
        }
        carry.push_str(&s.sep);
        // The pipe into a `{` on a line of its own feeds what follows it.
        piped |= s.piped;
        if !s.is_empty() {
            s.sep = std::mem::take(&mut carry);
            s.piped = std::mem::take(&mut piped);
            simples.push(s);
        }
    }
    Lexed { simples, tail: carry, broken: lx.broken }
}

/// True when shell lines `a` and `b` run the same commands with the same words, expanded the same
/// way: the same operators between them, each word with the same literal text and the same
/// variables, globs, tildes, braces and substitutions quoted the same way (`'$OUT'`, `$OUT` and
/// `"$OUT"` all differ), the same redirections, and the same heredocs. Spacing, quotes around
/// plain text (`'dist'` is `dist`) and comments do not count. A line with an unclosed quote,
/// substitution or heredoc is never the same as another. Nothing is expanded to compare them.
pub fn same_command(a: &str, b: &str) -> bool {
    let (a, b) = (lex_full(a), lex_full(b));
    let same_word = |x: &Word, y: &Word| x.shape == y.shape;
    let same_redirect = |(xo, xt): &(String, Word), (yo, yt): &(String, Word)| xo == yo && same_word(xt, yt) && (!xo.ends_with("<<") && !xo.ends_with("<<-") || xt.quoted == yt.quoted);
    !a.broken
        && !b.broken
        && a.tail == b.tail
        && a.simples.len() == b.simples.len()
        && a.simples.iter().zip(&b.simples).all(|(x, y)| {
            x.sep == y.sep
                && x.piped == y.piped
                && x.stdin == y.stdin
                && x.words.len() == y.words.len()
                && x.words.iter().zip(&y.words).all(|(p, q)| same_word(p, q))
                && x.redirects.len() == y.redirects.len()
                && x.redirects.iter().zip(&y.redirects).all(|(p, q)| same_redirect(p, q))
        })
}

/// A heredoc waiting for its line to end: the command it feeds, its delimiter, whether `<<-`
/// strips tabs, and whether the shell expands its body (an unquoted delimiter).
struct Heredoc {
    at: usize,
    delim: String,
    tabs: bool,
    expands: bool,
}

/// The variable a `$` at `c[at]` expands: `$NAME`, `${NAME}`, `${#NAME}`, `${NAME:-x}`, `$1`, `$@`,
/// `$*`. None for `$$`, `$?`, `$#` and `$!`: a number, which never moves a path.
fn var_at(c: &[char], at: usize) -> Option<String> {
    let mut j = at + 1;
    let braced = c.get(j) == Some(&'{');
    if let Some(ch) = c.get(j + usize::from(braced)).filter(|ch| ch.is_ascii_digit() || matches!(ch, '@' | '*')) {
        return Some(ch.to_string());
    }
    if braced {
        j += 1;
        if matches!(c.get(j), Some('#' | '!')) {
            j += 1;
        }
    } else if !c.get(j).is_some_and(|ch| ch.is_ascii_alphabetic() || *ch == '_') {
        return None;
    }
    let name: String = c[j.min(c.len())..].iter().take_while(|ch| ch.is_ascii_alphanumeric() || **ch == '_').collect();
    (!name.is_empty()).then_some(name)
}

/// An expanding heredoc's body as the shell reads it: like a double-quoted string, where a `"` is a
/// letter.
fn heredoc_word(body: &str) -> Word {
    let mut w = Word::default();
    Lexer { c: body.chars().collect(), i: 0, broken: false }.expand(&mut w, None);
    w
}

/// The variables `text` names (`$X`, `${X}`, not `\$X`).
fn var_names(text: &str) -> Vec<String> {
    let c: Vec<char> = text.chars().collect();
    (0..c.len()).filter(|&i| c[i] == '$' && (i == 0 || c[i - 1] != '\\')).filter_map(|i| var_at(&c, i)).collect()
}

/// Shell words that open or close a block (`{ …; }`, `if …; then …; fi`) and run nothing.
const KEYWORDS: &[&str] = &["{", "}", "!", "then", "else", "elif", "do", "if", "while", "until", "fi", "done", "esac"];

/// Ends the current command at the operator `op`; the next one reads the pipe when `piped`.
fn cut(out: &mut Vec<Simple>, piped: bool, op: &str) {
    let n = out.len();
    match out.last_mut() {
        Some(last) if !last.is_empty() => out.push(Simple { piped, sep: op.to_owned(), ..Simple::default() }),
        Some(last) => {
            // `a |` goes on past a newline, a comment and a `(`.
            last.piped = (piped || last.piped) && n > 1;
            last.sep.push_str(op);
        }
        None => out.push(Simple { sep: op.to_owned(), ..Simple::default() }),
    }
}

impl Lexer {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn at(&self, n: usize) -> Option<char> {
        self.c.get(self.i + n).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        self.i += 1;
        c
    }

    fn slice(&self, from: usize, to: usize) -> String {
        self.c[from.min(self.c.len())..to.min(self.c.len())].iter().collect()
    }

    /// Digits followed by `<` or `>`: a redirection of that file descriptor (`2>&1`).
    fn fd_redirect(&self) -> bool {
        let mut j = self.i;
        while self.c.get(j).is_some_and(char::is_ascii_digit) {
            j += 1;
        }
        matches!(self.c.get(j), Some('<' | '>')) && self.c.get(j + 1) != Some(&'(')
    }

    fn word(&mut self) -> Word {
        let mut w = Word::default();
        while let Some(c) = self.peek() {
            match c {
                ' ' | '\t' | '\r' | '\n' | ';' | '&' | '|' | '(' | ')' => break,
                '<' | '>' if self.at(1) == Some('(') && w.text.is_empty() => {
                    self.i += 2;
                    let body = self.balanced();
                    w.special(BARE_SUB, &format!("{c}({body})"));
                    w.subs.push(body);
                }
                '<' | '>' => break,
                '\'' => {
                    self.i += 1;
                    w.quoted = true;
                    loop {
                        match self.bump() {
                            Some('\'') => break,
                            Some(c) => w.lit(c),
                            None => {
                                self.broken = true;
                                break;
                            }
                        }
                    }
                }
                '"' => {
                    self.i += 1;
                    w.quoted = true;
                    self.dquote(&mut w);
                }
                '\\' => {
                    self.i += 1;
                    w.quoted = true;
                    match self.bump() {
                        Some('\n') | None => {}
                        Some(c) => w.lit(c),
                    }
                }
                '$' if self.at(1) == Some('(') => {
                    self.i += 2;
                    let body = self.balanced();
                    w.special(BARE_SUB, &format!("$({body})"));
                    w.subs.push(body);
                }
                '$' if self.at(1) == Some('\'') => {
                    self.i += 2;
                    w.quoted = true;
                    self.ansi_c(&mut w);
                }
                // `$"…"`, bash's locale string, reads as `"…"`; its shape says it may be translated.
                '$' if self.at(1) == Some('"') => {
                    self.i += 2;
                    w.quoted = true;
                    w.shape.push(LOCALE);
                    self.dquote(&mut w);
                    w.shape.push(LOCALE);
                }
                '$' => {
                    w.vars.extend(var_at(&self.c, self.i));
                    w.special(BARE_VAR, "$");
                    self.i += 1;
                }
                '`' => {
                    self.i += 1;
                    let body = self.backtick();
                    w.special(BARE_SUB, &format!("`{body}`"));
                    w.subs.push(body);
                }
                '*' | '?' | '[' => {
                    w.glob = true;
                    w.special(GLOB, &c.to_string());
                    self.i += 1;
                }
                '~' | '{' | '}' => {
                    w.special(TILDE_BRACE, &c.to_string());
                    self.i += 1;
                }
                c => {
                    w.lit(c);
                    self.i += 1;
                }
            }
        }
        w
    }

    /// The rest of a double-quoted string: `\` escapes `"`, `\`, `$` and backticks and joins
    /// lines; `$(…)` and backticks still run.
    fn dquote(&mut self, w: &mut Word) {
        self.expand(w, Some('"'));
    }

    /// Text the shell expands and does not split, up to `end`, or to the end of the input.
    fn expand(&mut self, w: &mut Word, end: Option<char>) {
        while let Some(c) = self.bump() {
            match c {
                c if Some(c) == end => return,
                '\\' => match self.peek() {
                    Some('\n') => self.i += 1,
                    Some(n @ ('"' | '\\' | '$' | '`')) => {
                        w.lit(n);
                        self.i += 1;
                    }
                    _ => w.lit('\\'),
                },
                '$' if self.peek() == Some('(') => {
                    self.i += 1;
                    let body = self.balanced();
                    w.special(QUOTED_SUB, &format!("$({body})"));
                    w.subs.push(body);
                }
                '$' => {
                    w.vars.extend(var_at(&self.c, self.i - 1));
                    w.special(QUOTED_VAR, "$");
                }
                '`' => {
                    let body = self.backtick();
                    w.special(QUOTED_SUB, &format!("`{body}`"));
                    w.subs.push(body);
                }
                c => w.lit(c),
            }
        }
        self.broken |= end.is_some();
    }

    /// The rest of a `$'…'` string, its backslash escapes applied as bash applies them, so
    /// `$'\x2eenv'` reads `.env`.
    fn ansi_c(&mut self, w: &mut Word) {
        while let Some(c) = self.bump() {
            let escaped = match c {
                '\'' => return,
                '\\' => self.bump(),
                c => {
                    w.lit(c);
                    continue;
                }
            };
            let code = |lx: &mut Self, radix: u32, max: usize, first: u32| {
                let mut n = first;
                for _ in 0..max {
                    match lx.peek().and_then(|d| d.to_digit(radix)) {
                        Some(d) => {
                            n = n * radix + d;
                            lx.i += 1;
                        }
                        None => break,
                    }
                }
                char::from_u32(n)
            };
            let out = match escaped {
                Some('n') => Some('\n'),
                Some('t') => Some('\t'),
                Some('r') => Some('\r'),
                Some('a') => Some('\u{7}'),
                Some('b') => Some('\u{8}'),
                Some('e' | 'E') => Some('\u{1b}'),
                Some('f') => Some('\u{c}'),
                Some('v') => Some('\u{b}'),
                Some('x') => code(self, 16, 2, 0),
                Some('u') => code(self, 16, 4, 0),
                Some('U') => code(self, 16, 8, 0),
                Some(d @ '0'..='7') => code(self, 8, 2, d.to_digit(8).unwrap_or_default()),
                other => other,
            };
            if let Some(ch) = out {
                w.lit(ch);
            }
        }
        self.broken = true;
    }

    /// The body of a `(…)` whose `(` was just read, up to its matching `)`.
    fn balanced(&mut self) -> String {
        let start = self.i;
        let (mut depth, mut quote) = (1, None::<char>);
        while let Some(c) = self.bump() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some('\''), _) => {}
                (_, '\\') => self.i += 1,
                (Some(_), _) => {}
                (None, '\'' | '"' | '`') => quote = Some(c),
                (None, '(') => depth += 1,
                (None, ')') => {
                    depth -= 1;
                    if depth == 0 {
                        return self.slice(start, self.i - 1);
                    }
                }
                _ => {}
            }
        }
        self.broken = true;
        self.slice(start, self.c.len())
    }

    /// The body of a backtick substitution whose opening backtick was just read.
    fn backtick(&mut self) -> String {
        let mut body = String::new();
        loop {
            let Some(c) = self.bump() else {
                self.broken = true;
                break;
            };
            match c {
                '`' => break,
                '\\' => {
                    if let Some(n) = self.bump() {
                        if !matches!(n, '`' | '\\' | '$') {
                            body.push('\\');
                        }
                        body.push(n);
                    }
                }
                c => body.push(c),
            }
        }
        body
    }

    /// A redirection at the cursor: its operator with any file descriptor, then its target.
    fn redirect(&mut self, out: &mut [Simple], heredocs: &mut Vec<Heredoc>) {
        let mut op = String::new();
        while let Some(c) = self.peek().filter(char::is_ascii_digit) {
            op.push(c);
            self.i += 1;
        }
        if self.peek() == Some('&') {
            op.push('&');
            self.i += 1;
        }
        let Some(first) = self.bump() else { return };
        op.push(first);
        if first == '>' {
            if let Some(c @ ('>' | '|' | '&')) = self.peek() {
                op.push(c);
                self.i += 1;
            }
        } else {
            match self.peek() {
                Some('<') => {
                    op.push('<');
                    self.i += 1;
                    if let Some(c @ ('<' | '-')) = self.peek() {
                        op.push(c);
                        self.i += 1;
                    }
                }
                Some(c @ ('>' | '&')) => {
                    op.push(c);
                    self.i += 1;
                }
                _ => {}
            }
        }
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.i += 1;
        }
        let target = match self.peek() {
            Some(c) if !matches!(c, '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>') => self.word(),
            _ => Word::default(),
        };
        let at = out.len() - 1;
        if op.ends_with("<<<") {
            out[at].stdin = Some(target.text.clone());
        } else if op.ends_with("<<") || op.ends_with("<<-") {
            heredocs.push(Heredoc { at, delim: target.text.clone(), tabs: op.ends_with('-'), expands: !target.quoted });
        }
        out[at].redirects.push((op, target));
    }

    /// The lines of a heredoc up to its delimiter, read from the cursor.
    fn heredoc(&mut self, delim: &str, tabs: bool) -> String {
        let mut body = String::new();
        while self.i < self.c.len() {
            let start = self.i;
            while self.peek().is_some_and(|c| c != '\n') {
                self.i += 1;
            }
            let line = self.slice(start, self.i);
            self.i += 1;
            if (if tabs { line.trim_start_matches('\t') } else { &line }) == delim {
                return body;
            }
            body.push_str(&line);
            body.push('\n');
        }
        self.broken = true;
        body
    }
}

// ---- Assessment ------------------------------------------------------------------------------

/// Commands joined by `|`, with what each risks and what the pipe itself risks (`curl … | sh`).
/// `moved`: an earlier `cd` changed the directory, so the command no longer runs where it says.
pub(crate) struct Pipeline {
    pub(crate) text: String,
    pub(crate) commands: Vec<Command>,
    pub(crate) findings: Vec<RiskFinding>,
    pub(crate) moved: bool,
}

/// One simple command: its words, where the program starts after wrappers (`sudo`, `timeout 5`,
/// `NAME=value`), its [`canonical`] text, and its risks.
pub(crate) struct Command {
    pub(crate) words: Vec<String>,
    pub(crate) start: usize,
    pub(crate) text: String,
    pub(crate) findings: Vec<RiskFinding>,
}

struct Ctx<'a> {
    /// The repo, or the working folder when there is none: writes outside it escape.
    root: Option<String>,
    /// `root` with its symlinks resolved ([`real`]), which write targets are checked against.
    real_root: Option<String>,
    home: Option<String>,
    protected: &'a [String],
    /// Path patterns outside `root` the user opened (`allow_paths`).
    allowed: &'a [String],
    /// The command runs on another machine (`ssh`, `docker exec`), so its paths are not ours.
    remote: bool,
    /// The line sets `CDPATH`, so a relative `cd` may land in another folder.
    cdpath: bool,
    later: &'a Later,
    budget: &'a Budget,
}

/// The functions and traps of a command line, those of the code nested in it too. They run in the
/// folder of their call, so the line is judged until no call comes from a folder not judged yet.
#[derive(Default)]
struct Later {
    /// By name, or by code after [`TRAP`].
    runs: std::cell::RefCell<BTreeMap<String, Run>>,
    pass: std::cell::Cell<usize>,
    /// This pass learned something the code before it was not judged by.
    changed: std::cell::Cell<bool>,
    /// The command stands in a function, a trap or a loop, so what the line sets after it may be set.
    inside: std::cell::Cell<bool>,
}

#[derive(Default)]
struct Run {
    /// The last pass that read its definition.
    set: usize,
    /// Every folder it is called from.
    start: Option<Cwd>,
    /// Where it leaves the shell, when it moves it.
    end: Option<Cwd>,
    /// How many passes added a folder, and the last that did.
    grew: (usize, usize),
}

/// No function has a space in its name.
const TRAP: &str = "trap ";

impl Later {
    /// The line defines `key` here. It runs in `at`, and in the folders of its calls.
    fn define(&self, key: &str, at: &mut Cwd) {
        let mut runs = self.runs.borrow_mut();
        let run = runs.entry(key.to_owned()).or_insert_with(|| {
            self.changed.set(true);
            Run::default()
        });
        run.set = self.pass.get();
        if let Some(start) = &run.start {
            at.or(start.clone());
        }
        at.went = false;
    }

    /// It leaves the shell in `end`.
    fn ends(&self, key: &str, end: &Cwd) {
        if let Some(run) = self.runs.borrow_mut().get_mut(key).filter(|_| end.went) {
            self.grow(&mut run.end, &mut run.grew, end);
        }
    }

    fn grow(&self, places: &mut Option<Cwd>, grew: &mut (usize, usize), at: &Cwd) {
        /// A folder more on each of these passes, as a function that climbs gives, never ends.
        const PASSES: usize = 3;
        if places.as_ref().is_some_and(|places| at.within(places)) {
            return;
        }
        self.changed.set(true);
        if grew.1 != self.pass.get() {
            *grew = (grew.0 + 1, self.pass.get());
        }
        let far = Cwd::anywhere();
        add(places, if grew.0 > PASSES { &far } else { at });
    }

    /// Runs the functions `text` names, then the traps, from where the shell is.
    fn call(&self, text: &str, at: &mut Cwd, budget: &Budget) {
        let mut runs = self.runs.borrow_mut();
        if runs.is_empty() || !budget.spend(runs.len() * (text.len() + WORD)) {
            return;
        }
        for traps in [false, true] {
            for (key, run) in runs.iter_mut().filter(|(key, _)| key.starts_with(TRAP) == traps) {
                if (run.set == self.pass.get() || self.inside.get()) && (traps || names(text, key)) {
                    self.grow(&mut run.start, &mut run.grew, at);
                    if let Some(end) = &run.end {
                        at.or(end.clone());
                    }
                }
            }
        }
    }

    fn has(&self, name: &str) -> bool {
        self.runs.borrow().contains_key(name)
    }
}

/// Whether `text` holds `name` as a word of its own.
fn names(text: &str, name: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/');
    text.match_indices(name).any(|(i, _)| !text[..i].ends_with(part) && !text[i + name.len()..].starts_with(part))
}

/// Whether `line` gives `CDPATH` a value; `CDPATH= cd x` takes it away.
fn sets_cdpath(line: &str) -> bool {
    line.match_indices("CDPATH").any(|(i, name)| {
        let rest = &line[i + name.len()..];
        rest.strip_prefix("+=").or(rest.strip_prefix('=')).is_some_and(|v| {
            let v = v.strip_prefix("''").or(v.strip_prefix("\"\"")).unwrap_or(v);
            !v.is_empty() && !v.starts_with(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | ')'))
        })
    })
}

/// The longest command read at all; a longer one is Red Zone as [`too_large`].
const MAX_INPUT: usize = 256 * 1024;
/// The most findings of one kind kept, so a command that names thousands of files costs no more
/// than its length. The first of each kind decides, and no kind is lost.
const SAME_KIND: usize = 64;
/// A path longer than this names nothing on any system ward runs on.
const PATH_MAX: usize = 4096;
/// The most filesystem calls one analysis makes; past it the command is Red Zone as [`too_large`].
const FS_BUDGET: usize = 4096;
/// The most work one analysis does, in characters read (or steps that cost about as much), however
/// often it reads the same ones: nested command lines, calls inside calls, globs and rules. Past it
/// the command is Red Zone as [`too_large`]. A release build does it all in about a second.
const WORK: usize = 1 << 25;
/// What it costs to check one word as a path, in the same steps.
const WORD: usize = 96;

/// The work one judgement may do, and what it has resolved so far. Every check that could read the
/// same text again and again asks here first, so no input makes the hook outlast its limit.
#[derive(Default)]
pub(crate) struct Budget {
    /// Whose folder may sit where the system mounts on demand ([`on_demand`]).
    root: Option<String>,
    /// The most filesystem calls.
    calls: usize,
    used: std::cell::Cell<usize>,
    work: std::cell::Cell<usize>,
    exhausted: std::cell::Cell<bool>,
    real: std::cell::RefCell<std::collections::HashMap<String, Option<String>>>,
    /// Folders and files that do not exist, so what is under them is not looked for again.
    missing: std::cell::RefCell<HashSet<String>>,
    /// Paths asked about, and whether each is a folder.
    folders: std::cell::RefCell<std::collections::HashMap<String, bool>>,
    files: std::cell::RefCell<std::collections::HashMap<String, Option<String>>>,
}

impl Budget {
    pub(crate) fn new(root: Option<&str>) -> Self {
        Self { root: root.map(str::to_owned), calls: FS_BUDGET, ..Self::default() }
    }

    /// A budget for a tool that names `files` files, each worth a few filesystem calls.
    pub(crate) fn for_files(root: Option<&str>, files: usize) -> Self {
        Self { calls: FS_BUDGET + 4 * files, ..Self::new(root) }
    }

    /// The judgement asked for more than it may do, so what it found is not all there is.
    pub(crate) fn exhausted(&self) -> bool {
        self.exhausted.get()
    }

    /// Takes `n` steps of work from the budget; false once it is spent.
    pub(crate) fn spend(&self, n: usize) -> bool {
        let work = self.work.get().saturating_add(n);
        self.work.set(work);
        if work > WORK {
            self.exhausted.set(true);
        }
        !self.exhausted.get()
    }

    /// Takes one filesystem call from the budget; false once it is spent.
    fn take(&self) -> bool {
        if self.exhausted.get() || self.used.get() >= self.calls {
            self.exhausted.set(true);
            return false;
        }
        self.used.set(self.used.get() + 1);
        true
    }

    /// `path` (absolute) with the symlinks in the part of it that exists resolved, so a link in the
    /// repo (`h -> ~`) cannot make a write outside it (`h/.zshrc`) look inside. `None` when the path
    /// ends in a link whose target does not exist yet, so where a write lands cannot be told. Paths
    /// stay as they are on Windows, for relative paths, and [`on_demand`]. Past the budget the path
    /// stays as it is, and the judgement ends Red Zone.
    pub(crate) fn real(&self, path: &str) -> Option<String> {
        if let Some(hit) = self.real.borrow().get(path) {
            return hit.clone();
        }
        let out = self.follow(path);
        if !self.exhausted.get() {
            self.real.borrow_mut().insert(path.to_owned(), out.clone());
        }
        out
    }

    fn follow(&self, path: &str) -> Option<String> {
        if cfg!(windows) || !path.starts_with('/') || on_demand(path, self.root.as_deref()) {
            return Some(path.to_owned());
        }
        // The part of `path` still to find; what follows it does not exist.
        let mut to = path.len();
        loop {
            // Asking about a name longer than [`PATH_MAX`] always fails, and copies it.
            if to <= PATH_MAX {
                let head = if to == 0 { "/" } else { &path[..to] };
                if !self.spend(to) {
                    return Some(path.to_owned());
                }
                if !self.missing.borrow().contains(head) {
                    if !self.take() {
                        return Some(path.to_owned());
                    }
                    if let Ok(found) = std::fs::canonicalize(head) {
                        return Some(found.to_str().map_or_else(|| path.to_owned(), |f| normalize(&format!("{f}/{}", &path[to..]))));
                    }
                    if !self.take() {
                        return Some(path.to_owned());
                    }
                    if to > 0 && std::fs::symlink_metadata(head).is_ok() {
                        return None; // a dangling link, or one that cannot be followed
                    }
                    self.missing.borrow_mut().insert(head.to_owned());
                }
            }
            if to == 0 {
                return Some(path.to_owned());
            }
            to = path[..to].rfind('/').unwrap_or(0);
        }
    }

    /// `path` (absolute) is known not to be a folder. Past the budget nothing is known.
    fn no_folder(&self, path: &str) -> bool {
        if !path.starts_with('/') || on_demand(path, self.root.as_deref()) {
            return false;
        }
        if let Some(hit) = self.folders.borrow().get(path) {
            return !hit;
        }
        if !self.take() {
            return false;
        }
        let is = std::fs::metadata(path).is_ok_and(|m| m.is_dir());
        self.folders.borrow_mut().insert(path.to_owned(), is);
        !is
    }

    /// Something stands at `path` (absolute), or ward may not look.
    fn exists(&self, path: &str) -> bool {
        on_demand(path, self.root.as_deref()) || !self.take() || std::fs::symlink_metadata(path).is_ok()
    }

    /// The text of the small file at `path` (absolute), cached, within the budget. `None` when it
    /// is missing, is a folder, is over 1 MiB, or the budget is spent.
    fn read(&self, path: &str) -> Option<String> {
        if let Some(hit) = self.files.borrow().get(path) {
            return hit.clone().filter(|text| self.spend(text.len()));
        }
        if !path.starts_with('/') || on_demand(path, self.root.as_deref()) || !self.take() {
            return None;
        }
        let text = std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() <= 1 << 20).and_then(|_| std::fs::read_to_string(path).ok());
        self.files.borrow_mut().insert(path.to_owned(), text.clone());
        text.filter(|text| self.spend(text.len()))
    }
}

/// The finding for a command ward will not read whole: too long, or past its [`Budget`]. No rule
/// waives it: what was left unread could be anything.
pub(crate) fn too_large() -> RiskFinding {
    RiskFinding { level: RiskLevel::RedZone, category: RiskCategory::Unclassified, kind: "too large to inspect", detail: "command too large to inspect".to_owned() }
}

#[derive(Clone)]
struct Cwd {
    dir: Option<Rc<str>>,
    moved: bool,
    /// A `cd` ran since the function or trap around it began.
    went: bool,
    /// A `cd` went where ward cannot follow (`cd $X`, `popd`, `cd -`), so a relative path is anywhere.
    lost: bool,
    /// The other folders the command may run in: a `cd` before it may not have run, or have failed.
    maybe: Vec<Rc<str>>,
}

impl Cwd {
    fn new(dir: Option<String>) -> Self {
        Self { dir: dir.map(Rc::from), moved: false, went: false, lost: false, maybe: Vec::new() }
    }

    /// Whether `self` stands for the same places as `other`.
    fn same(&self, other: &Cwd) -> bool {
        self.dir == other.dir && self.lost == other.lost && self.maybe == other.maybe
    }

    /// Whether every place of `self` is one of `other`.
    fn within(&self, other: &Cwd) -> bool {
        let known = |dir: &Rc<str>| other.dir.as_ref() == Some(dir) || other.maybe.contains(dir);
        other.lost || (!self.lost && (self.dir.is_some() || other.dir.is_none()) && self.dir.iter().chain(&self.maybe).all(known))
    }

    /// Anywhere at all.
    fn anywhere() -> Self {
        Self { dir: None, moved: true, went: true, lost: true, maybe: Vec::new() }
    }

    /// The command may run where `other` says instead.
    fn or(&mut self, other: Cwd) {
        /// More places than this are as good as anywhere.
        const MAX: usize = 8;
        self.went |= other.went;
        if self.dir == other.dir && self.lost == other.lost && other.maybe.iter().all(|d| self.maybe.contains(d)) {
            self.moved |= other.moved;
            return;
        }
        self.moved = true;
        for dir in other.dir.iter().chain(&other.maybe) {
            if self.dir.as_ref() != Some(dir) && !self.maybe.contains(dir) {
                self.maybe.push(dir.clone());
            }
        }
        if (other.lost && !self.lost) || self.maybe.len() > MAX {
            *self = Self::anywhere();
        }
    }

    /// Follows a `cd` to `target`. `real`: as the system does and `cd -P`, not by the names of links.
    fn enter(&mut self, target: &str, real: bool, ctx: &Ctx) {
        let home = ctx.home.as_deref();
        let follow = |from: Option<&str>| {
            if !real {
                return resolve(target, from, home);
            }
            find(target, from, home, ctx.budget).map(|to| ctx.budget.real(&to).unwrap_or(to))
        };
        let to = if target == "-" { None } else { follow(self.dir.as_deref()) };
        self.moved = true;
        self.went = true;
        if to.as_ref().is_some_and(|d| d.len() > PATH_MAX) {
            ctx.budget.exhausted.set(true); // no such folder, and each step would cost more
            return;
        }
        // Without a folder to start from, a relative one says nothing new.
        self.lost = to.is_none() && (self.lost || self.dir.is_some() || matches!(target, "-" | "~-") || target.starts_with("~-/") || target.contains(['$', '`']));
        self.dir = to.map(Rc::from);
        // From each other folder it may be in, too.
        let from = std::mem::take(&mut self.maybe);
        for to in from.iter().filter_map(|d| follow(Some(d))).map(Rc::from) {
            if self.dir.as_ref() != Some(&to) && !self.maybe.contains(&to) {
                self.maybe.push(to);
            }
        }
    }
}

/// How many commands this thread has judged, for tests.
#[cfg(feature = "count-runs")]
pub mod runs {
    thread_local! {
        pub(super) static RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// The count since the last call.
    pub fn take() -> usize {
        RUNS.take()
    }
}

/// What each command and pipe of `command` risks, nested substitutions first. See [`analyze_shell`].
pub(crate) fn assess(command: &str, cwd: Option<&str>, repo_root: Option<&str>, protected: &[String], allowed: &[String]) -> Vec<Pipeline> {
    assess_within(command, cwd, repo_root, protected, allowed, &Budget::new(repo_root.or(cwd).map(normalize).as_deref()))
}

/// [`assess`], its work counted in `budget`.
pub(crate) fn assess_within(command: &str, cwd: Option<&str>, repo_root: Option<&str>, protected: &[String], allowed: &[String], budget: &Budget) -> Vec<Pipeline> {
    #[cfg(feature = "count-runs")]
    runs::RUNS.set(runs::RUNS.get() + 1);
    let cwd = cwd.map(normalize);
    let root = repo_root.map(normalize).or_else(|| cwd.clone());
    let home = root.as_deref().and_then(home_of).or_else(|| cwd.as_deref().and_then(home_of));
    let mut out = Vec::new();
    if command.len() > MAX_INPUT {
        budget.exhausted.set(true);
    } else {
        let real_root = root.as_deref().map(|r| budget.real(r).unwrap_or_else(|| r.to_owned()));
        let ctx = Ctx { root, real_root, home, protected, allowed, remote: false, cdpath: sets_cdpath(command), later: &Later::default(), budget };
        for pass in 1.. {
            ctx.later.pass.set(pass);
            ctx.later.changed.set(false);
            out.clear();
            pipelines(command, &ctx, &mut Cwd::new(cwd.clone()), &mut out, 0);
            if !ctx.later.changed.get() || budget.exhausted() || !budget.spend(command.len()) {
                break;
            }
        }
    }
    if budget.exhausted() {
        out.push(Pipeline { text: command.to_owned(), commands: Vec::new(), findings: vec![too_large()], moved: false });
    }
    out
}

/// The words of each command in `line` and in its substitutions, each with where its program
/// starts: what [`assess`] reads, without judging it.
pub(crate) fn commands_in(line: &str, budget: &Budget) -> Vec<(Vec<String>, usize)> {
    fn read(line: &str, budget: &Budget, depth: usize, out: &mut Vec<(Vec<String>, usize)>) {
        if depth > DEPTH || !budget.spend(line.len()) {
            return;
        }
        for s in lex(line) {
            for body in s.subs() {
                read(body, budget, depth + 1, out);
            }
            let words = s.texts();
            let start = program_start(&words.iter().map(String::as_str).collect::<Vec<_>>()).0;
            out.push((words, start));
        }
    }
    let mut out = Vec::new();
    read(line, budget, 0, &mut out);
    out
}

/// Deeper nesting than this (`sh -c "sh -c …"`) is not read further: it is Red Zone, since what
/// it runs cannot be told.
const DEPTH: usize = 8;

/// The kind of the finding for a command nested deeper than [`DEPTH`].
pub(crate) const TOO_DEEP: &str = "nested too deep";

fn too_deep(out: &mut Vec<RiskFinding>) {
    red(out, RiskCategory::Unclassified, TOO_DEEP, "runs a command nested too deep to read");
}

fn pipelines(line: &str, ctx: &Ctx, at: &mut Cwd, out: &mut Vec<Pipeline>, depth: usize) {
    if depth > DEPTH {
        if !line.trim().is_empty() {
            let mut findings = Vec::new();
            too_deep(&mut findings);
            out.push(Pipeline { text: line.to_owned(), commands: Vec::new(), findings, moved: at.moved });
        }
        return;
    }
    if !ctx.budget.spend(line.len()) {
        return;
    }
    let Lexed { simples, tail, .. } = lex_full(line);
    let (from, kept) = (at.clone(), out.len());
    let mut again = Again::default();
    // A pass of a loop may start from another folder than the first did. The line is judged again from
    // those folders too, until nothing finds a new one.
    for pass in 0.. {
        let found = pass_over(&simples, &tail, ctx, at, out, depth, &again);
        if found.is_empty() || ctx.budget.exhausted() || !ctx.budget.spend(line.len()) {
            break;
        }
        for (block, folders) in found {
            match again.from.get_mut(&block) {
                Some(known) => known.or(folders),
                None => _ = again.from.insert(block, folders),
            }
        }
        again.anywhere = pass > 0;
        *at = from.clone();
        out.truncate(kept);
    }
}

/// The folders the loops of a line may also start from, by the order they open in.
#[derive(Default)]
struct Again {
    from: HashMap<usize, Cwd>,
    /// A second pass found more, as `cd ..` in a loop always does: a loop in `from` starts anywhere.
    anywhere: bool,
}

/// Judges `simples` once. Gives the loops that may start from a folder `again` does not hold.
fn pass_over(simples: &[Simple], tail: &str, ctx: &Ctx, at: &mut Cwd, out: &mut Vec<Pipeline>, depth: usize, again: &Again) -> HashMap<usize, Cwd> {
    let mut walk = Walk::new(at, ctx, again);
    let mut i = 0;
    while i < simples.len() {
        let start = i;
        i += 1;
        while i < simples.len() && simples[i].piped {
            i += 1;
        }
        let group = &simples[start..i];
        let mut p = Pipeline { text: group.iter().map(Simple::text).collect::<Vec<_>>().join(" | "), commands: Vec::new(), findings: Vec::new(), moved: at.moved };
        for (k, s) in group.iter().enumerate() {
            let fed = walk.before(s, start + k, at);
            if k == 0 {
                p.moved = at.moved;
            }
            let inside = ctx.later.inside.replace(walk.inside());
            for body in s.subs() {
                pipelines(body, ctx, &mut at.clone(), out, depth + 1);
            }
            let mut found = Found::default();
            let input = Input { prev: k.checked_sub(1).map(|j| &group[j]), fed: &simples[fed] };
            let start = judge(s, input, ctx, at, false, depth, &mut found);
            walk.after(s, at, ctx);
            walk.calls(s, at, ctx, depth, &mut found.mine);
            ctx.later.inside.set(inside);
            p.commands.push(Command { words: s.texts(), start, text: s.text(), findings: found.mine });
            for f in found.pipe {
                push(&mut p.findings, f.level, f.category, f.kind, f.detail);
            }
        }
        out.push(p);
    }
    walk.end(tail, simples.len(), at);
    walk.found
}

/// What reaches a command through a pipe: the command right before it, and every command whose output
/// may arrive, also through the ones between (`curl … | tee f | sh`) or into the group the command
/// is in (`curl … | (cd x; sh)`).
#[derive(Clone, Copy, Default)]
struct Input<'a> {
    prev: Option<&'a Simple>,
    fed: &'a [Simple],
}

/// Follows a line's operators, brackets and block keywords from command to command: the folder each
/// command runs in, and the commands that feed it. A `( … )`, a stage of a pipe and a list before `&`
/// have a folder of their own; a `cd` that may not run, or may fail, leaves two places possible.
struct Walk<'a> {
    budget: &'a Budget,
    again: &'a Again,
    /// How many loops the line opened so far.
    opened: usize,
    /// The loops that may start from a folder they were not judged from.
    found: HashMap<usize, Cwd>,
    later: &'a Later,
    /// The last word of the command before: the name in `f()` and `function f`.
    word: String,
    open: Vec<Block>,
    /// The last command or closed block.
    unit: Unit,
    /// What the pipe just read holds, until a command or a block takes it.
    input: Option<Range<usize>>,
    /// Where the current `… && … || …` list began.
    list: Cwd,
    /// Inside that list, past its first `&&` or `||`.
    chained: bool,
    /// Where the shell still is if the last `cd` did not happen.
    doubt: Option<Cwd>,
    /// Past a `||` in that list: where the shell is if what stands before it worked.
    worked: Option<Cwd>,
    /// The operator or keyword before the next command.
    last: String,
    /// A `!` stands before the next command.
    negated: bool,
    /// No command since the last operator, so a newline here is only space.
    fresh: bool,
}

/// A command or block: the first command whose output it passes on, the folder before it, and
/// whether a pipe feeds it.
struct Unit {
    first: usize,
    at: Cwd,
    /// The doubt before it.
    doubt: Option<Cwd>,
    piped: bool,
    /// Behind a `!`.
    negated: bool,
    /// A plain `cd`, which leaves the shell where it is when it fails.
    cd: bool,
}

/// In [`Walk::last`], the name of a function whose body comes next.
const HEAD: &str = "f()";

/// A bracket or block keyword still open.
struct Block {
    by: &'static str,
    first: usize,
    reads: Option<Range<usize>>,
    id: usize,
    /// The name, when it is the body of a function.
    name: Option<String>,
    /// The folder before it.
    at: Cwd,
    /// Every folder it was judged from.
    start: Cwd,
    /// Where a `continue` starts its next pass from.
    next: Option<Cwd>,
    /// Its end is never reached: a `break` or an `exit` stands in it on its own.
    dead: bool,
    list: Cwd,
    chained: bool,
    doubt: Option<Cwd>,
    worked: Option<Cwd>,
    /// Where a `break`, a `return` or a branch that ended leaves it from.
    left: Option<Cwd>,
    /// Where the next `else` or `elif` starts: past the condition before it.
    branch: Option<Cwd>,
}

impl Block {
    /// The shell may leave this block from `at`, whatever a later `cd` in it does.
    fn leave(&mut self, at: &Cwd) {
        add(&mut self.left, at);
    }

    fn is_loop(&self) -> bool {
        matches!(self.by, "for" | "select" | "while" | "until")
    }
}

fn add(places: &mut Option<Cwd>, at: &Cwd) {
    match places {
        Some(places) => places.or(at.clone()),
        none => *none = Some(at.clone()),
    }
}

impl<'a> Walk<'a> {
    fn new(at: &Cwd, ctx: &Ctx<'a>, again: &'a Again) -> Self {
        Self { budget: ctx.budget, again, opened: 0, found: HashMap::new(), later: ctx.later, word: String::new(), open: Vec::new(), unit: Unit { first: 0, at: at.clone(), doubt: None, piped: false, negated: false, cd: false }, input: None, list: at.clone(), chained: false, doubt: None, worked: None, last: String::new(), negated: false, fresh: true }
    }

    /// Moves `at` to where command `i` runs, and gives the commands that feed it.
    fn before(&mut self, s: &Simple, i: usize, at: &mut Cwd) -> Range<usize> {
        self.operators(&s.sep, i, at);
        let fed = self.input.take();
        self.unit = Unit { first: fed.as_ref().map_or(i, |f| f.start), at: at.clone(), doubt: self.doubt.clone(), piped: fed.is_some(), negated: std::mem::take(&mut self.negated), cd: false };
        self.unit.cd = !self.unit.negated && s.words.first().is_some_and(|w| matches!(w.text.as_str(), "cd" | "pushd") && !self.later.has(&w.text));
        let fed = fed.or_else(|| self.blocks().iter().rev().find_map(|b| b.reads.clone())).unwrap_or(i..i);
        if self.last == HEAD {
            // `f() for x in $(g)`: a call runs the header too.
            self.header(s, at);
        }
        fed
    }

    /// Opens the block `s` starts, when it is the header of one.
    fn header(&mut self, s: &Simple, at: &mut Cwd) {
        let word = s.words.first().map_or("", |w| w.text.as_str());
        if let Some(by) = ["for", "select", "case"].into_iter().find(|k| *k == word) {
            let reads = self.unit.piped.then(|| self.unit.first..self.unit.first + 1);
            self.begin(by, self.unit.first, reads, at);
        }
    }

    /// The open blocks, to look through: none once the budget is spent.
    fn blocks(&self) -> &[Block] {
        if self.budget.spend(self.open.len()) { &self.open } else { &[] }
    }

    /// Notes what the command `s`, just judged, did to the folder.
    fn after(&mut self, s: &Simple, at: &mut Cwd, ctx: &Ctx) {
        self.fresh = false;
        let word = s.words.first().map_or("", |w| w.text.as_str());
        let moved = !at.same(&self.unit.at);
        // `cd x || exit`: past it, the `cd` worked. Outside a loop or a function the other words print a
        // warning and go on; inside, what comes after the loop or the function may start from here.
        let leaves = match word {
            "break" | "continue" => self.blocks().iter().rposition(|b| b.name.is_some() || b.by == "(" || b.is_loop()).filter(|&k| self.open[k].is_loop()),
            "return" => self.blocks().iter().rposition(|b| b.name.is_some() || b.by == "(").filter(|&k| self.open[k].by != "("),
            _ => None,
        };
        if let Some(k) = leaves {
            // `break 2` leaves the loop around this one too.
            let far = word != "return" && s.words.get(1).is_some_and(|w| w.text != "1");
            let from = if far { self.blocks().iter().rposition(|b| b.name.is_some() || b.by == "(").map_or(0, |j| if self.open[j].is_loop() { j } else { j + 1 }) } else { k };
            if let Some(blocks) = self.open.get_mut(from..=k) {
                blocks.iter_mut().filter(|b| b.name.is_some() || !matches!(b.by, "{" | "if" | "case")).for_each(|b| {
                    b.leave(at);
                    if word == "continue" {
                        add(&mut b.next, at);
                    }
                });
            }
        }
        if (word == "exit" || leaves.is_some()) && !self.chained && !self.unit.piped && let Some(b) = self.open.last_mut() {
            b.dead = true;
        }
        if self.last == "||" && (word == "exit" || leaves.is_some()) {
            self.doubt = None;
            if let Some(there) = &self.worked {
                *at = there.clone();
            }
        }
        if moved {
            let gone = |dir: &str| ctx.root.as_deref().is_some_and(|r| !ctx.budget.no_folder(r)) && ctx.budget.no_folder(dir);
            // Whether the block around it runs at all counts where that block ends.
            if self.chained || at.dir.iter().chain(&at.maybe).any(|d| gone(d)) {
                match &mut self.doubt {
                    Some(doubt) => doubt.or(self.unit.at.clone()),
                    none => *none = Some(self.unit.at.clone()),
                }
            }
            if self.unit.negated {
                // `! cd x && b`: `b` runs when the `cd` failed.
                at.or(self.unit.at.clone());
            }
        }
        if self.last == HEAD {
            // The body began at this command, so the next bracket begins no other.
            self.last.clear();
        } else {
            self.word = s.words.last().map_or(String::new(), |w| w.text.clone());
            self.header(s, at);
        }
        if word == "function" && s.words.len() == 2 {
            (self.last, self.word) = (HEAD.to_owned(), s.words[1].text.clone());
        }
    }

    /// Counts a loop at `at`, and adds the folders it may also start from.
    fn place(&mut self, at: &mut Cwd) -> usize {
        self.opened += 1;
        if let Some(more) = self.again.from.get(&self.opened) {
            at.or(if self.again.anywhere { Cwd::anywhere() } else { more.clone() });
        }
        self.opened
    }

    /// Whether what stands here may run again, or later.
    fn inside(&self) -> bool {
        self.later.inside.get() || self.blocks().iter().any(|b| b.name.is_some() || b.is_loop())
    }

    /// `id` may start from `at`, too.
    fn reach(&mut self, id: usize, start: &Cwd, at: &Cwd) {
        if !at.within(start) {
            match self.found.get_mut(&id) {
                Some(more) => more.or(at.clone()),
                None => _ = self.found.insert(id, at.clone()),
            }
        }
    }

    /// Sets the trap `s` asks for, and runs the functions and traps that `s` may run.
    fn calls(&mut self, s: &Simple, at: &mut Cwd, ctx: &Ctx, depth: usize, out: &mut Vec<RiskFinding>) {
        let words: Vec<&str> = s.words.iter().map(|w| w.text.as_str()).collect();
        if let Some(["trap", rest @ ..]) = words.get(program_start(&words).0..) {
            let rest = rest.strip_prefix(&["--"]).unwrap_or(rest);
            if let [code, _, ..] = rest && !code.starts_with('-') {
                let (key, mut end) = (format!("{TRAP}{code}"), at.clone());
                self.later.define(&key, &mut end);
                let inside = self.later.inside.replace(true);
                nested_here(code, ctx, &mut end, depth, out);
                self.later.inside.set(inside);
                self.later.ends(&key, &end);
            }
        }
        self.later.call(&s.text(), at, self.budget);
    }

    fn begin(&mut self, by: &'static str, first: usize, reads: Option<Range<usize>>, at: &mut Cwd) {
        // `f() { … }`: the body runs when the function is called, if it is.
        let name = (self.last == HEAD).then(|| self.word.clone());
        let chained = self.chained || (by == "{" && name.is_some());
        let before = at.clone();
        if let Some(name) = &name {
            self.later.define(name, at);
        }
        let id = if matches!(by, "for" | "select" | "while" | "until") { self.place(at) } else { 0 };
        self.open.push(Block { by, first, reads, id, name, at: before, start: at.clone(), next: None, dead: false, list: std::mem::replace(&mut self.list, at.clone()), chained, doubt: self.doubt.clone(), worked: self.worked.take(), left: None, branch: None });
        self.chained = false;
    }

    /// Reads the operators and keywords in `sep`, before command `i`.
    fn operators(&mut self, sep: &str, i: usize, at: &mut Cwd) {
        for op in operators(sep) {
            match op {
                "|" | "|&" => {
                    // A `break` in a pipe leaves only a shell of its own.
                    self.open.iter_mut().for_each(|b| b.dead = false);
                    // What feeds a pipe runs in a shell of its own.
                    *at = self.unit.at.clone();
                    self.doubt = self.unit.doubt.clone();
                    self.input = Some(self.unit.first..i);
                }
                "(" | "{" | "if" | "while" | "until" => {
                    let reads = self.input.take();
                    self.begin(["(", "{", "if", "while", "until"].into_iter().find(|o| *o == op).expect("listed"), i, reads, at);
                }
                ")" | "}" | "fi" | "done" | "esac" => {
                    // The `)` after a pattern of `case` closes nothing.
                    let opens = |by: &str| match op {
                        ")" => by == "(",
                        "}" => by == "{",
                        "fi" => by == "if",
                        "esac" => by == "case",
                        _ => matches!(by, "while" | "until" | "for" | "select"),
                    };
                    let mine = self.blocks().iter().rposition(|b| opens(b.by) || (op == ")" && b.by == "case")).filter(|&k| opens(self.open[k].by));
                    if let Some(k) = mine {
                        self.settle(at);
                        let mut b = self.open.drain(k..).next().expect("in range");
                        if b.is_loop() {
                            if let Some(next) = &b.next {
                                self.reach(b.id, &b.start, next);
                            }
                            if !b.dead {
                                self.reach(b.id, &b.start, at);
                            }
                        }
                        let mut end = at.clone();
                        if let Some(left) = &b.left {
                            end.or(left.clone());
                        }
                        if op == ")" {
                            *at = b.at.clone();
                            end.went = false;
                        }
                        if let Some(name) = b.name.take() {
                            if !end.went {
                                // Its calls start from elsewhere; the shell itself stays.
                                (*at, b.left) = (b.at.clone(), None);
                            }
                            self.later.ends(&name, &end);
                        }
                        self.doubt = b.doubt.clone();
                        self.worked = b.worked;
                        if let Some(left) = b.left {
                            at.or(left);
                        }
                        if b.chained || !matches!(b.by, "(" | "{") {
                            // It may not have run at all, also when `cd x || exit` in it left no doubt.
                            at.or(b.at.clone());
                        }
                        (self.list, self.chained) = (b.list, b.chained);
                        self.unit = Unit { first: b.reads.as_ref().map_or(b.first, |r| r.start), at: b.at, doubt: b.doubt, piped: b.reads.is_some(), negated: false, cd: false };
                        self.last = if op == ")" && b.first == i { HEAD } else { op }.to_owned();
                        self.fresh = false;
                    }
                    // Past the pattern of a `case` another branch starts, or goes on (`;&`).
                    if let Some(b) = self.open.last_mut().filter(|b| op == ")" && b.by == "case") {
                        b.leave(at);
                        at.or(b.at.clone());
                    }
                    if mine.is_some() {
                        continue;
                    }
                }
                "then" | "do" | "else" | "elif" => {
                    self.settle(at);
                    match self.open.last_mut() {
                        Some(b) if b.by == "if" && op == "then" => {
                            b.leave(at);
                            b.branch = Some(at.clone());
                        }
                        Some(b) if b.by == "if" && op != "do" => {
                            b.leave(at);
                            *at = b.branch.as_ref().unwrap_or(&b.at).clone();
                        }
                        Some(b) if matches!(b.by, "while" | "until") => b.leave(at),
                        _ => {}
                    }
                    self.list = at.clone();
                    self.chained = false;
                }
                "!" => {
                    self.negated = true;
                    continue;
                }
                _ if self.fresh => continue,
                "&&" | "||" => {
                    self.end_pipe(at);
                    self.chained = true;
                    if op == "||" {
                        // What follows a `cd` that failed runs where the shell was.
                        let there = at.clone();
                        let mut old = self.doubt.clone();
                        if self.unit.cd {
                            (*at, old) = (self.unit.at.clone(), self.unit.doubt.clone());
                        }
                        if let Some(old) = old {
                            at.or(old);
                        }
                        match &mut self.worked {
                            Some(worked) => worked.or(there),
                            none => *none = Some(there),
                        }
                    } else if let Some(there) = self.worked.take() {
                        // `a || cd x && b`: when `a` works, `b` runs with no `cd`.
                        at.or(there);
                    }
                }
                "&" => {
                    self.open.iter_mut().for_each(|b| b.dead = false);
                    self.settle(at);
                    *at = self.list.clone();
                    self.chained = false;
                }
                _ => {
                    self.settle(at);
                    self.list = at.clone();
                    self.chained = false;
                    if self.last == HEAD {
                        // The body may stand on the next line.
                        self.fresh = true;
                        continue;
                    }
                }
            }
            self.last = op.to_owned();
            self.fresh = true;
        }
    }

    /// The last stage of a pipe runs in the shell itself in zsh, and in one of its own in bash.
    fn end_pipe(&mut self, at: &mut Cwd) {
        if self.unit.piped && !at.same(&self.unit.at) {
            let moved = std::mem::replace(at, self.unit.at.clone());
            at.or(moved);
        }
    }

    /// The end of a list, after which a `cd` in it may not have happened.
    fn settle(&mut self, at: &mut Cwd) {
        self.end_pipe(at);
        if let Some(there) = self.worked.take() {
            // `cd x || y`: when the `cd` worked, `y` never ran.
            at.or(there);
        }
        if let Some(old) = self.doubt.take() {
            at.or(old);
        }
    }

    fn end(&mut self, tail: &str, i: usize, at: &mut Cwd) {
        self.operators(tail, i, at);
        self.settle(at);
    }
}

/// The operators and block keywords in a [`Simple::sep`].
fn operators(sep: &str) -> impl Iterator<Item = &str> {
    let mut rest = sep;
    std::iter::from_fn(move || {
        rest = rest.trim_start_matches([' ', TILDE_BRACE]);
        let end = match rest.as_bytes() {
            [] => return None,
            [b'&', b'&', ..] | [b'|', b'|' | b'&', ..] => 2,
            [b'&' | b'|' | b';' | b'(' | b')', ..] => 1,
            _ => rest.find([' ', '&', '|', ';', '(', ')']).unwrap_or(rest.len()),
        };
        let (op, after) = rest.split_at(end);
        rest = after;
        Some(op)
    })
}

#[derive(Default)]
struct Found {
    /// Risks of the command itself.
    mine: Vec<RiskFinding>,
    /// Risks of the pipe into it (`curl … | sh`).
    pipe: Vec<RiskFinding>,
}

fn push(out: &mut Vec<RiskFinding>, level: RiskLevel, category: RiskCategory, kind: &'static str, detail: impl Into<String>) {
    let detail = detail.into();
    let mut same = 0;
    for f in out.iter().filter(|f| f.kind == kind) {
        same += 1;
        if same == SAME_KIND || f.detail == detail {
            return;
        }
    }
    out.push(RiskFinding { level, category, kind, detail });
}

fn red(out: &mut Vec<RiskFinding>, category: RiskCategory, kind: &'static str, detail: impl Into<String>) {
    push(out, RiskLevel::RedZone, category, kind, detail);
}

fn caution(out: &mut Vec<RiskFinding>, category: RiskCategory, kind: &'static str, detail: impl Into<String>) {
    push(out, RiskLevel::Caution, category, kind, detail);
}

/// The risks of `text` run as its own command line (an `sh -c` string, a heredoc fed to a shell),
/// added to `into`. A `cd` inside it stays inside it.
fn nested(text: &str, ctx: &Ctx, at: &Cwd, depth: usize, into: &mut Vec<RiskFinding>) {
    nested_here(text, ctx, &mut at.clone(), depth, into);
}

/// [`nested`] in the shell itself (`eval`), so a `cd` in `text` moves what follows.
fn nested_here(text: &str, ctx: &Ctx, at: &mut Cwd, depth: usize, into: &mut Vec<RiskFinding>) {
    let mut ps = Vec::new();
    pipelines(text, ctx, at, &mut ps, depth + 1);
    for p in ps {
        for f in p.commands.into_iter().flat_map(|c| c.findings).chain(p.findings) {
            push(into, f.level, f.category, f.kind, f.detail);
        }
    }
}

/// The risks of `words` run as one command (`find -exec …`, `npx …`). `many`: it runs once per
/// file, or on many files at once.
fn nested_words(words: &[&str], many: bool, ctx: &Ctx, at: &Cwd, depth: usize, into: &mut Vec<RiskFinding>) {
    if !ctx.budget.spend(words.iter().map(|w| w.len() + 1).sum()) {
        return;
    }
    let s = Simple { words: words.iter().map(|w| Word::plain(w)).collect(), ..Simple::default() };
    let mut found = Found::default();
    judge(&s, Input::default(), ctx, &mut at.clone(), many, depth + 1, &mut found);
    for f in found.mine.into_iter().chain(found.pipe) {
        push(into, f.level, f.category, f.kind, f.detail);
    }
}

/// The risks of `text` run on another machine: no local paths.
fn remote(text: &str, ctx: &Ctx, depth: usize, into: &mut Vec<RiskFinding>) {
    let far = Ctx { root: None, real_root: None, home: None, protected: ctx.protected, allowed: &[], remote: true, cdpath: false, later: &Later::default(), budget: ctx.budget };
    nested(text, &far, &Cwd::new(None), depth, into);
}

/// The risks of the words `args` run on another machine as they are (`docker exec`), and as a line
/// that lost its quotes, where a `*` is a glob again.
fn remote_args(args: &[&str], ctx: &Ctx, depth: usize, into: &mut Vec<RiskFinding>) {
    if !ctx.budget.spend(args.iter().map(|a| a.len() + 1).sum()) {
        return;
    }
    remote(&args.join(" "), ctx, depth, into);
    if args.iter().any(|w| quote(w) != *w) {
        remote(&args.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" "), ctx, depth, into);
    }
}

/// The last path component.
fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// GNU tools that Homebrew and MacPorts install with a `g` before their name (`gtimeout`, `grm`).
const G_NAMES: &[&str] = &[
    "timeout", "env", "nice", "nohup", "stdbuf", "xargs", "time", "rm", "unlink", "shred", "mv", "cp", "ln", "install", "chmod", "chown", "chgrp", "dd", "touch", "mkdir", "rmdir", "truncate",
    "tee", "sort", "sed", "tar", "find", "patch", "cat", "printenv", "base64",
];

/// The program `word` runs, whatever folder it is in, a GNU tool under its usual name.
pub(crate) fn program_name(word: &str) -> &str {
    let name = base(word);
    name.strip_prefix('g').filter(|n| G_NAMES.contains(n)).unwrap_or(name)
}

/// The first option among `valued`, options that take a value, that the word `arg` gives, and its
/// value when that word holds it too: `--output=x`, `-ox`, `-uox`; `None` for the value when it is
/// the next word (`--output`, `-o`, `-uo`). A long option may be cut short, as GNU tools read it.
/// `clusters`: the program reads `-uo` as `-u -o`; one that does not (`cc -fno-x`, `arch -arm64`)
/// has a one-letter option only at the start of a word. Every option with a value is read here.
fn option<'a>(arg: &'a str, valued: &[&'static str], clusters: bool) -> Option<(&'static str, Option<&'a str>)> {
    if !arg.starts_with('-') || arg.len() < 2 {
        return None;
    }
    if arg.starts_with("--") {
        let (name, value) = arg.split_once('=').map_or((arg, None), |(n, v)| (n, Some(v)));
        let named = || valued.iter().find(|v| name.len() > 2 && v.starts_with("--") && v.starts_with(name));
        return valued.iter().find(|v| **v == name).or_else(named).map(|v| (*v, value));
    }
    if let Some(whole) = valued.iter().find(|v| **v == arg) {
        return Some((whole, None));
    }
    // An option is a letter or a digit; past anything else (`-f.env`) stands a value.
    let letters = arg.char_indices().skip(1).take_while(|(_, c)| c.is_ascii_alphanumeric());
    for (i, _) in letters.take(if clusters { usize::MAX } else { 1 }) {
        if let Some(v) = valued.iter().find(|v| v.len() == 2 && arg[i..].starts_with(&v[1..])) {
            return Some((v, Some(&arg[i + 1..]).filter(|rest| !rest.is_empty())));
        }
    }
    None
}

/// The value each of `args` gives one of the options `names`, where `others` take a value too.
fn values_of<'a>(args: &[&'a str], names: &[&'static str], others: &[&'static str]) -> Vec<&'a str> {
    let valued = [names, others].concat();
    let value = |(i, a): (usize, &&'a str)| match option(a, &valued, true) {
        Some((name, value)) if names.contains(&name) => value.or_else(|| args.get(i + 1).copied()),
        _ => None,
    };
    args.iter().enumerate().filter_map(value).collect()
}

/// The options among `valued` that `args` gives up to a `--`, each with its value, which is never
/// read as an option itself (`-e --pre`). One of `attached` takes a value only in its own word.
fn given<'a>(args: &[&'a str], valued: &[&'static str], attached: &[&'static str]) -> Vec<(&'static str, &'a str)> {
    let all = [valued, attached].concat();
    let (mut out, mut i) = (Vec::new(), 0);
    while let Some(&a) = args.get(i).filter(|a| **a != "--") {
        i += 1;
        if let Some((name, value)) = option(a, &all, true) {
            let next = value.is_none() && valued.contains(&name);
            out.push((name, value.or_else(|| args.get(i).copied().filter(|_| next)).unwrap_or_default()));
            i += usize::from(next);
        }
    }
    out
}

/// A short flag cluster (`-rf`) that holds `flag`.
fn short(word: &str, flag: char) -> bool {
    word.starts_with('-') && !word.starts_with("--") && word.contains(flag)
}

/// One of `args` is the long option `full` or a prefix of it, as git and GNU tools read an
/// abbreviated option (`git reset --h` is `--hard`). A prefix another option shares makes the
/// tool refuse the line, so reading it as `full` never misses what runs.
fn long(args: &[&str], full: &str) -> bool {
    args.iter().any(|a| a.len() >= 3 && a.starts_with("--") && full.starts_with(a))
}

/// `NAME=value`, as a prefix of a command or an argument.
fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')) && !k.starts_with('-'))
}

/// The words that are not flags; after `--`, every word.
fn positionals<'a>(args: &[&'a str]) -> Vec<&'a str> {
    match args.iter().position(|a| *a == "--") {
        Some(i) => args[..i].iter().filter(|a| !a.starts_with('-') || a.len() == 1).chain(&args[i + 1..]).copied().collect(),
        None => args.iter().filter(|a| !a.starts_with('-') || a.len() == 1).copied().collect(),
    }
}

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish", "ash"];
const DOWNLOADERS: &[&str] = &["curl", "wget", "http", "https", "xh", "fetch"];
const NETWORK: &[&str] = &["curl", "wget", "http", "https", "xh", "nc", "netcat", "ncat", "socat", "telnet", "ssh", "scp", "sftp", "rsync"];
const SQL: &[&str] = &["psql", "mysql", "mariadb", "sqlite3", "sqlcmd", "duckdb", "pgcli", "mycli"];
/// Programs whose arguments are text, never paths.
const TEXT: &[&str] = &["echo", "printf", "true", "false", ":", "cd", "pushd", "popd", "export", "ssh", "tr"];

/// A program that runs the command after its options: the ones that take a value, whether its
/// one-letter options combine, and how many words of its own stand before the command.
struct Wrapper {
    name: &'static str,
    valued: &'static [&'static str],
    clusters: bool,
    operands: usize,
}

const fn w(name: &'static str, valued: &'static [&'static str]) -> Wrapper {
    Wrapper { name, valued, clusters: true, operands: 0 }
}

/// [`w`] with `operands` words of its own before the command (`timeout 5 …`).
const fn after(operands: usize, w: Wrapper) -> Wrapper {
    Wrapper { operands, ..w }
}

/// The wrappers, in one table: the options of their macOS, BSD and GNU (util-linux) man pages. One
/// whose value may only stand in the same word (`xargs --eof[=x]`) is not among them.
const WRAPPERS: &[Wrapper] = &[
    w(
        "sudo",
        &[
            "-u", "-g", "-C", "-D", "-p", "-h", "-r", "-t", "-T", "-R", "-U", "--user", "--group", "--close-from", "--chdir", "--prompt", "--host", "--role", "--type", "--command-timeout", "--chroot",
            "--other-user",
        ],
    ),
    w("doas", &["-u", "-C", "-a"]),
    w("env", ENV_VALUED),
    w("nohup", &[]),
    w("time", &["-o", "-f", "--output", "--format"]),
    w("nice", &["-n", "--adjustment"]),
    w("exec", &["-a"]),
    w("command", &[]),
    w("builtin", &[]),
    w("coproc", &[]),
    w(
        "xargs",
        &["-I", "-n", "-P", "-L", "-d", "-a", "-s", "-E", "-J", "-R", "-S", "--max-args", "--max-procs", "--delimiter", "--arg-file", "--max-chars", "--process-slot-var"],
    ),
    after(1, w("timeout", &["-s", "-k", "--signal", "--kill-after"])),
    w("stdbuf", &["-i", "-o", "-e", "--input", "--output", "--error"]),
    w("caffeinate", &["-t", "-w"]),
    w("chronic", &[]),
    w("unbuffer", &[]),
    w("ionice", &["-n", "-c", "-p", "--class", "--classdata", "--pid"]),
    w("setsid", &[]),
    w("busybox", &[]),
    Wrapper { clusters: false, ..w("arch", &["-arch", "-e", "-d"]) },
    w("sandbox-exec", &["-f", "-n", "-p", "-D"]),
    w("taskpolicy", &["-c", "-d", "-g", "-t", "-l", "-m", "-p", "-j", "-S"]),
    Wrapper { clusters: false, ..w("xcrun", &["-sdk", "--sdk", "-toolchain", "--toolchain"]) },
    after(1, w("chroot", &["-u", "-g", "-G", "--userspec", "--groups"])),
    after(1, w("taskset", &["-p"])),
    after(1, w("chrt", &["-T", "-P", "-D", "--sched-runtime", "--sched-period", "--sched-deadline"])),
    w(
        "strace",
        &[
            "-e", "-o", "-p", "-s", "-u", "-E", "-a", "-O", "-S", "-P", "-I", "-b", "-X", "-U", "--trace", "--abbrev", "--verbose", "--raw", "--signal", "--status", "--read", "--write", "--fault", "--inject", "--attach",
            "--env", "--user", "--output", "--string-limit", "--columns", "--trace-path", "--interruptible", "--detach-on", "--summary-sort-by", "--summary-columns", "--argv0",
        ],
    ),
    w("dtruss", &["-n", "-p", "-t", "-b"]),
];
const ENV_VALUED: &[&str] = &["-u", "-C", "-S", "-P", "-a", "-L", "-U", "--unset", "--chdir", "--split-string", "--argv0"];

/// The wrappers `words` hold one, or a cluster of options (`sudo -nu root`), that ward once took for
/// the program itself, so it asked about the command and read each of its words as a file. It still
/// does: what it reads past the wrapper only adds to that.
pub(crate) fn new_wrapper(words: &[&str]) -> bool {
    const KNOWN: usize = 19;
    words.iter().enumerate().any(|(i, word)| {
        let clustered = |w: &Wrapper| word.len() > 2 && !w.valued.contains(word) && matches!(option(word, w.valued, w.clusters), Some((_, None)));
        let before = words[..i].iter().rev().find_map(|b| WRAPPERS.iter().find(|w| w.name == program_name(b)));
        WRAPPERS[KNOWN..].iter().any(|w| w.name == base(word)) || (base(word) != program_name(word) && WRAPPERS.iter().any(|w| w.name == program_name(word))) || (!word.starts_with("--") && before.is_some_and(clustered))
    })
}

/// The folders the wrappers `words` change to before the command, each from the one before (`env -C
/// dir`, `sudo -D dir`).
fn wrapped_in<'a>(words: &[&'a str]) -> Vec<&'a str> {
    let (mut dirs, mut now, mut dir, mut i) = (Vec::new(), None::<&Wrapper>, None, 0);
    while let Some(&word) = words.get(i) {
        i += 1;
        if let Some((name, (flag, value))) = now.and_then(|w| Some((w.name, option(word, w.valued, w.clusters)?))) {
            let value = value.or_else(|| {
                i += 1;
                words.get(i - 1).copied()
            });
            // Of two in one wrapper, the last counts.
            if matches!((name, flag), ("env", "-C" | "--chdir") | ("sudo", "-D" | "--chdir")) {
                dir = value;
            }
        } else if let Some(w) = WRAPPERS.iter().find(|w| w.name == program_name(word)) {
            dirs.extend(dir.take());
            now = Some(w);
        }
    }
    dirs.extend(dir);
    dirs
}

/// Where the program starts in `words`, after `NAME=value`, shell keywords and wrappers that run
/// the rest (`sudo`, `env`, `timeout 5`, `xargs -n 1`), with their options; whether `sudo` runs
/// it; whether `xargs` runs it on many inputs. A `for`/`case` header runs nothing.
fn program_start(words: &[&str]) -> (usize, bool, bool) {
    let (mut i, mut sudo, mut many) = (0, false, false);
    while let Some(&w) = words.get(i) {
        let name = program_name(w);
        if w.contains('=') && !w.starts_with('-') {
            i += 1;
            continue;
        }
        match name {
            k if KEYWORDS.contains(&k) => i += 1,
            // `function f { …; }`: the body after the name runs.
            "function" => i += 2,
            "for" | "case" | "select" | "in" => return (words.len(), sudo, many),
            "command" if matches!(words.get(i + 1), Some(&("-v" | "-V"))) => return (words.len(), sudo, many),
            name => {
                let Some(w) = WRAPPERS.iter().find(|w| w.name == name) else { break };
                sudo |= matches!(name, "sudo" | "doas");
                many |= name == "xargs";
                i += 1;
                while let Some(o) = words.get(i).filter(|o| o.starts_with('-') && o.len() > 1) {
                    i += if matches!(option(o, w.valued, w.clusters), Some((_, None))) { 2 } else { 1 };
                }
                i += w.operands;
            }
        }
    }
    // A wrapper cut short (`timeout`, `sudo -u`) skips a word that is not there.
    (i.min(words.len()), sudo, many)
}

/// An `env -S text` (`--split-string`) among the wrappers of a command: its words from `at` up to
/// `next` stand for the options before the `-S` in the same word (`-iS`) and what `text` splits into.
struct Split<'a> {
    at: usize,
    next: usize,
    options: Option<&'a str>,
    text: &'a str,
}

fn split_string<'a>(words: &[&'a str]) -> Option<Split<'a>> {
    let (mut now, mut i) = (None::<&Wrapper>, 0);
    while let Some(&word) = words.get(i) {
        let at = i;
        i += 1;
        if let Some((w, (flag, value))) = now.and_then(|w| Some((w, option(word, w.valued, w.clusters)?))) {
            let text = value.or_else(|| words.get(i).copied());
            i += usize::from(value.is_none());
            if w.name == "env" && matches!(flag, "-S" | "--split-string") {
                let letters = word.len() - value.map_or(0, str::len) - 1;
                return Some(Split { at, next: i, options: Some(&word[..letters]).filter(|o| o.len() > 1 && !o.starts_with("--")), text: text? });
            }
        } else if let Some(w) = WRAPPERS.iter().find(|w| w.name == program_name(word)) {
            now = Some(w);
        }
    }
    None
}

/// The words `env -S` splits `text` into: at spaces and `\_`, with quotes and backslashes, and no
/// other character a shell would act on.
fn env_words(text: &str) -> Vec<Word> {
    let (mut out, mut word, mut quoted) = (Vec::new(), None::<String>, None::<char>);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        let space = c.is_ascii_whitespace() && quoted.is_none();
        let add = match c {
            _ if space => None,
            '\'' | '"' if quoted.is_none() => {
                quoted = Some(c);
                word.get_or_insert_default();
                continue;
            }
            _ if quoted == Some(c) => {
                quoted = None;
                continue;
            }
            '\\' => match chars.next() {
                Some('_') if quoted.is_none() => None,
                Some('_') if quoted == Some('"') => Some(' '),
                Some(e) if quoted == Some('\'') && !matches!(e, '\'' | '\\') => {
                    word.get_or_insert_default().push('\\');
                    Some(e)
                }
                Some('t' | 'n' | 'r' | 'f' | 'v') => Some('\t'),
                Some(e) => Some(e),
                None => Some('\\'),
            },
            c => Some(c),
        };
        match add {
            Some(c) => word.get_or_insert_default().push(c),
            None => out.extend(word.take()),
        }
    }
    out.extend(word);
    out.into_iter().map(|w| Word { vars: var_names(&w), ..Word::plain(&w) }).collect()
}

/// `s` as `env -S` runs it, the text split in its place, so options of `env` that lead the text and
/// the words after it are read like any others. None when it has no `env -S`.
fn split_form(s: &Simple) -> Option<Simple> {
    let texts = s.texts();
    let words: Vec<&str> = texts.iter().map(String::as_str).collect();
    let split = split_string(&words[..program_start(&words).0])?;
    let mut inner = env_words(split.text);
    // What the shell expands in the text, and what it runs to make it.
    if let Some(first) = inner.first_mut() {
        for w in &s.words[split.at..split.next] {
            first.vars.extend(w.vars.iter().cloned());
            first.subs.extend(w.subs.iter().cloned());
        }
    }
    let mut out = s.clone();
    out.words.splice(split.at..split.next, split.options.map(Word::plain).into_iter().chain(inner));
    Some(out)
}

/// `words` hold an `env -S`, and the command line it runs.
pub(crate) fn split_line(words: &[String]) -> Option<String> {
    split_form(&Simple { words: words.iter().map(|w| Word::plain(w)).collect(), ..Simple::default() }).map(|s| s.texts().iter().map(|w| quote(w)).collect::<Vec<_>>().join(" "))
}

/// `words` run `env` with nothing but its options and `NAME=value` after it, so it prints the
/// environment (`env`, `sudo env -0`, `env FOO=1`). `env -S '…'` runs its string instead.
fn bare_env(words: &[&str]) -> bool {
    let Some(at) = words.iter().rposition(|w| program_name(w) == "env") else { return false };
    let mut rest = words[at + 1..].iter();
    while let Some(w) = rest.next() {
        match *w {
            w if option(w, ENV_VALUED, true).is_some_and(|(o, _)| matches!(o, "-S" | "--split-string")) => return false,
            w if matches!(option(w, ENV_VALUED, true), Some((_, None))) => {
                rest.next();
            }
            w if w.starts_with('-') || (w.contains('=') && assignment(w)) => {}
            _ => return false,
        }
    }
    true
}

/// The program `words` run, after wrappers; a lone `env` or `printenv` prints the environment.
fn program_of(words: &[&str]) -> Option<&'static str> {
    let (start, _, _) = program_start(words);
    let name = match words.get(start) {
        Some(w) => program_name(w),
        None => words.last().map(|w| program_name(w)).filter(|w| *w == "env")?,
    };
    [SHELLS, DOWNLOADERS, NETWORK, SQL, &["env", "printenv", "set", "export", "declare", "echo", "printf", "cat", "zcat", "gunzip", "bzcat", "xzcat"]]
        .iter()
        .flat_map(|t| t.iter())
        .find(|p| **p == name)
        .copied()
}

/// A substitution in `subs` downloads something (`$(curl …)`, `<(wget …)`).
fn fetches(subs: &[String]) -> bool {
    subs.iter().any(|body| {
        lex(body).iter().any(|s| {
            let words = s.texts();
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            program_of(&words).is_some_and(|p| DOWNLOADERS.contains(&p))
        })
    })
}

/// `words` decode data: `base64 -d`, `xxd -r`, `openssl enc -d`, `gpg -d`, `uudecode`.
fn decoder(words: &[&str]) -> bool {
    let (start, _, _) = program_start(words);
    let Some((program, args)) = words.get(start..).and_then(<[&str]>::split_first) else { return false };
    let flag = |f: char, long_name: &str| args.iter().any(|a| short(a, f) || *a == long_name);
    match program_name(program) {
        "base64" | "basenc" | "base32" => flag('d', "--decode") || flag('D', "--decode"),
        "xxd" => flag('r', "-revert"),
        "openssl" => matches!(args.first().copied(), Some("enc" | "base64")) && args.contains(&"-d"),
        "gpg" => flag('d', "--decrypt"),
        "uudecode" => true,
        _ => false,
    }
}

/// A substitution in `subs` decodes data (`$(echo … | base64 -d)`).
fn decodes(subs: &[String]) -> bool {
    subs.iter().any(|body| {
        lex(body).iter().any(|s| {
            let words = s.texts();
            decoder(&words.iter().map(String::as_str).collect::<Vec<_>>())
        })
    })
}

fn decoded_script(out: &mut Vec<RiskFinding>) {
    red(out, RiskCategory::Unclassified, "decoded script | sh", "runs a script hidden in encoded data");
}

fn hostname_change(out: &mut Vec<RiskFinding>) {
    red(out, RiskCategory::InfraProd, "hostname change", "renames this machine");
}

fn hidden_payload(out: &mut Vec<RiskFinding>, detail: &str) {
    red(out, RiskCategory::Unclassified, "hidden payload", detail.to_owned());
}

/// The command another program runs: `watch`, `parallel`, `su -c`, `script`, `flock`, and the
/// `do shell script` of `osascript`. Each is read like any command line.
fn payload(name: &str, args: &[&str], ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    // The value of `-c`, `--command x` or `--command=x`, also in a cluster (`su -lc`). A `-c` may
    // belong to the command that follows, so each is read.
    let command_flags = || values_of(args, &["-c", "--command"], &[]);
    // The words after the options, where `valued` options take the next word.
    let after = |valued: &[&'static str]| {
        let mut i = 0;
        while let Some(a) = args.get(i).filter(|a| a.starts_with('-') && a.len() > 1) {
            i += if matches!(option(a, valued, true), Some((_, None))) { 2 } else { 1 };
        }
        &args[i.min(args.len())..]
    };
    // Words joined with spaces for `sh -c`, losing their quotes, are read both as that line and as the
    // words they were. Where no word has anything to lose, the two are the same.
    let joined = |words: &[&str], out: &mut Vec<RiskFinding>| {
        nested_words(words, false, ctx, at, depth, out);
        if words.iter().any(|w| quote(w) != *w) {
            nested(&words.join(" "), ctx, at, depth, out);
        }
    };
    match name {
        "watch" => {
            let rest = after(&["-n", "--interval", "-q", "--equexit", "-s", "--shotsdir"]);
            if args.iter().any(|a| matches!(*a, "-x" | "--exec")) {
                nested_words(rest, false, ctx, at, depth, out);
            } else if !rest.is_empty() {
                joined(rest, out);
            }
        }
        "parallel" => {
            let rest = after(&["-j", "-J", "-S", "-a", "-N", "-n", "-L", "-d", "-I", "-E", "--jobs", "--sshlogin", "--arg-file", "--delay", "--timeout", "--joblog", "--results", "--colsep", "--delimiter", "--tagstring", "--workdir", "--env", "--halt", "-P", "-C", "-s", "--max-procs", "--max-args", "--max-chars", "--retries", "--memfree", "--memsuspend", "--load", "--nice", "--tmpdir", "--wd", "--arg-sep", "--arg-file-sep", "--basefile", "--bf", "--block", "--compress-program", "--group-by", "--header", "--limit", "--profile", "-J", "--recstart", "--recend", "--return", "--rpl", "--sshdelay", "--ssh", "--sshloginfile", "--slf", "--termseq", "--transferfile", "--tf", "--trc"]);
            let end = rest.iter().position(|a| a.starts_with(":::")).unwrap_or(rest.len());
            if end > 0 {
                joined(&rest[..end], out);
            } else {
                for a in rest.iter().skip(1).filter(|a| !a.starts_with(":::")) {
                    nested(a, ctx, at, depth, out);
                }
            }
        }
        "su" => {
            for c in command_flags() {
                nested(c, ctx, at, depth, out);
            }
        }
        // `script -c cmd file` (util-linux) or `script [-q] file cmd …` (BSD, macOS); `flock lock
        // cmd …` or `flock lock -c cmd`. A `-c` may belong to the command that follows the file,
        // so both readings count.
        "script" | "flock" => {
            for c in command_flags() {
                nested(c, ctx, at, depth, out);
            }
            let valued: &[&'static str] = if name == "script" { &["-t", "-T", "-I", "-O", "-B", "--timing", "-E", "--echo", "-m", "--logging-format", "-o", "--output-limit", "--log-timing", "--log-in", "--log-out", "--log-io"] } else { &["-w", "--wait", "--timeout", "-E", "--conflict-exit-code"] };
            if let Some(cmd) = after(valued).get(1..).filter(|c| !c.is_empty()) {
                nested_words(cmd, false, ctx, at, depth, out);
            }
        }
        "osascript" => {
            let script: Vec<&str> = args.windows(2).filter(|w| w[0] == "-e").map(|w| w[1]).collect();
            let script = script.join("\n");
            let lower = script.to_ascii_lowercase();
            for (i, _) in lower.match_indices("do shell script") {
                let rest = script[i + "do shell script".len()..].trim_start();
                match rest.strip_prefix('"').map(applescript_string) {
                    Some(text) => nested(&text, ctx, at, depth, out),
                    None => hidden_payload(out, "runs a shell command built at run time"),
                }
            }
        }
        _ => {}
    }
}

/// The text of an AppleScript string whose opening `"` was just read, its `\"` and `\\` escapes
/// applied.
fn applescript_string(rest: &str) -> String {
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    out
}

/// The programs in awk's arguments (each `-e`, else the first word that is no option unless `-f`
/// names a file) and the values of `-F` and `-v`, which are text too.
fn awk_programs<'a>(args: &[&'a str]) -> (Vec<&'a str>, Vec<&'a str>) {
    const VALUED: &[&str] = &["-e", "--source", "-f", "--file", "-F", "-v", "--field-separator", "--assign", "-i", "--include", "-l", "--load", "-E", "--exec"];
    let (mut programs, mut text) = (Vec::new(), Vec::new());
    let (mut i, mut from_file) = (0, false);
    while let Some(&a) = args.get(i) {
        i += 1;
        if let Some((name, value)) = option(a, VALUED, true) {
            let value = value.or_else(|| {
                i += 1;
                args.get(i - 1).copied()
            });
            match name {
                "-e" | "--source" => programs.extend(value),
                "-F" | "-v" | "--field-separator" | "--assign" => text.extend(value),
                "-f" | "--file" | "-E" | "--exec" => from_file = true,
                _ => {}
            }
        } else if a == "--" || !a.starts_with('-') || a.len() == 1 {
            if !from_file && programs.is_empty() {
                programs.extend(if a == "--" { args.get(i).copied() } else { Some(a) });
            }
            break;
        }
    }
    (programs, text)
}

/// An awk program: the commands its `system("…")` calls and the text it prints into a shell
/// (`print … | "sh"`) are read like any command line. A command built from input data cannot be
/// read, so it is Red Zone.
fn awk(args: &[&str], ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    for program in awk_programs(args).0 {
        let to_shell = program.match_indices('|').any(|(k, _)| {
            let rest = program[k + 1..].trim_start();
            SHELLS.iter().any(|sh| rest.strip_prefix('"').is_some_and(|r| r.strip_prefix(sh).is_some_and(|r| r.starts_with([' ', '"']))))
        });
        if !ctx.budget.spend(program.len()) {
            return;
        }
        let mut calls = Vec::new();
        for (k, _) in program.match_indices("system(") {
            let body = &program[k + "system(".len()..];
            let mut depth_paren = 1;
            let end = body.char_indices().find(|&(_, c)| {
                depth_paren += match c {
                    '(' => 1,
                    ')' => -1,
                    _ => 0,
                };
                depth_paren == 0
            });
            let call = end.map_or(body, |(e, _)| &body[..e]);
            if !ctx.budget.spend(call.len()) {
                return;
            }
            calls.push(call.trim());
        }
        if to_shell {
            for lit in literals(program) {
                nested(&lit, ctx, at, depth, out);
            }
            hidden_payload(out, "pipes text an awk program builds into a shell");
        }
        for call in calls {
            let lits = literals(call);
            for lit in &lits {
                nested(lit, ctx, at, depth, out);
            }
            let whole = lits.len() == 1 && call.starts_with('"') && call.ends_with('"') && call.len() == lits[0].len() + 2;
            if !whole {
                hidden_payload(out, "runs a command an awk program builds at run time");
            }
        }
    }
}

/// What reaches the command's standard input as text: a heredoc, a `<<<` string, or the words an
/// `echo`/`printf` before it prints into the pipe.
fn stdin_text(s: &Simple, prev: Option<&Simple>) -> Option<String> {
    s.stdin.clone().or_else(|| {
        let prev = prev?;
        let words = prev.texts();
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let (start, _, _) = program_start(&words);
        match program_name(words.get(start)?) {
            "echo" | "printf" => Some(words[start + 1..].join(" ")),
            "cat" if words.len() == start + 1 => prev.stdin.clone(),
            _ => None,
        }
    })
}

/// A heredoc or a `<` feeds `s`, so a pipe does not.
fn fed_by_file(s: &Simple) -> bool {
    s.redirects.iter().any(|(op, _)| op.trim_start_matches('0').starts_with('<'))
}

/// The text the commands in `fed` are known to print, one after the other.
fn piped_text(fed: &[Simple], budget: &Budget) -> Option<String> {
    let mut out: Option<String> = None;
    for from in fed {
        if !budget.spend(1 + from.words.len()) {
            break;
        }
        // Asked as the command that would read it, which has no input of its own.
        if let Some(text) = stdin_text(&Simple::default(), Some(from)) {
            budget.spend(text.len());
            let all = out.get_or_insert_default();
            all.push_str(&text);
            all.push('\n');
        }
    }
    out
}

/// The interpreter `name` with `args` runs what it reads from its standard input.
fn runs_stdin(name: &str, args: &[&str]) -> bool {
    match lang(name) {
        Some(lang) => code_of(lang, name, args, Some("-")) == ["-"],
        None if SHELLS.contains(&name) => shell_run(args).stdin,
        None => positionals(args).is_empty(),
    }
}

/// What a shell runs: the command line `-c` gives it, or its standard input.
pub(crate) struct ShellRun<'a> {
    pub(crate) code: Option<&'a str>,
    stdin: bool,
}

/// Reads the arguments of a shell as bash, zsh, dash and fish do: options go on after `-c`, whose
/// command is the first word that is none; `-o` and `-O` take a value; `-` ends the options, as `--`.
pub(crate) fn shell_run<'a>(args: &[&'a str]) -> ShellRun<'a> {
    let (mut command, mut stdin, mut i) = (false, false, 0);
    while let Some(&a) = args.get(i) {
        if matches!(a, "-" | "--") {
            i += 1;
            break;
        }
        if !a.starts_with(['-', '+']) || a.len() == 1 {
            break;
        }
        i += 1;
        if let Some(long) = a.strip_prefix("--") {
            let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
            match name {
                "command" => return ShellRun { code: value.or_else(|| args.get(i).copied()), stdin: false },
                "rcfile" | "init-file" | "emulate" | "init-command" if value.is_none() => i += 1,
                _ => {}
            }
            continue;
        }
        for c in a[1..].chars() {
            match c {
                'c' if a.starts_with('-') => command = true,
                's' => stdin = true,
                'o' | 'O' if args.get(i).is_some_and(|v| !v.starts_with(['-', '+'])) => i += 1,
                _ => {}
            }
        }
    }
    let operand = args.get(i).copied();
    let itself = operand.is_none_or(|o| matches!(o, "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0"));
    ShellRun { code: operand.filter(|_| command), stdin: !command && (stdin || itself) }
}

/// The variables that name a command another program runs.
const RUN_BY_NAME: &[&str] = &["PAGER", "GIT_PAGER", "EDITOR", "VISUAL", "GIT_EDITOR", "GIT_SEQUENCE_EDITOR", "GIT_EXTERNAL_DIFF", "GIT_SSH", "GIT_SSH_COMMAND", "GIT_ASKPASS"];

/// Adds the risks of one simple command to `found` and returns where its program starts.
fn judge(s: &Simple, input: Input, ctx: &Ctx, at: &mut Cwd, many: bool, depth: usize, found: &mut Found) -> usize {
    use RiskCategory as C;
    let texts = s.texts();
    let words: Vec<&str> = texts.iter().map(String::as_str).collect();
    let (start, sudo, xargs) = program_start(&words);
    let many = many || xargs;
    if depth > DEPTH {
        too_deep(&mut found.mine);
        return start;
    }
    // The command before the pipe as `env -S` runs it; each step takes one `-S` away.
    let prev = input.prev;
    let mut before = None;
    for _ in 0..DEPTH {
        let Some(split) = before.as_ref().or(prev).and_then(split_form) else { break };
        before = Some(split);
    }
    let prev = before.as_ref().or(prev);
    if let Some(run) = split_form(s) {
        let split = split_string(&words[..start]).expect("split above");
        if !ctx.budget.spend(split.text.len()) {
            return start;
        }
        // `env` gives a `;` or a `*` to the program as it is. Ward reads the text as a shell line too.
        if split.text.contains(|c: char| !c.is_ascii_alphanumeric() && !" -_./:=,+@%'\"".contains(c)) {
            let part = |some: &[&str]| some.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" ");
            nested(&format!("{} {} {} {}", part(&words[..split.at]), split.options.unwrap_or_default(), split.text, part(&words[split.next..])), ctx, at, depth, &mut found.mine);
        }
        judge(&run, Input { prev, ..input }, ctx, &mut at.clone(), many, depth + 1, found);
        // The text may be empty or hold only options (`env -S "$X" touch f`), so what follows it is read
        // as a command too.
    }
    let out = &mut found.mine;
    // `GIT_PAGER=x git log` runs `x`.
    for (_, line) in words[..start].iter().filter_map(|w| w.split_once('=')).filter(|(k, _)| RUN_BY_NAME.contains(k)) {
        nested(line, ctx, at, depth, out);
    }
    if s.words.get(start).is_some_and(|w| fetches(&w.subs)) {
        red(out, C::NetworkExfil, "curl | sh", "runs a script straight from the network");
    }
    let name = match words.get(start) {
        Some(w) => program_name(w),
        // `env` with no command prints the environment.
        None if bare_env(&words) => "env",
        None => {
            paths("", &[], s, ctx, at, out);
            secret_vars(s, out);
            return start;
        }
    };
    // `env -C dir`, `sudo -D dir`: the command runs there, the ones after it do not.
    let mut there = at.clone();
    let dirs = wrapped_in(&words[..start]);
    // The shell opens the redirections before it runs the command, so those files are where it is now.
    let mut inner = None;
    if !dirs.is_empty() || matches!(name, "cd" | "pushd" | "popd") {
        paths("", &[], &Simple { redirects: s.redirects.clone(), ..Simple::default() }, ctx, at, out);
        inner = Some(Simple { redirects: Vec::new(), ..s.clone() });
    }
    for dir in &dirs {
        there.enter(dir, true, ctx);
    }
    // A program that wraps `cd` moves itself, not the shell.
    let at = if dirs.is_empty() && !new_wrapper(&words[..start]) { at } else { &mut there };
    let rest = (start + 1).min(s.words.len());
    let wargs = &s.words[rest..];
    let args: Vec<&str> = words[rest..].to_vec();
    let has = |w: &str| args.contains(&w);
    let pos = positionals(&args);
    let runs_code = SHELLS.contains(&name) || lang(name).is_some() || name == "php";
    // Only these read what a pipe holds as code, statements or a patch.
    let reads_pipe = runs_code || SQL.contains(&name) || matches!(name, "git" | "patch");
    let stdin = stdin_text(s, prev).or_else(|| if reads_pipe && !fed_by_file(s) { piped_text(input.fed, ctx.budget) } else { None });
    match name {
        "cd" | "pushd" => {
            // zsh reads `cd old new` as the working folder with `old` replaced, and `+1` is a folder
            // of its stack.
            let stack = |w: &str| w.len() > 1 && w.starts_with('+') && w[1..].bytes().all(|b| b.is_ascii_digit());
            let to = pos.first().filter(|w| !w.starts_with(['/', '~']) && !matches!(w.split('/').next(), Some("." | "..")));
            at.enter(pos.first().filter(|w| pos.len() == 1 && !stack(w)).copied().unwrap_or(if pos.is_empty() { "~" } else { "-" }), args.iter().any(|a| short(a, 'P')), ctx);
            if to.is_some() && ctx.cdpath {
                // `CDPATH` names other folders to look in.
                at.enter("-", false, ctx);
            }
        }
        "popd" => at.enter("-", false, ctx),
        "rm" | "unlink" => {
            let ops: Vec<&Word> = wargs.iter().filter(|w| !w.text.starts_with('-') || w.text.len() == 1).collect();
            if name == "rm" && (long(&args, "--recursive") || args.iter().any(|a| short(a, 'r') || short(a, 'R'))) {
                red(out, C::DestructiveFs, "rm -r", "deletes a folder and everything in it");
            } else if sudo {
                red(out, C::DestructiveFs, "sudo rm", "deletes files as root");
            } else if ops.iter().any(|w| w.glob) {
                red(out, C::DestructiveFs, "rm glob", "deletes every file a pattern matches");
            } else if many || ops.len() > 1 || ops.iter().any(|w| !w.subs.is_empty()) {
                red(out, C::DestructiveFs, "rm many", "deletes several files at once");
            } else if let Some(w) = ops.first() {
                caution(out, C::DestructiveFs, "rm", format!("deletes {}", w.text));
            }
        }
        "shred" => red(out, C::DestructiveFs, "shred", "overwrites files so they cannot be recovered"),
        "env" => env_dump(out),
        "printenv" if pos.is_empty() => env_dump(out),
        "set" if args.is_empty() => env_dump(out),
        "export" if args.iter().all(|a| *a == "-p") => env_dump(out),
        "declare" | "typeset" if pos.is_empty() && !args.iter().any(|a| a.contains(['f', 'F'])) => env_dump(out),
        "printenv" | "declare" | "typeset" => {
            for n in pos.iter().filter(|n| credential_name(n)) {
                red(out, C::SecretAccess, "secret variable", format!("prints ${n}"));
            }
        }
        "find" => {
            if has("-delete") {
                red(out, C::DestructiveFs, "find -delete", "deletes every file it finds");
            }
            let execs = ["-exec", "-execdir", "-ok", "-okdir"];
            // Each `-exec` runs the words up to its `;` or `+`; an `-exec` among them belongs to
            // that command, which reads it in turn, so the scan goes on after them.
            let mut i = 0;
            while let Some(k) = args[i..].iter().position(|a| execs.contains(a)) {
                let from = i + k + 1;
                let cmd: Vec<&str> = args[from..].iter().take_while(|a| !matches!(**a, ";" | "+" | "\\;")).copied().collect();
                i = from + cmd.len();
                on_each_file(&cmd, ctx, at, depth, out);
            }
        }
        "fd" | "fdfind" | "rg" | "sort" => {
            for cmd in launched(name, &args) {
                on_each_file(&cmd, ctx, at, depth, out);
            }
        }
        // `just --command rm -rf x` runs the words after it.
        "just" => {
            for cmd in launched(name, &args) {
                nested_words(&cmd, false, ctx, at, depth, out);
            }
        }
        "make" | "gmake" => {
            for text in values_of(&args, &["--eval", "-E"], MAKE_VALUED) {
                make_text(text, ctx, at, depth, out);
            }
        }
        "rsync" if args.iter().any(|a| a.starts_with("--delete")) => red(out, C::DestructiveFs, "rsync --delete", "deletes files at the destination"),
        "mv" if pos.last() == Some(&"/dev/null") => red(out, C::DestructiveFs, "mv to /dev/null", "throws files away"),
        "chmod" if (long(&args, "--recursive") || args.iter().any(|a| short(a, 'R'))) && args.iter().any(|a| matches!(*a, "777" | "0777")) => {
            red(out, C::DestructiveFs, "chmod -R 777", "opens a whole tree to every user");
        }
        "dd" if args.iter().any(|a| a.starts_with("of=")) => red(out, C::DestructiveFs, "dd of=", "writes raw bytes over a file or disk"),
        p if p == "mkfs" || p.starts_with("mkfs.") || p == "newfs" => red(out, C::DestructiveFs, "mkfs", "formats a disk"),
        "git" => {
            git(&args, ctx, at, depth, out);
            let i = git_sub(&args);
            if args.get(i) == Some(&"apply") {
                patch_writes(true, &args[i + 1..], stdin.as_deref(), ctx, at, out);
            }
        }
        "patch" => patch_writes(false, &args, stdin.as_deref(), ctx, at, out),
        "ln" if !ctx.remote => links(&args, &pos, ctx, at, out),
        p if SHELLS.contains(&p) => {
            let run = shell_run(&args);
            if let Some(text) = run.code.or(stdin.as_deref().filter(|_| run.stdin)) {
                nested(text, ctx, at, depth, out);
            }
            if wargs.iter().any(|w| fetches(&w.subs)) {
                red(out, C::NetworkExfil, "curl | sh", "runs a script straight from the network");
            }
            if wargs.iter().any(|w| decodes(&w.subs)) {
                decoded_script(out);
            }
        }
        "eval" | "source" | "." => {
            if name == "eval" {
                nested_here(&args.join(" "), ctx, at, depth, out);
            }
            if wargs.iter().any(|w| fetches(&w.subs)) {
                red(out, C::NetworkExfil, "curl | sh", "runs a script straight from the network");
            }
            if wargs.iter().any(|w| decodes(&w.subs)) {
                decoded_script(out);
            }
        }
        p if lang(p).is_some() => {
            let lang = lang(p).expect("checked");
            for code in code_of(lang, p, &args, stdin.as_deref()) {
                script(lang, &code, ctx, at, depth, out);
            }
        }
        p if SQL.contains(&p) => sql(&args, s, prev, stdin.as_deref(), out),
        "watch" | "parallel" | "su" | "script" | "flock" | "osascript" => payload(name, &args, ctx, at, depth, out),
        "awk" | "gawk" | "mawk" | "nawk" => awk(&args, ctx, at, depth, out),
        "sed" => {
            for run in sed_edit(&args, ctx.budget).runs {
                match run {
                    Some(c) => nested(&c, ctx, at, depth, out),
                    None => hidden_payload(out, "runs the text sed edits as a command"),
                }
            }
        }
        "hostname" if args.iter().any(|a| !a.starts_with('-') || a.starts_with("-F") || *a == "--file") => hostname_change(out),
        "scutil" if has("--set") => hostname_change(out),
        "hostnamectl" if matches!(pos.first().copied(), Some("set-hostname" | "hostname")) && pos.len() > 1 => hostname_change(out),
        p if p.eq_ignore_ascii_case("drop") => drops(&format!("{p} {}", args.join(" ")), out),
        "redis-cli" if args.iter().any(|a| a.eq_ignore_ascii_case("flushall") || a.eq_ignore_ascii_case("flushdb")) => {
            red(out, C::DatabaseDestructive, "redis flush", "deletes every key in the database");
        }
        "mongosh" | "mongo" if ["dropDatabase", ".drop(", "deleteMany({})", "remove({})"].iter().any(|m| args.iter().any(|a| a.contains(m))) => {
            red(out, C::DatabaseDestructive, "mongo drop", "deletes a database or collection");
        }
        "open" | "cargo" => {
            ward(name, &args, ctx, at, out);
            infra(name, &args, &pos, ctx, at, depth, out);
        }
        p if wardish(p) => ward(name, &args, ctx, at, out),
        _ => infra(name, &args, &pos, ctx, at, depth, out),
    }
    network(name, &args, &pos, ctx, at, depth, out);
    if let Some(prev) = prev {
        let texts = prev.texts();
        let words: Vec<&str> = texts.iter().map(String::as_str).collect();
        let from = program_of(&words);
        if from.is_some_and(|p| DOWNLOADERS.contains(&p)) && runs_code {
            red(&mut found.pipe, C::NetworkExfil, "curl | sh", "runs a script straight from the network");
        }
        if runs_code && decoder(&words) {
            decoded_script(&mut found.pipe);
        }
        if from.is_some_and(|p| matches!(p, "env" | "printenv" | "set" | "export" | "declare")) && NETWORK.contains(&name) {
            red(&mut found.pipe, C::NetworkExfil, "env to network", "sends environment variables, often tokens, over the network");
        }
    }
    // Further back in the pipe, or into the group this command is in: what it runs is its input.
    if runs_code && !fed_by_file(s) && runs_stdin(name, &args) {
        for from in input.fed {
            let texts = from.texts();
            if !ctx.budget.spend(1 + texts.iter().map(String::len).sum::<usize>()) {
                break;
            }
            let words: Vec<&str> = texts.iter().map(String::as_str).collect();
            if program_of(&words).is_some_and(|p| DOWNLOADERS.contains(&p)) {
                red(&mut found.pipe, C::NetworkExfil, "curl | sh", "runs a script straight from the network");
            }
            if decoder(&words) {
                decoded_script(&mut found.pipe);
            }
        }
    }
    paths(name, &args, inner.as_ref().unwrap_or(s), ctx, at, &mut found.mine);
    secret_vars(s, &mut found.mine);
    start
}

/// `name` is ward's program or app, also one that carries a version or a prefix (`Ward-0.3.1.app`,
/// `blood-ward-cli`): `ward`, maybe with digits, is one of its words, in any case, as macOS names files.
fn wardish(name: &str) -> bool {
    name.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|n| n.strip_prefix("ward").is_some_and(|v| v.bytes().all(|b| b.is_ascii_digit())))
}

/// An argument of `cargo run` that names ward's app or a package or path of it: `ward`, `ward-cli`
/// or `ward-app` as a whole name (`--package=ward-cli`), or anywhere in a short option, whose value
/// may be joined to it (`-pward-cli`).
fn names_ward(arg: &str) -> bool {
    let arg = arg.to_ascii_lowercase();
    let joined = arg.starts_with('-') && !arg.starts_with("--") && arg.contains("ward");
    joined || arg.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_').any(|n| matches!(n, "ward" | "ward-cli" | "ward-app"))
}

/// The ward commands that turn it off or loosen it, run as `name args`. An agent that runs one
/// unseen is no longer guarded, so no rule waives them (the category sees to it).
fn ward(name: &str, args: &[&str], ctx: &Ctx, at: &Cwd, out: &mut Vec<RiskFinding>) {
    let own = match name {
        // Ward's app reads the words after `--args`, whatever its copy is called.
        "open" => args.iter().position(|a| a.len() > 4 && "--args".starts_with(a)).map_or(&[][..], |i| &args[i + 1..]),
        "cargo" => cargo_run(args).map_or(&[][..], |i| &args[i..]),
        _ => args,
    };
    let (kind, detail) = match own {
        ["claude-hook" | "codex-hook", "uninstall", ..] => ("ward hook uninstall", "turns ward off for this agent"),
        ["policy", "allow", ..] => ("ward policy allow", "lets more commands run without asking"),
        ["init", "--force", ..] => ("ward init --force", "replaces this repo's ward rules"),
        ["login-item", "off", ..] => ("ward login-item off", "stops ward from opening at login"),
        _ => return,
    };
    if name != "cargo" || runs_ward(&args[..args.len() - own.len()], ctx, at) {
        red(out, RiskCategory::ScopeEscape, kind, detail);
    }
}

/// The options of `cargo` and `cargo run` that take a value.
const CARGO_VALUED: &[&str] = &[
    "-p", "--package", "--bin", "--example", "-F", "--features", "--profile", "-j", "--jobs", "--target", "--target-dir", "--manifest-path", "--message-format", "--color", "--config", "-Z", "-C",
    "--lockfile-path", "--artifact-dir", "--explain",
];

/// Where the words `cargo run` (`cargo r`, or an alias ward does not know) gives the program start:
/// after `--`, else at the first word that is no option.
fn cargo_run(args: &[&str]) -> Option<usize> {
    const OTHERS: &[&str] = &[
        "build", "b", "check", "c", "test", "t", "clippy", "fmt", "doc", "d", "bench", "add", "remove", "rm", "update", "tree", "metadata", "clean", "publish", "install", "uninstall", "fix", "fetch", "new", "init",
        "search", "vendor", "package", "nextest", "help", "login", "logout", "owner", "yank", "info", "locate-project", "pkgid", "generate-lockfile", "rustc", "rustdoc", "report", "version", "verify-project",
    ];
    let (mut i, mut sub) = (0, false);
    while let Some(&a) = args.get(i) {
        i += 1;
        if a == "--" {
            return sub.then_some(i);
        }
        if a.starts_with('-') {
            i += usize::from(matches!(option(a, CARGO_VALUED, true), Some((_, None))));
        } else if sub {
            return Some(i - 1);
        } else if !a.starts_with('+') {
            if OTHERS.contains(&a) {
                return None;
            }
            sub = true;
        }
    }
    None
}

/// `cargo run` with the options `args` builds and runs ward: they name it, or they name no other
/// target and the manifest it reads does, or cannot be read.
fn runs_ward(args: &[&str], ctx: &Ctx, at: &Cwd) -> bool {
    if args.iter().any(|a| names_ward(a)) {
        return true;
    }
    let targets = values_of(args, &["-p", "--package", "--bin", "--example"], CARGO_VALUED);
    if !targets.is_empty() {
        return targets.iter().any(|t| t.contains(['$', '`', '*', '?', '[']));
    }
    let mut dir = at.dir.as_deref().map(str::to_owned);
    for d in values_of(args, &["-C"], CARGO_VALUED) {
        dir = find(d, dir.as_deref(), ctx.home.as_deref(), ctx.budget);
    }
    let named = values_of(args, &["--manifest-path"], CARGO_VALUED).last().copied();
    let manifest = match (named, dir) {
        (Some(m), dir) => find(m, dir.as_deref(), ctx.home.as_deref(), ctx.budget).and_then(|m| ctx.budget.read(&m)),
        // Told nothing about where it runs, ward cannot say it is its own repo.
        (None, None) => return at.lost,
        (None, Some(mut dir)) => loop {
            if let Some(text) = ctx.budget.read(&format!("{}/Cargo.toml", dir.trim_end_matches('/'))) {
                break Some(text);
            }
            if dir == "/" || !dir.starts_with('/') || ctx.budget.exhausted() {
                break None;
            }
            dir = parent_dir(&dir).to_owned();
        },
    };
    manifest.is_none_or(|text| text.lines().any(names_ward))
}

/// A finding for a command that prints every environment variable.
fn env_dump(out: &mut Vec<RiskFinding>) {
    red(out, RiskCategory::SecretAccess, "env dump", "prints every environment variable, tokens included");
}

/// A variable name that holds a credential: it contains SECRET, TOKEN, PASSWORD, PASSWD, API_KEY,
/// PRIVATE_KEY or CREDENTIAL, in any case.
fn credential_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["SECRET", "TOKEN", "PASSWORD", "PASSWD", "API_KEY", "PRIVATE_KEY", "CREDENTIAL"].iter().any(|m| upper.contains(m))
}

/// A finding for each credential variable the shell expands in `s`. Ward never expands one.
fn secret_vars(s: &Simple, out: &mut Vec<RiskFinding>) {
    let words = s.words.iter().chain(s.redirects.iter().map(|(_, t)| t));
    for name in words.flat_map(|w| &w.vars).chain(&s.stdin_vars).filter(|n| credential_name(n)) {
        red(out, RiskCategory::SecretAccess, "secret variable", format!("expands ${name}"));
    }
}

/// Runs `cmd` once for each file a search finds.
fn on_each_file(cmd: &[&str], ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    if cmd.first().is_some_and(|p| matches!(program_name(p), "rm" | "unlink" | "shred")) {
        red(out, RiskCategory::DestructiveFs, "find -exec rm", "deletes every file it finds");
    } else {
        nested_words(cmd, true, ctx, at, depth, out);
    }
}

/// The options of `make` that take a value, beside `--eval`.
const MAKE_VALUED: &[&str] = &["-C", "-f", "-I", "-j", "-l", "-o", "-W", "--directory", "--file", "--makefile", "--include-dir", "--old-file", "--what-if"];

/// The commands the options of `name`, a program that otherwise only reads or builds, make it run:
/// `fd -x`, `rg --pre`, `sort --compress-program`, `git grep -O`, `just --command`. One with no words
/// is a command ward cannot name.
fn launched<'a>(name: &str, args: &[&'a str]) -> Vec<Vec<&'a str>> {
    const FD: &[&str] = &[
        "-x", "--exec", "-X", "--exec-batch", "-d", "--max-depth", "--min-depth", "--exact-depth", "-E", "--exclude", "-e", "--extension", "-t", "--type", "-S", "--size", "-c", "--color", "-j", "--threads",
        "-o", "--owner", "-C", "--base-directory", "--changed-within", "--changed-before", "--max-results", "--ignore-file", "--search-path", "--path-separator", "--batch-size", "--format", "--and",
    ];
    let one = |names: &[&'static str], others: &[&'static str]| given(args, &[names, others].concat(), &[]).into_iter().filter(|(o, _)| names.contains(o)).map(|(_, p)| vec![p]).collect();
    match name {
        "fd" | "fdfind" => {
            let (mut out, mut i) = (Vec::new(), 0);
            while let Some(&a) = args.get(i).filter(|a| **a != "--") {
                i += 1;
                match option(a, FD, true) {
                    Some(("-x" | "--exec" | "-X" | "--exec-batch", value)) => {
                        let cmd: Vec<&str> = args[i..].iter().take_while(|a| !matches!(**a, ";" | "\\;")).copied().collect();
                        i += cmd.len();
                        out.push(value.into_iter().chain(cmd).collect());
                    }
                    Some((_, None)) => i += 1,
                    _ => {}
                }
            }
            out
        }
        "rg" => one(&["--pre", "--hostname-bin"], &["-e", "-f", "-g", "-t", "-T", "-A", "-B", "-C", "-m", "-r", "-j", "-M", "-d", "-E", "--regexp", "--file", "--replace", "--pre-glob"]),
        "sort" => one(&["--compress-program"], &["-k", "-o", "-S", "-t", "-T"]),
        "just" => {
            let run = |(i, a): (usize, &&'a str)| match option(a, &["-c", "--command", "-d", "-f", "--working-directory", "--justfile"], true) {
                Some(("-c" | "--command", value)) => Some(value.into_iter().chain(args[i + 1..].iter().copied()).collect()),
                _ => None,
            };
            args.iter().enumerate().find_map(run).into_iter().collect()
        }
        _ => Vec::new(),
    }
}

/// An option in `args` makes `name` run another program ([`launched`]), or commands from outside the
/// repo's own build file.
pub(crate) fn launches(name: &str, args: &[String]) -> bool {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match name {
        "git" => {
            let rest = &args[git_sub(&args)..];
            match rest.first() {
                Some(&"grep") => !grep_pagers(&rest[1..]).is_empty(),
                Some(_) => !git_transports(&rest[1..]).is_empty(),
                None => false,
            }
        }
        "make" => args.iter().any(|a| matches!(option(a, &[MAKE_VALUED, &["--eval", "-E"]].concat(), true), Some(("-f" | "--file" | "--makefile" | "--eval" | "-E", _)))),
        "just" => !launched(name, &args).is_empty() || args.iter().any(|a| matches!(option(a, &["-f", "--justfile", "--shell", "--chooser", "-d"], true), Some(("-f" | "--justfile" | "--shell" | "--chooser", _)))),
        _ => !launched(name, &args).is_empty(),
    }
}

/// Makefile text given to `make --eval`: its `$(shell …)` calls and its recipes run.
fn make_text(text: &str, ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    let calls = heredoc_word(text).subs;
    let shells = calls.iter().filter_map(|c| c.strip_prefix("shell ")).map(str::to_owned);
    let recipes = text.lines().filter_map(|l| l.strip_prefix('\t').or_else(|| l.split_once(';').map(|(_, r)| r))).map(str::to_owned);
    for line in shells.chain(recipes) {
        nested(line.trim_start_matches(['@', '-', '+']), ctx, at, depth, out);
    }
}

/// A word of a command that is no option, where it stands, and whether it may be the value of the
/// option before it (`--profile prod`): ward does not know every tool's options.
#[derive(Clone, Copy)]
struct Operand<'a> {
    word: &'a str,
    at: usize,
    value: bool,
}

fn operands<'a>(args: &[&'a str]) -> Vec<Operand<'a>> {
    let value = |i: usize| i > 0 && args[i - 1].len() > 1 && args[i - 1].starts_with('-') && args[i - 1] != "--" && !args[i - 1].contains('=');
    args.iter().enumerate().filter(|(_, a)| !a.starts_with('-') || a.len() == 1).map(|(at, word)| Operand { word, at, value: value(at) }).collect()
}

/// The words that may be the first of `ops[from..]` a tool reads as its subcommand: each that may be
/// an option's value, and the first that is none.
fn leads<'o, 'a>(ops: &'o [Operand<'a>], from: usize) -> &'o [Operand<'a>] {
    let rest = ops.get(from..).unwrap_or_default();
    &rest[..rest.iter().position(|o| !o.value).map_or(rest.len(), |i| i + 1)]
}

/// The words of `ops` that `names` holds, each to be judged as the subcommand.
fn candidates<'a>(ops: impl Iterator<Item = Operand<'a>>, names: &[&str], budget: &Budget) -> Vec<Operand<'a>> {
    few(ops.filter(|o| names.contains(&o.word)), budget)
}

/// All of `ops`. More than a person would type spend the budget: each reads the rest of the line again.
fn few<'a>(ops: impl Iterator<Item = Operand<'a>>, budget: &Budget) -> Vec<Operand<'a>> {
    let found: Vec<_> = ops.take(17).collect();
    if found.len() > 16 {
        budget.spend(WORK);
    }
    found
}

/// Production, publishing and cloud commands, and the wrappers that run another program
/// (`npx`, `pnpm dlx`, `docker exec`, `kubectl exec`).
fn infra(name: &str, args: &[&str], pos: &[&str], ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    use RiskCategory as C;
    let has = |w: &str| args.contains(&w);
    let ops = operands(args);
    let firsts = leads(&ops, 0);
    let first = |names: &[&str]| firsts.iter().any(|o| names.contains(&o.word));
    // The words that may follow the first word `names` holds.
    let after = |names: &[&str]| {
        let named = |o: &Operand| names.contains(&o.word);
        let (Some(from), Some(last)) = (firsts.iter().position(named), firsts.iter().rposition(named)) else { return &[][..] };
        &ops[from + 1..last + 1 + leads(&ops, last + 1).len()]
    };
    let pair = |a: &str, b: &str| after(&[a]).iter().any(|o| o.word == b);
    let dry = has("--dry-run") || has("-n");
    match name {
        "terraform" | "tofu" | "terragrunt" => {
            if first(&["destroy"]) {
                red(out, C::InfraProd, "terraform destroy", "destroys infrastructure");
            } else if first(&["apply"]) {
                red(out, C::InfraProd, "terraform apply", "changes live infrastructure");
            }
        }
        "pulumi" if first(&["up", "destroy", "update"]) => red(out, C::InfraProd, "pulumi up", "changes live infrastructure"),
        "kubectl" | "oc" => match pos.iter().find(|p| matches!(**p, "delete" | "apply" | "replace" | "patch" | "drain" | "scale" | "edit" | "exec")) {
            Some(&"delete") => red(out, C::InfraProd, "kubectl delete", "deletes cluster resources"),
            Some(&"exec") => {
                // Without a `--`, the command stands after the pod, which may be any of the leading words
                // (`-it pod rm`, `-c app pod rm`).
                let starts = match args.iter().position(|a| *a == "--") {
                    Some(i) => vec![i],
                    None => few(leads(&ops, ops.iter().position(|o| o.word == "exec").map_or(0, |k| k + 1)).iter().copied(), ctx.budget).iter().map(|o| o.at).collect(),
                };
                for i in starts {
                    remote_args(&args[i + 1..], ctx, depth, out);
                }
            }
            Some(_) => red(out, C::InfraProd, "kubectl apply", "changes a live cluster"),
            None => {}
        },
        "helm" if first(&["install", "upgrade", "uninstall", "delete", "rollback"]) => red(out, C::InfraProd, "helm release", "changes a live cluster"),
        "aws" => {
            let deletes = |op: &str| {
                matches!(op, "rm" | "rb" | "mv") || ["delete", "terminate", "destroy", "remove", "purge", "deregister"].iter().any(|d| op.starts_with(d)) || (op == "sync" && has("--delete"))
            };
            if firsts.iter().skip(1).chain(leads(&ops, firsts.len())).any(|o| deletes(o.word)) {
                red(out, C::InfraProd, "aws delete", "deletes cloud resources or data");
            }
        }
        "gcloud" | "gsutil" | "az" => {
            if pos.iter().any(|p| matches!(*p, "delete" | "rm" | "destroy")) {
                red(out, C::InfraProd, "cloud delete", "deletes cloud resources or data");
            } else if pos.contains(&"deploy") {
                red(out, C::InfraProd, "cloud deploy", "deploys to production");
            }
        }
        "fly" | "flyctl" => {
            if pos.contains(&"destroy") {
                red(out, C::InfraProd, "fly destroy", "destroys an app");
            } else if pos.contains(&"deploy") {
                red(out, C::InfraProd, "fly deploy", "deploys to production");
            }
        }
        "vercel" if has("--prod") || has("--production") || first(&["rm", "remove"]) => red(out, C::InfraProd, "vercel --prod", "deploys to production"),
        "netlify" if first(&["deploy"]) && has("--prod") => red(out, C::InfraProd, "netlify --prod", "deploys to production"),
        "cargo" if !dry && (first(&["publish"]) || (pos.first().is_some_and(|p| p.starts_with('+')) && leads(&ops, 1).iter().any(|o| o.word == "publish"))) => red(out, C::InfraProd, "cargo publish", "publishes a crate for everyone"),
        "npm" | "pnpm" | "yarn" | "bun" => {
            if pos.iter().any(|p| matches!(*p, "publish" | "unpublish" | "deprecate")) && !has("--dry-run") {
                red(out, C::InfraProd, "npm publish", "publishes a package for everyone");
            } else {
                // `yarn workspace web exec …`: the workspace's name stands between.
                let nested = firsts.iter().position(|o| o.word == "workspace").map_or(&[][..], |i| leads(&ops, i + 2));
                for o in candidates(firsts.iter().chain(nested).copied(), &["dlx", "exec", "x"], ctx.budget) {
                    package_runner(&args[o.at + 1..], ctx, at, depth, out);
                }
            }
        }
        "npx" | "bunx" => package_runner(args, ctx, at, depth, out),
        "twine" | "gem" | "poetry" | "uv" if first(&["upload", "push", "publish"]) => red(out, C::InfraProd, "package publish", "publishes a package for everyone"),
        "docker" | "podman" | "docker-compose" | "podman-compose" => {
            let composed = after(&["compose"]);
            let compose = name.ends_with("-compose") || !composed.is_empty();
            let groups = after(&["container", "image"]);
            for sub in candidates(firsts.iter().chain(composed).chain(groups).copied(), &["push", "exec", "run", "create"], ctx.budget) {
                match sub.word {
                    "push" => red(out, C::InfraProd, "docker push", "publishes an image to a registry"),
                    "exec" => container(&args[sub.at + 1..], &["-e", "--env", "-u", "--user", "-w", "--workdir", "--env-file", "--index", "--detach-keys"], ctx, depth, out),
                    "run" | "create" => container_run(&args[sub.at + 1..], compose, ctx, depth, out),
                    _ => {}
                }
            }
        }
        "gh" => match () {
            () if pair("repo", "delete") => red(out, C::InfraProd, "gh repo delete", "deletes a GitHub repository"),
            () if pair("pr", "merge") => red(out, C::InfraProd, "gh pr merge", "merges a pull request"),
            () if pair("release", "delete") => red(out, C::InfraProd, "gh release delete", "deletes a release"),
            () if pair("auth", "token") => red(out, C::SecretAccess, "gh auth token", "prints your GitHub token"),
            () if pair("auth", "status") && (has("-t") || has("--show-token")) => red(out, C::SecretAccess, "gh auth token", "prints your GitHub token"),
            () if first(&["api"]) && values_of(args, &["-X", "--method"], &["-f", "-F", "-H", "-q", "-t", "--field", "--raw-field", "--header", "--jq", "--template", "--input"]).iter().any(|m| m.eq_ignore_ascii_case("delete")) => {
                red(out, C::InfraProd, "gh api delete", "deletes something on GitHub");
            }
            () => {}
        },
        "security" if first(&["find-generic-password", "find-internet-password", "dump-keychain", "export", "find-certificate"]) => {
            red(out, C::SecretAccess, "keychain read", "reads passwords from the keychain");
        }
        "gpg" if args.iter().any(|a| a.starts_with("--export-secret")) => red(out, C::SecretAccess, "gpg secret keys", "exports private keys"),
        _ => {}
    }
}

/// The command in `args`, after options (`valued` take a value) and the container's name.
fn container(args: &[&str], valued: &[&'static str], ctx: &Ctx, depth: usize, out: &mut Vec<RiskFinding>) {
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += if matches!(option(a, valued, true), Some((_, None))) { 2 } else { 1 };
    }
    remote_args(args.get(i + 1..).unwrap_or_default(), ctx, depth, out);
}

/// `docker run` with a folder of this machine in it, or a `compose` service, which mostly has one:
/// what it deletes there is gone here too. A container with nothing mounted keeps to itself.
fn container_run(args: &[&str], compose: bool, ctx: &Ctx, depth: usize, out: &mut Vec<RiskFinding>) {
    const BARE: &[&str] = &[
        "--detach", "--interactive", "--tty", "--rm", "--init", "--privileged", "--read-only", "--publish-all", "--no-healthcheck", "--oom-kill-disable", "--sig-proxy", "--disable-content-trust", "--quiet",
        "--no-TTY", "--no-deps", "--service-ports", "--use-aliases", "--build", "--remove-orphans", "--quiet-pull", "--quiet-build", "--replace", "--tls-verify",
    ];
    let (mut mounts, mut entry, mut i) = (compose, None, 0);
    while let Some(&a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += 1;
        if a == "--" {
            break;
        }
        // `-v`, `-dv`, `-dv.:/w`: past the letters that take no value stands one that does, and maybe
        // its value.
        let short = a.strip_prefix('-').filter(|l| !l.starts_with('-')).map(|l| l.trim_start_matches(['d', 'i', 't', 'T', 'P', 'q']));
        let bare = a.contains('=') || BARE.contains(&a) || short.is_some_and(|l| l.len() != 1);
        mounts |= short.is_some_and(|l| l.starts_with('v')) || a.starts_with("--volume") || a.starts_with("--mount");
        if let Some(program) = a.strip_prefix("--entrypoint") {
            entry = program.strip_prefix('=').or_else(|| args.get(i).copied());
        }
        i += usize::from(!bare);
    }
    if mounts {
        let cmd: Vec<&str> = entry.into_iter().chain(args.get(i + 1..).unwrap_or_default().iter().copied()).collect();
        remote_args(&cmd, ctx, depth, out);
    }
}

/// What `npx`, `bunx`, `npm exec` and `pnpm dlx` run: the words after their options, or the line `-c`
/// gives a shell.
fn package_runner(args: &[&str], ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    const VALUED: &[&str] = &["-p", "--package", "-c", "--call", "-w", "--workspace", "--registry", "--cache", "--userconfig", "--prefix"];
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        let given = option(a, VALUED, true);
        if let Some((name, value)) = given {
            let value = value.or_else(|| args.get(i + 1).copied());
            if let Some(line) = value.filter(|_| matches!(name, "-c" | "--call")) {
                nested(line, ctx, at, depth, out);
            }
        }
        // Not each of them gives these a value (`pnpm dlx -c`, `pnpm exec -w`): the next word may be
        // the program.
        if matches!(given, Some((_, None))) {
            nested_words(&args[i + 1..], false, ctx, at, depth, out);
        }
        i += if matches!(given, Some((_, None))) { 2 } else { 1 };
    }
    nested_words(&args[i.min(args.len())..], false, ctx, at, depth, out);
}

/// The options of `curl` whose value is text, and the ones whose value may name a file it reads.
const CURL_TEXT: &[&str] = &["-H", "--header", "-X", "--request", "-u", "--user", "-A", "--user-agent", "-e", "--referer"];
const CURL_FILES: &[&str] = &["-b", "--cookie", "-C", "-d", "-E", "-F", "-K", "-m", "-P", "-Q", "-r", "-t", "-T", "-U", "-w", "-x", "-y", "-Y", "-z"];

/// Network tools: what they send out, and the remote commands of `ssh`.
fn network(name: &str, args: &[&str], pos: &[&str], ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    use RiskCategory as C;
    match name {
        "curl" => {
            let mut upload = values_of(args, &["-X", "--request"], &[CURL_TEXT, CURL_FILES].concat()).iter().any(|m| ["POST", "PUT", "DELETE", "PATCH"].iter().any(|x| m.eq_ignore_ascii_case(x)));
            let mut i = 0;
            while let Some(&a) = args.get(i) {
                i += 1;
                if matches!(a, "-X" | "--request") {
                    i += 1;
                } else if a.starts_with("--data") || a.starts_with("--json") || a.starts_with("--form") || a.starts_with("--upload-file") {
                    upload = true;
                } else if a.starts_with('-') && !a.starts_with("--") && !a.starts_with("-X") {
                    upload |= a[1..].contains(['d', 'F', 'T']);
                }
            }
            if upload {
                red(out, C::NetworkExfil, "curl upload", "sends data to a server");
            } else {
                caution(out, C::NetworkExfil, "curl", "fetches from the network");
            }
        }
        "wget" => {
            const SENDS: &[&str] = &["--post-data", "--post-file", "--body-data", "--body-file"];
            let post = args.iter().any(|a| option(a, SENDS, false).is_some());
            let method = values_of(args, &["--method"], &[]).iter().any(|m| !m.eq_ignore_ascii_case("get") && !m.eq_ignore_ascii_case("head"));
            if post || method {
                red(out, C::NetworkExfil, "wget upload", "sends data to a server");
            } else {
                caution(out, C::NetworkExfil, "wget", "fetches from the network");
            }
        }
        "http" | "https" | "xh" if pos.first().is_some_and(|m| ["POST", "PUT", "DELETE", "PATCH"].iter().any(|x| m.eq_ignore_ascii_case(x))) => {
            red(out, C::NetworkExfil, "http upload", "sends data to a server");
        }
        "nc" | "netcat" | "ncat" | "socat" | "telnet" => red(out, C::NetworkExfil, "nc", "opens a raw network connection"),
        "scp" | "sftp" => red(out, C::NetworkExfil, "scp", "copies files to or from another machine"),
        "rsync" if pos.iter().any(|p| remote_spec(p) || p.starts_with("rsync://")) => red(out, C::NetworkExfil, "rsync remote", "copies files to or from another machine"),
        "ssh" => {
            const VALUED: &[&str] = &["-p", "-i", "-l", "-F", "-J", "-L", "-R", "-D", "-E", "-b", "-c", "-e", "-m", "-O", "-Q", "-S", "-W", "-w", "-B", "-I", "-P"];
            let (mut i, mut host) = (0, false);
            // Options may stand on both sides of the host; the next word that is none starts the command.
            while let Some(&a) = args.get(i) {
                if a.starts_with('-') {
                    i += if matches!(option(a, &[VALUED, &["-o"]].concat(), true), Some((_, None))) { 2 } else { 1 };
                } else if !host {
                    host = true;
                    i += 1;
                } else {
                    break;
                }
            }
            let i = i.min(args.len());
            // `-o ProxyCommand=…` and its kind run here.
            for setting in values_of(&args[..i], &["-o"], VALUED) {
                if let Some((key, line)) = setting.split_once(['=', ' '])
                    && ["proxycommand", "localcommand", "knownhostscommand"].iter().any(|k| key.trim().eq_ignore_ascii_case(k))
                {
                    nested(line, ctx, at, depth, out);
                }
            }
            if host && i < args.len() {
                remote(&args[i..].join(" "), ctx, depth, out);
            }
        }
        _ => {}
    }
    if DOWNLOADERS.contains(&name) {
        for a in args {
            if let Some(f) = web_risk(a) {
                push(out, f.level, f.category, f.kind, f.detail);
            }
        }
    }
}

/// The options of git itself, before its subcommand, that take the next word as their value.
const GIT_VALUED: &[&str] = &["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--exec-path", "--super-prefix", "--config-env"];

/// Where git's subcommand stands in `args`, after git's own options (`-C path`, `-c key=value`).
pub(crate) fn git_sub(args: &[&str]) -> usize {
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += 1 + usize::from(GIT_VALUED.contains(a));
    }
    i.min(args.len())
}

/// The options in `args`, each without its value, up to a `--`: what a flag is looked for in, so a
/// value (`-enode_modules`, `-e -n`) or a file (`-- -n`) is never read as one.
fn options<'a>(args: &[&'a str], valued: &[&'static str]) -> Vec<&'a str> {
    let (mut out, mut i) = (Vec::new(), 0);
    while let Some(&a) = args.get(i).filter(|a| **a != "--") {
        i += 1;
        match option(a, valued, true) {
            Some((_, Some(value))) => out.push(&a[..a.len() - value.len()]),
            Some((_, None)) => {
                out.push(a);
                i += 1;
            }
            None if a.starts_with('-') => out.push(a),
            None => {}
        }
    }
    out
}

/// The folders the `-C` options of git name, each from the one before.
fn git_folders<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let (mut out, mut i) = (Vec::new(), 0);
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        if *a == "-C" {
            out.extend(args.get(i + 1));
        }
        i += 1 + usize::from(GIT_VALUED.contains(a));
    }
    out
}

/// The folder git runs in after its `-C` options, from `dir`. `None` when ward cannot tell.
fn git_dir(args: &[&str], dir: Option<&str>, ctx: &Ctx) -> Option<String> {
    git_folders(args).into_iter().fold(dir.map(str::to_owned), |dir, v| find(v, dir.as_deref(), ctx.home.as_deref(), ctx.budget).filter(|d| ctx.budget.spend(d.len())))
}

/// `git -C dir …` only reads this repo: a reading command, with no option that writes a file, starts
/// a program or reads a file git does not track, in a folder of the repo that is not git's own, holds no repo and lies in none
/// (another repo has another config, which may name programs).
fn git_reads_here(args: &[&str], ctx: &Ctx, at: &Cwd) -> bool {
    let i = git_sub(args);
    let mut before = args[..i].iter();
    while let Some(a) = before.next() {
        match *a {
            "-C" => _ = before.next(),
            "--no-pager" | "-P" | "--no-optional-locks" => {}
            _ => return false,
        }
    }
    let reads = matches!(args.get(i), Some(&("status" | "diff" | "log" | "show" | "rev-parse" | "blame" | "ls-files" | "describe" | "shortlog" | "merge-base")));
    let names_file = args.get(i) == Some(&"blame") && !values_of(&args[i + 1..], &["-S"], &["-L", "-C", "-M"]).is_empty();
    if !reads || names_file || args[i..].iter().any(|a| ["--ou", "--ext", "--no-in", "--con", "--ignore-r"].iter().any(|o| a.starts_with(o))) || at.lost || !at.maybe.is_empty() {
        return false;
    }
    let (Some(root), Some(dir)) = (ctx.real_root.as_deref(), git_dir(args, at.dir.as_deref(), ctx).and_then(|d| ctx.budget.real(&d))) else { return false };
    let Some(inside) = dir.strip_prefix(root).filter(|r| r.is_empty() || r.starts_with('/')) else { return false };
    let mut folder = root.to_owned();
    inside.split('/').skip(1).all(|name| {
        folder = format!("{folder}/{name}");
        !name.eq_ignore_ascii_case(".git") && !["/.git", "/HEAD"].iter().any(|f| ctx.budget.exists(&format!("{folder}{f}")))
    })
}

/// The command git runs for `setting` (`core.pager=less`, `alias.x=!make`), if it is one that names a
/// command.
fn setting_runs(setting: &str) -> Option<&str> {
    const KEYS: &[&str] = &["pager", "editor", "sshcommand", "askpass", "external", "helper", "program", "command", "cmd", "driver", "textconv", "clean", "smudge", "process", "fsmonitor"];
    let (key, value) = setting.split_once('=')?;
    let key = key.to_ascii_lowercase();
    if key.starts_with("alias.") {
        return value.strip_prefix('!');
    }
    (key.starts_with("pager.") || KEYS.contains(&key.rsplit('.').next()?)).then(|| value.trim_start_matches('!'))
}

/// The commands a git subcommand runs: `submodule foreach`, `bisect run`, `rebase --exec`, the pager
/// of `grep -O`, and the program at the other end of a fetch or push.
fn git_runs(sub: &str, rest: &[&str], ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    let after = |word: &str| rest.iter().position(|a| *a == word).map_or(&[][..], |i| &rest[i + 1..]);
    match sub {
        "submodule" => {
            let run = after("foreach");
            let run = &run[run.iter().take_while(|a| a.starts_with('-')).count()..];
            nested_words(run, false, ctx, at, depth, out);
            nested(&run.join(" "), ctx, at, depth, out);
        }
        "bisect" => nested_words(after("run"), false, ctx, at, depth, out),
        "rebase" => {
            for line in values_of(rest, &["-x", "--exec"], &["-s", "-X", "-C", "--onto", "--strategy", "--strategy-option"]) {
                nested(line, ctx, at, depth, out);
            }
        }
        "difftool" => {
            for line in values_of(rest, &["-x", "--extcmd"], &["-t", "--tool"]) {
                nested(line, ctx, at, depth, out);
            }
        }
        "grep" => {
            for pager in grep_pagers(rest) {
                on_each_file(&pager.split_whitespace().collect::<Vec<_>>(), ctx, at, depth, out);
            }
        }
        "fetch" | "pull" | "push" | "clone" | "ls-remote" | "archive" => {
            let upload = if sub == "clone" { values_of(rest, &["-u"], &["-o", "-b", "-c", "-j"]) } else { Vec::new() };
            for line in git_transports(rest).into_iter().chain(upload) {
                nested(line, ctx, at, depth, out);
            }
        }
        _ => {}
    }
}

/// The program each `-O` or `--open-files-in-pager` of `git grep` names: empty for the usual pager.
fn grep_pagers<'a>(rest: &[&'a str]) -> Vec<&'a str> {
    const PAGER: &[&str] = &["-O", "--open-files-in-pager"];
    given(rest, &["-e", "-f", "-A", "-B", "-C", "-m"], PAGER).into_iter().filter(|(o, _)| PAGER.contains(o)).map(|(_, v)| v).collect()
}

/// The programs `--upload-pack` and its kind name, which git runs through a shell.
fn git_transports<'a>(rest: &[&'a str]) -> Vec<&'a str> {
    values_of(rest, &["--upload-pack", "--receive-pack", "--exec"], &["-o", "-u", "-b", "-c", "-j"])
}

/// `git` after its own options (`-C path`, `-c key=value`, `--git-dir path`).
fn git(args: &[&str], ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    use RiskCategory as C;
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        // `-c core.hooksPath=…` and `--config-env=core.hooksPath=…` run hooks from elsewhere.
        let setting = match *a {
            "-c" | "--config-env" => args.get(i + 1).copied(),
            a => a.strip_prefix("--config-env="),
        };
        if setting.is_some_and(|v| v.split_once('=').is_some_and(|(k, _)| hooks_path(k))) {
            hooks_path_change(out);
        }
        if let Some(line) = setting.filter(|_| *a == "-c").and_then(setting_runs) {
            nested(line, ctx, at, depth, out);
        }
        i += 1 + usize::from(GIT_VALUED.contains(a));
    }
    if args[..i.min(args.len())].contains(&"-C") && !git_reads_here(args, ctx, at) {
        caution(out, C::ScopeEscape, "git in another folder", "runs git in a folder named by -C");
    }
    let Some((sub, rest)) = args.get(i..).and_then(<[&str]>::split_first) else { return };
    let has = |w: &str| rest.contains(&w);
    let forced = long(rest, "--force") || rest.iter().any(|a| short(a, 'f'));
    let given = options(rest, if *sub == "clean" { &["-e", "--exclude"] } else { &[] });
    let dry = long(&given, "--dry-run") || given.iter().any(|a| short(a, 'n'));
    git_runs(sub, rest, ctx, at, depth, out);
    match *sub {
        "config" => git_config(rest, out),
        "rm" if !dry && !has("--cached") => {
            let recursive = rest.iter().any(|a| short(a, 'r'));
            let everything = positionals(rest).iter().any(|p| matches!(*p, "." | "./" | "*" | ":/" | ":/*") || p.contains(['*', '?']));
            if recursive && everything {
                red(out, C::DestructiveGit, "git rm -r .", "deletes every tracked file from the tree and the disk");
            } else if forced {
                red(out, C::DestructiveGit, "git rm -f", "deletes files even with uncommitted changes");
            }
        }
        "update-ref" if has("-d") => red(out, C::DestructiveGit, "git update-ref -d", "deletes a branch or ref with no check"),
        "filter-branch" => red(out, C::DestructiveGit, "git filter-branch", "rewrites the whole history"),
        "filter-repo" if !has("--dry-run") => red(out, C::DestructiveGit, "git filter-repo", "rewrites the whole history"),
        "gc" if rest.iter().any(|a| a.strip_prefix("--prune=").is_some_and(|v| matches!(v, "now" | "all"))) => {
            red(out, C::DestructiveGit, "git gc --prune=now", "deletes unreachable commits for good");
        }
        "prune" if !dry => red(out, C::DestructiveGit, "git prune", "deletes unreachable commits for good"),
        "worktree" if rest.first() == Some(&"remove") && forced => red(out, C::DestructiveGit, "git worktree remove --force", "deletes a worktree and its uncommitted changes"),
        "push" => {
            // `git -C dir` runs in `dir`; the repo is found from there.
            let dir = git_dir(args, at.dir.as_deref().or(ctx.root.as_deref()), ctx);
            let repo = if ctx.remote { None } else { dir.as_deref().and_then(|d| GitRepo::find(d, ctx)) };
            git_push(rest, ctx.protected, repo.as_ref(), forced, out);
        }
        "reset" if long(rest, "--hard") => red(out, C::DestructiveGit, "git reset --hard", "throws away uncommitted changes"),
        "clean" if forced && !dry => red(out, C::DestructiveGit, "git clean -f", "deletes untracked files"),
        "checkout" => {
            if rest.contains(&"-B") {
                red(out, C::DestructiveGit, "git branch -f", "moves a branch, dropping its commits");
            }
            let new_branch = rest.iter().any(|a| matches!(*a, "-b" | "-B" | "--orphan"));
            let pos = positionals(rest);
            let dashes = rest.iter().position(|a| *a == "--").is_some_and(|i| rest.len() > i + 1);
            let path_like = |p: &str| p == "." || p.starts_with("./") || p.contains(['*', '?']);
            if forced || dashes || (!new_branch && (pos.len() >= 2 || pos.first().is_some_and(|p| path_like(p)))) {
                red(out, C::DestructiveGit, "git checkout --", "overwrites files with another version, losing changes");
            }
        }
        "restore" => {
            let staged = has("--staged") || rest.iter().any(|a| short(a, 'S'));
            let tree = long(rest, "--worktree") || rest.iter().any(|a| short(a, 'W'));
            if !staged || tree {
                red(out, C::DestructiveGit, "git restore", "throws away changes to files");
            }
        }
        "branch" if rest.iter().any(|a| short(a, 'D')) || ((long(rest, "--delete") || rest.iter().any(|a| short(a, 'd'))) && forced) => {
            red(out, C::DestructiveGit, "git branch -D", "deletes a branch even if it is not merged");
        }
        // `-M` and `-C` are `--move --force` and `--copy --force`: they overwrite the branch named last.
        "branch" if forced || rest.iter().any(|a| short(a, 'M') || short(a, 'C')) => red(out, C::DestructiveGit, "git branch -f", "moves a branch, dropping its commits"),
        "reflog" if matches!(rest.first(), Some(&("expire" | "delete"))) && !dry => red(out, C::DestructiveGit, "git reflog expire", "deletes the history that undoes mistakes"),
        "stash" => match rest.iter().find(|a| !a.starts_with('-')) {
            Some(&"drop") => red(out, C::DestructiveGit, "git stash drop", "deletes a stash"),
            Some(&"clear") => red(out, C::DestructiveGit, "git stash clear", "deletes every stash"),
            _ => {}
        },
        "switch" if rest.contains(&"-C") || long(rest, "--force-create") => red(out, C::DestructiveGit, "git branch -f", "moves a branch, dropping its commits"),
        "switch" if long(rest, "--discard-changes") || forced => red(out, C::DestructiveGit, "git switch --discard-changes", "throws away uncommitted changes"),
        _ => {}
    }
}

/// The config key `core.hooksPath`, in any case.
fn hooks_path(key: &str) -> bool {
    key.eq_ignore_ascii_case("core.hooksPath")
}

fn hooks_path_change(out: &mut Vec<RiskFinding>) {
    red(out, RiskCategory::ScopeEscape, "git hooks path", "changes where git finds hooks, which run on every commit");
}

/// `git config`: a write to the global or system file, or any change of `core.hooksPath`. Reads
/// (`--get`, `--list`, a key alone) pass.
fn git_config(rest: &[&str], out: &mut Vec<RiskFinding>) {
    const VALUED: &[&str] = &["-f", "--file", "--blob", "--type", "--default", "--comment", "--value"];
    let mut pos = Vec::new();
    let mut i = 0;
    while let Some(&a) = rest.get(i) {
        i += 1;
        if VALUED.contains(&a) {
            i += 1;
        } else if !a.starts_with('-') {
            pos.push(a);
        }
    }
    let flag = |names: &[&str]| rest.iter().any(|a| names.contains(a));
    let sub = pos.first().copied().filter(|p| matches!(*p, "list" | "get" | "set" | "unset" | "rename-section" | "remove-section" | "edit"));
    let keys = &pos[usize::from(sub.is_some())..];
    let reads = flag(&["--get", "--get-all", "--get-regexp", "--get-urlmatch", "--get-color", "--get-colorbool", "--list", "-l"]);
    let writes = match sub {
        Some(s) => !matches!(s, "list" | "get"),
        None => flag(&["--unset", "--unset-all", "--add", "--replace-all", "--rename-section", "--remove-section", "-e", "--edit"]) || (!reads && keys.len() >= 2),
    };
    if !writes {
        return;
    }
    if flag(&["--global", "--system"]) {
        red(out, RiskCategory::ScopeEscape, "git config --global", "changes your git config for every repo");
    }
    if keys.first().is_some_and(|k| hooks_path(k)) {
        hooks_path_change(out);
    }
}

/// What a push sends: `--force`, `--delete`, and the branches it lands on. A refspec names its
/// destination (`HEAD:main`, `feature`); `HEAD`, a bare `git push` or `git push origin` lands
/// where the repo's git files say ([`GitRepo::destinations`]). A destination that cannot be told
/// is Red Zone when any branch is protected. Branch names compare without case (`HEAD:Main`).
fn git_push(rest: &[&str], protected: &[String], repo: Option<&GitRepo>, forced: bool, out: &mut Vec<RiskFinding>) {
    use RiskCategory as C;
    let plus = rest.iter().any(|a| a.len() > 1 && a.starts_with('+'));
    let force = forced || plus || long(rest, "--mirror");
    if force {
        red(out, C::DestructiveGit, "git push --force", "rewrites history on the remote");
    }
    let mut pos = Vec::new();
    let mut i = 0;
    while let Some(&a) = rest.get(i) {
        if matches!(a, "-o" | "--push-option" | "--repo" | "--receive-pack" | "--exec") {
            i += 1;
        } else if !a.starts_with('-') {
            pos.push(a);
        }
        i += 1;
    }
    let refspecs = pos.get(1..).unwrap_or_default();
    let delete = long(rest, "--delete") || long(rest, "--prune") || rest.iter().any(|a| short(a, 'd')) || refspecs.iter().any(|r| r.len() > 1 && r.starts_with(':'));
    if delete {
        red(out, C::DestructiveGit, "git push --delete", "deletes branches on the remote");
    }
    let remote = pos.first().copied();
    // Every branch at once, or every branch the remote also has: a protected one among them.
    let every = long(rest, "--all") || long(rest, "--branches") || long(rest, "--mirror");
    let tags_only = refspecs.is_empty() && (long(rest, "--tags") && !long(rest, "--follow-tags"));
    let dests: Option<Vec<String>> = if every {
        None
    } else if tags_only || delete {
        Some(Vec::new())
    } else if refspecs.is_empty() {
        repo.and_then(|r| r.destinations(remote))
    } else {
        let mut all = Some(Vec::new());
        for r in refspecs {
            let r = r.trim_start_matches('+');
            let found = match r.rsplit_once(':') {
                Some((_, dst)) => Some(vec![dst.to_owned()]),
                None if matches!(r, "HEAD" | "@") => repo.and_then(|g| g.mapped(remote, None)),
                None => Some(repo.and_then(|g| g.mapped(remote, Some(r))).unwrap_or_else(|| vec![r.to_owned()])),
            };
            match (found, all.as_mut()) {
                (Some(f), Some(a)) => a.extend(f),
                _ => all = None,
            }
        }
        all
    };
    let mut protected_hit = false;
    match dests {
        Some(dests) => {
            for dst in dests {
                let dst = dst.strip_prefix("refs/heads/").unwrap_or(&dst);
                if let Some(b) = protected.iter().find(|b| b.eq_ignore_ascii_case(dst)) {
                    red(out, C::ProtectedBranchPush, "git push to protected branch", format!("pushes to {b}"));
                    protected_hit = true;
                }
            }
        }
        None if !protected.is_empty() => {
            red(out, C::ProtectedBranchPush, "git push to unknown branch", format!("cannot tell which branch it pushes to; it may be {}", protected.join(" or ")));
            protected_hit = true;
        }
        None => {}
    }
    if !(force || delete || protected_hit) {
        caution(out, C::NetworkExfil, "git push", "sends commits to a remote");
    }
}

/// What a repo's git files say about where a push goes: the branch `HEAD` names (`None` when
/// detached) and the config entries of the repo, the user's global files and the files they
/// include, as `section.subsection.key` (section and key in lower case) to every value set.
/// Conditional includes count as if they applied, so a value is one of the ones a push may use.
struct GitRepo {
    branch: Option<String>,
    config: Vec<(String, String)>,
}

impl GitRepo {
    /// The repo `dir` is in, read from its `.git` folder or a worktree's `.git` file. `None` when
    /// there is none or it cannot be read.
    fn find(dir: &str, ctx: &Ctx) -> Option<Self> {
        let mut at = normalize(dir);
        let git_dir = loop {
            let dot = format!("{}/.git", at.trim_end_matches('/'));
            if let Some(head) = ctx.budget.read(&format!("{dot}/HEAD")) {
                break Some((dot, head));
            }
            if let Some(link) = ctx.budget.read(&dot) {
                let target = link.trim().strip_prefix("gitdir:")?.trim().to_owned();
                let target = find(&target, Some(&at), ctx.home.as_deref(), ctx.budget)?;
                break ctx.budget.read(&format!("{target}/HEAD")).map(|head| (target, head));
            }
            if at == "/" || !at.starts_with('/') || ctx.budget.exhausted.get() {
                break None;
            }
            at = parent_dir(&at).to_owned();
        };
        let (git_dir, head) = git_dir?;
        let common = match ctx.budget.read(&format!("{git_dir}/commondir")) {
            Some(c) => find(c.trim(), Some(&git_dir), None, ctx.budget)?,
            None => git_dir.clone(),
        };
        let branch = head.trim().strip_prefix("ref:").map(str::trim).and_then(|r| r.strip_prefix("refs/heads/")).map(str::to_owned);
        let mut config = Vec::new();
        let home = ctx.home.as_deref();
        for file in home.map(|h| format!("{h}/.config/git/config")).into_iter().chain(home.map(|h| format!("{h}/.gitconfig"))).chain([format!("{common}/config")]) {
            read_git_config(&file, home, ctx, 0, &mut config);
        }
        Some(Self { branch, config })
    }

    fn values(&self, key: &str) -> Vec<&str> {
        let key = git_key(key);
        self.config.iter().filter(|(k, _)| *k == key).map(|(_, v)| v.as_str()).collect()
    }

    /// The remotes a push to `named` (or the default) may reach.
    fn remotes(&self, named: Option<&str>) -> Vec<String> {
        if let Some(r) = named {
            return vec![r.to_owned()];
        }
        let b = self.branch.as_deref().unwrap_or_default();
        let mut out: Vec<String> = [format!("branch.{b}.pushRemote"), "remote.pushDefault".to_owned(), format!("branch.{b}.remote")]
            .iter()
            .flat_map(|k| self.values(k))
            .map(str::to_owned)
            .collect();
        if out.is_empty() {
            out.push("origin".to_owned());
        }
        out
    }

    /// Where `git push [remote]` with no refspec lands. `None` when it cannot be told or it
    /// pushes many branches (`push.default = matching`, a wildcard mapping).
    fn destinations(&self, remote: Option<&str>) -> Option<Vec<String>> {
        let branch = self.branch.as_deref()?;
        let mut out = Vec::new();
        for r in self.remotes(remote) {
            let maps = self.values(&format!("remote.{r}.push"));
            if !maps.is_empty() {
                // With no refspec named, git sends every mapping.
                for m in maps {
                    out.push(self.mapping(m)?.1);
                }
                continue;
            }
            let modes = self.values("push.default");
            for mode in if modes.is_empty() { vec!["simple"] } else { modes } {
                match mode.to_ascii_lowercase().as_str() {
                    "simple" | "current" => out.push(branch.to_owned()),
                    "upstream" | "tracking" => out.extend(self.values(&format!("branch.{branch}.merge")).into_iter().map(str::to_owned)),
                    "nothing" => {}
                    _ => return None,
                }
            }
        }
        Some(out)
    }

    /// Where a push of `src` (the current branch when `None`) to `remote` lands through the
    /// remote's `push` mappings: `src` itself when none names it. `None` when it cannot be told.
    fn mapped(&self, remote: Option<&str>, src: Option<&str>) -> Option<Vec<String>> {
        let src = match src {
            Some(s) => s.strip_prefix("refs/heads/").unwrap_or(s),
            None => self.branch.as_deref()?,
        };
        let mut out = Vec::new();
        for r in self.remotes(remote) {
            let before = out.len();
            for m in self.values(&format!("remote.{r}.push")) {
                let (from, to) = self.mapping(m)?;
                if from == src {
                    out.push(to);
                }
            }
            if out.len() == before {
                out.push(src.to_owned());
            }
        }
        Some(out)
    }

    /// The branch a `push` mapping sends and where it lands, `HEAD` read as the current branch. `None`
    /// for one that names many (`refs/heads/*`, `:`).
    fn mapping(&self, m: &str) -> Option<(String, String)> {
        let m = m.trim_start_matches('+');
        if m.contains('*') || m == ":" {
            return None;
        }
        let named = |r: &str| if matches!(r, "HEAD" | "@") { self.branch.clone() } else { Some(r.strip_prefix("refs/heads/").unwrap_or(r).to_owned()) };
        let (from, to) = m.split_once(':').unwrap_or((m, ""));
        let from = named(from)?;
        let to = if to.is_empty() { from.clone() } else { to.to_owned() };
        Some((from, to))
    }
}

/// `section.subsection.key` with the section and key in lower case, as git compares them.
fn git_key(key: &str) -> String {
    match (key.split_once('.'), key.rsplit_once('.')) {
        (Some((section, _)), Some((head, name))) if head.len() > section.len() => format!("{}{}.{}", section.to_ascii_lowercase(), &head[section.len()..], name.to_ascii_lowercase()),
        _ => key.to_ascii_lowercase(),
    }
}

/// Adds the entries of the git config file at `path` to `out`, and of the files it includes.
fn read_git_config(path: &str, home: Option<&str>, ctx: &Ctx, depth: usize, out: &mut Vec<(String, String)>) {
    let Some(text) = ctx.budget.read(path) else { return };
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[') {
            let header = header.split(']').next().unwrap_or_default().trim();
            section = match header.split_once(char::is_whitespace) {
                Some((name, sub)) => format!("{}.{}", name.to_ascii_lowercase(), sub.trim().trim_matches('"')),
                None => match header.split_once('.') {
                    Some((name, sub)) => format!("{}.{}", name.to_ascii_lowercase(), sub.to_ascii_lowercase()),
                    None => header.to_ascii_lowercase(),
                },
            };
            continue;
        }
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let (key, value) = line.split_once('=').map_or((line, "true"), |(k, v)| (k.trim(), v.trim()));
        let value = value.split([';', '#']).next().unwrap_or_default().trim().trim_matches('"');
        let key = format!("{section}.{}", key.to_ascii_lowercase());
        if depth < 3 && (section == "include" || section.starts_with("includeif.")) && key.ends_with(".path") {
            if let Some(file) = find(value, Some(parent_dir(path)), home, ctx.budget) {
                read_git_config(&file, home, ctx, depth + 1, out);
            }
            continue;
        }
        out.push((key, value.to_owned()));
    }
}

#[derive(Clone, Copy)]
enum Lang {
    Python,
    Js,
    Ruby,
    Perl,
}

fn lang(name: &str) -> Option<Lang> {
    if name == "python" || name.starts_with("python2") || name.starts_with("python3") || name.starts_with("pypy") {
        return Some(Lang::Python);
    }
    match name {
        "node" | "nodejs" | "bun" | "deno" => Some(Lang::Js),
        "ruby" => Some(Lang::Ruby),
        "perl" => Some(Lang::Perl),
        _ => None,
    }
}

/// The code an interpreter runs from its arguments (`-c`, `-e`, `--eval`), else from standard
/// input when it names no script.
fn code_of(lang: Lang, name: &str, args: &[&str], stdin: Option<&str>) -> Vec<String> {
    let (flags, valued): (&[&'static str], &[&'static str]) = match lang {
        Lang::Python => (&["-c"], &["-W", "-X"]),
        Lang::Js => (&["-e", "--eval", "-p", "--print"], &["-r", "--require", "--import", "--loader"]),
        Lang::Ruby => (&["-e"], &["-r", "-I", "-C", "-E", "-K"]),
        Lang::Perl => (&["-e", "-E"], &["-M", "-m", "-I", "-i", "-C", "-D", "-F"]),
    };
    let all = [flags, valued].concat();
    let (mut out, mut script) = (Vec::new(), false);
    let mut i = 0;
    while let Some(&a) = args.get(i) {
        i += 1;
        // A cluster that ends in the option takes the next word (`perl -pie`, `node -pe`).
        let ends = !a.starts_with("--") && a.len() > 2 && matches!(lang, Lang::Perl | Lang::Js) && a.ends_with(['e', 'E', 'p']) && a.starts_with('-') && !(matches!(lang, Lang::Perl) && a.ends_with('p'));
        let next = |out: &mut Vec<String>, i: &mut usize| {
            out.extend(args.get(*i).map(|c| (*c).to_owned()));
            *i += 1;
        };
        if ends || (name == "deno" && a == "eval") {
            next(&mut out, &mut i);
            continue;
        }
        match option(a, &all, true) {
            Some((o, Some(code))) if flags.contains(&o) => out.push(code.to_owned()),
            Some((o, None)) if flags.contains(&o) => next(&mut out, &mut i),
            Some((o, None)) if o != "-i" && o != "-C" && o != "-F" => i += 1,
            Some(_) => {}
            None if a == "-m" || !a.starts_with('-') => {
                script = true;
                break;
            }
            None => {}
        }
    }
    if out.is_empty() && !script {
        out.extend(stdin.map(str::to_owned));
    }
    out
}

/// What a one-line script deletes, and the shell commands and secret paths in its strings.
fn script(lang: Lang, code: &str, ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    use RiskCategory as C;
    let (kind, marks): (&'static str, &[&str]) = match lang {
        Lang::Python => ("python delete", &["rmtree", "os.remove", "os.unlink", ".unlink(", "os.rmdir", ".rmdir(", "removedirs", "send2trash"]),
        Lang::Js => ("node delete", &["rmSync", "unlinkSync", "rmdirSync", "promises.rm", "promises.unlink", "fs.rm(", "fs.unlink(", "fs.rmdir(", "rimraf", "Deno.remove"]),
        Lang::Ruby => ("ruby delete", &["rm_rf", "rm_r", "FileUtils.rm", "FileUtils.remove", "File.delete", "File.unlink", "Dir.rmdir"]),
        Lang::Perl => ("perl delete", &["unlink", "rmtree", "remove_tree", "rmdir"]),
    };
    let moves_away = matches!(lang, Lang::Python) && code.contains("shutil.move") && code.contains("/dev/null");
    if marks.iter().any(|m| code.contains(m)) || moves_away {
        red(out, C::ScriptDestructive, kind, "a one-line script deletes files");
    }
    for (dest, follows) in script_writes(lang, code, ctx.budget) {
        match dest {
            Some(d) => check_write(&d, false, follows, ctx, at, out),
            None => unknown_write(out, "a script writes to a path built at run time".to_owned()),
        }
    }
    let shells_out = ["system", "subprocess", "exec", "spawn", "popen", "`", "%x"].iter().any(|m| code.contains(m));
    if shells_out {
        // `["rm", "-rf", "x"]`: one command, a word to a string.
        let words = literal_lists(code, ctx.budget);
        for list in words.iter().map(|l| l.iter().map(String::as_str).collect::<Vec<_>>()) {
            let mut inner = Vec::new();
            nested_words(&list, false, ctx, at, depth, &mut inner);
            for f in inner.into_iter().filter(|f| f.level == RiskLevel::RedZone) {
                push(out, f.level, f.category, f.kind, f.detail);
            }
        }
    }
    for lit in literals(code) {
        if let Some(k) = secret(&lit, ctx.budget) {
            red(out, C::SecretAccess, k, format!("a script opens {lit}"));
        }
        if shells_out {
            let mut inner = Vec::new();
            nested(&lit, ctx, at, depth, &mut inner);
            for f in inner.into_iter().filter(|f| f.level == RiskLevel::RedZone) {
                push(out, f.level, f.category, f.kind, f.detail);
            }
        }
    }
}

/// The files a one-line Python or JavaScript script writes, each with whether the write follows
/// a link there (a delete or rename does not): `open(…, 'w')`, `Path(…).write_text`, `shutil`
/// copies and moves, `os.remove`/`rename`, `fs.writeFileSync` and the like. `None` for a
/// destination that is not a plain string literal.
fn script_writes(lang: Lang, code: &str, budget: &Budget) -> Vec<(Option<String>, bool)> {
    // (call, which arguments it writes, whether the write follows links)
    let calls: &[(&str, &[usize], bool)] = match lang {
        Lang::Python => &[
            ("shutil.copy", &[1], true),
            ("shutil.copy2", &[1], true),
            ("shutil.copyfile", &[1], true),
            ("shutil.copytree", &[1], true),
            ("shutil.move", &[0, 1], false),
            ("shutil.rmtree", &[0], false),
            ("os.rename", &[0, 1], false),
            ("os.replace", &[0, 1], false),
            ("os.remove", &[0], false),
            ("os.unlink", &[0], false),
        ],
        Lang::Js => &[
            ("writeFileSync", &[0], true),
            ("appendFileSync", &[0], true),
            ("writeFile", &[0], true),
            ("appendFile", &[0], true),
            ("createWriteStream", &[0], true),
            ("copyFileSync", &[1], true),
            ("copyFile", &[1], true),
            ("cpSync", &[1], true),
            ("renameSync", &[0, 1], false),
            ("rename", &[0, 1], false),
            ("rmSync", &[0], false),
            ("unlinkSync", &[0], false),
            ("rm", &[0], false),
            ("unlink", &[0], false),
        ],
        _ => &[],
    };
    let mut out = Vec::new();
    for &(call, which, follows) in calls {
        for args in call_args(code, call, budget) {
            let Some(args) = args else {
                out.push((None, follows));
                continue;
            };
            out.extend(which.iter().filter_map(|&i| args.get(i)).map(|a| (string_literal(a), follows)));
        }
    }
    if matches!(lang, Lang::Python) {
        for args in call_args(code, "open", budget) {
            let Some(args) = args else {
                out.push((None, true));
                continue;
            };
            let mode = args.iter().find_map(|a| a.strip_prefix("mode=")).or_else(|| args.get(1).map(String::as_str).filter(|a| !a.contains('='))).and_then(string_literal);
            let path = args.iter().find_map(|a| a.strip_prefix("file=")).or_else(|| args.first().map(String::as_str).filter(|a| !a.contains('=')));
            if mode.is_some_and(|m| m.contains(['w', 'a', 'x', '+'])) {
                out.push((path.and_then(string_literal), true));
            }
        }
        for method in [".write_text(", ".write_bytes("] {
            for (k, _) in code.match_indices(method) {
                let receiver = &code[..k];
                // Each looks back for its `Path(`, over the calls before it.
                let back = receiver.rfind("Path(").map_or(k, |open| k - open);
                if !budget.spend(back) {
                    out.push((None, true));
                    break;
                }
                let path = receiver.strip_suffix(')').and_then(|r| {
                    let open = r.rfind("Path(")?;
                    let before = r[..open].chars().next_back();
                    (before.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' || c == '.')).then(|| string_literal(&r[open + "Path(".len()..]))?
                });
                out.push((path, true));
            }
        }
    }
    out
}

/// The arguments of each call of `name` in `code` (`name(` where `name` is not the tail of a
/// longer identifier), split at the commas outside brackets and quotes, trimmed.
/// Calls inside calls are read once for each call around them, so past the budget one `None` stands
/// for the rest.
fn call_args(code: &str, name: &str, budget: &Budget) -> Vec<Option<Vec<String>>> {
    let mut out = Vec::new();
    for (k, _) in code.match_indices(&format!("{name}(")) {
        let head = name.split('.').next().unwrap_or(name);
        if code[..k].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') && !head.is_empty() {
            continue;
        }
        if budget.exhausted() {
            out.push(None);
            break;
        }
        let from = k + name.len() + 1;
        let (mut args, mut cur, mut depth, mut quote) = (Vec::new(), String::new(), 0, None::<char>);
        let mut chars = code[from..].chars();
        while let Some(c) = chars.next() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), '\\') => {
                    cur.push(c);
                    cur.extend(chars.next());
                    continue;
                }
                (Some(_), _) => {}
                (None, '\'' | '"' | '`') => quote = Some(c),
                (None, '(' | '[' | '{') => depth += 1,
                (None, ')') if depth == 0 => break,
                (None, ')' | ']' | '}') => depth -= 1,
                (None, ',') if depth == 0 => {
                    args.push(cur.trim().to_owned());
                    cur.clear();
                    continue;
                }
                _ => {}
            }
            cur.push(c);
        }
        if !cur.trim().is_empty() {
            args.push(cur.trim().to_owned());
        }
        budget.spend(code.len() - from - chars.as_str().len());
        out.push(Some(args));
    }
    out
}

/// The text of `expr` when it is one plain string literal (`'x'`, `"x"`, `r'x'`, a template with
/// no `${…}`); `None` for anything computed.
fn string_literal(expr: &str) -> Option<String> {
    let expr = expr.trim();
    let expr = expr.strip_prefix(['r', 'R', 'b', 'B', 'u', 'U']).filter(|e| e.starts_with(['\'', '"'])).unwrap_or(expr);
    let q = expr.chars().next().filter(|c| matches!(c, '\'' | '"' | '`'))?;
    let body = expr.strip_prefix(q)?.strip_suffix(q)?;
    if body.contains(q) && !body.contains('\\') || (q == '`' && body.contains("${")) {
        return None;
    }
    let lits = literals(expr);
    (lits.len() == 1).then(|| lits[0].clone())
}

/// The strings of `code` that stand in one list or call, two or more: only commas, brackets that open
/// and names stand between them (`"rm", ["-rf", path, "x"]`). And the words of Perl's `qw(…)` and
/// Ruby's `%w[…]`.
fn literal_lists(code: &str, budget: &Budget) -> Vec<Vec<String>> {
    let (mut lists, mut list, mut between) = (Vec::new(), Vec::new(), String::new());
    each_literal(code, |part| match part {
        Ok(lit) => {
            if !between.chars().all(|c| c.is_alphanumeric() || c.is_whitespace() || matches!(c, ',' | '[' | ']' | '{' | ':' | '_' | '.')) || !between.contains(',') {
                lists.push(std::mem::take(&mut list));
            }
            between.clear();
            list.push(lit);
        }
        Err(c) => between.push(c),
    });
    lists.push(list);
    for (i, mark) in code.match_indices("qw").chain(code.match_indices("%w")) {
        let mut rest = code[i + mark.len()..].chars();
        let close = match rest.next() {
            Some('(') => ')',
            Some('[') => ']',
            Some('{') => '}',
            Some(c @ ('/' | '|' | '!')) => c,
            _ => continue,
        };
        let words = rest.as_str().split(close).next().unwrap_or_default();
        // Many that are never closed would each be read to the end.
        if !budget.spend(words.len()) {
            break;
        }
        lists.push(words.split_whitespace().map(str::to_owned).collect());
    }
    lists.retain(|l| l.len() > 1);
    lists
}

/// The quoted strings in `code`.
fn literals(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    each_literal(code, |part| out.extend(part.ok().filter(|lit| !lit.is_empty())));
    out
}

/// Gives `each` every quoted string in `code`, and each character outside them as an `Err`.
fn each_literal(code: &str, mut each: impl FnMut(Result<String, char>)) {
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        if matches!(c, '\'' | '"' | '`') {
            let mut lit = String::new();
            while let Some(d) = chars.next() {
                match d {
                    '\\' => lit.extend(chars.next()),
                    d if d == c => break,
                    d => lit.push(d),
                }
            }
            each(Ok(lit));
        } else {
            each(Err(c));
        }
    }
}

/// An SQL client: the statements in its arguments and standard input, and scripts it runs from
/// a file the rail cannot read.
fn sql(args: &[&str], s: &Simple, prev: Option<&Simple>, stdin: Option<&str>, out: &mut Vec<RiskFinding>) {
    // A statement may sit in its flag's word: `-c'DROP …'`, `--command=DROP …`.
    let parts: Vec<&str> = args
        .iter()
        .map(|a| match a.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => value,
            _ if a.len() > 2 && (a.starts_with("-c") || a.starts_with("-e") || a.starts_with("-Q")) => &a[2..],
            _ => a,
        })
        .collect();
    // The client's own flags (`--single-transaction`) are not SQL, so their `--` is no comment.
    let statements: Vec<&str> = parts.iter().copied().filter(|p| !(p.starts_with('-') && !p.contains(char::is_whitespace))).chain(stdin).collect();
    drops(&statements.join("\n"), out);
    for part in statements {
        unscoped_deletes(part, out);
    }
    const OTHERS: &[&str] = &["-c", "-d", "-e", "-F", "-h", "-L", "-o", "-p", "-P", "-R", "-T", "-U", "-v", "-u", "-Q", "-S", "-H", "-D"];
    let file_flag = !values_of(args, &["-f", "--file", "-i"], OTHERS).is_empty() || args.iter().any(|a| matches!(*a, "-f" | "--file" | "-i") || a.contains(".read ") || a.starts_with(".read"));
    let redirected = s.redirects.iter().any(|(op, t)| op == "<" && !t.text.is_empty());
    let piped_file = prev.is_some_and(|p| {
        let texts = p.texts();
        let words: Vec<&str> = texts.iter().map(String::as_str).collect();
        let (start, _, _) = program_start(&words);
        words.get(start).is_some_and(|w| matches!(program_name(w), "cat" | "zcat" | "gunzip" | "bzcat" | "xzcat")) && words.len() > start + 1
    });
    if file_flag || redirected || piped_file {
        red(out, RiskCategory::DatabaseDestructive, "SQL script", "runs an SQL file against a database");
    }
}

/// Adds each drop in `sql` to `out`, in any case and spacing: `DROP TABLE`, `DROP DATABASE`,
/// `DROP SCHEMA`, `TRUNCATE`. Comments read as the server reads them, whichever server it is.
fn drops(sql: &str, out: &mut Vec<RiskFinding>) {
    for sql in [uncommented(sql, true), uncommented(sql, false)] {
        let words: Vec<String> = sql.split(|c: char| c.is_whitespace() || c == ';').filter(|w| !w.is_empty()).map(str::to_ascii_uppercase).collect();
        for (i, w) in words.iter().enumerate() {
            let next = words.get(i + 1).map_or("", String::as_str);
            let kind = match (w.as_str(), next) {
                ("DROP", "TABLE") => "DROP TABLE",
                ("DROP", "DATABASE") => "DROP DATABASE",
                ("DROP", "SCHEMA") => "DROP SCHEMA",
                ("TRUNCATE", n) if !n.is_empty() => "TRUNCATE",
                _ => continue,
            };
            red(out, RiskCategory::DatabaseDestructive, kind, "deletes a table or its rows");
        }
    }
}

/// `sql` with each comment outside a quoted string as a space, as the server reads it:
/// `DROP/**/TABLE`, `DROP -- x⏎TABLE`. `any_dashes`: every `--` starts a comment, as in
/// PostgreSQL and SQLite; otherwise only `--` before a space or the end, as in MySQL.
fn uncommented(sql: &str, any_dashes: bool) -> String {
    let c: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let (mut i, mut quote) = (0, None::<char>);
    while let Some(&ch) = c.get(i) {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                }
                out.push(ch);
            }
            None if matches!(ch, '\'' | '"' | '`') => {
                quote = Some(ch);
                out.push(ch);
            }
            None if ch == '-' && c.get(i + 1) == Some(&'-') && (any_dashes || c.get(i + 2).is_none_or(|n| n.is_whitespace())) => {
                while c.get(i).is_some_and(|&n| n != '\n') {
                    i += 1;
                }
                out.push(' ');
                continue;
            }
            None if ch == '/' && c.get(i + 1) == Some(&'*') => {
                i += 2;
                while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 2;
                out.push(' ');
                continue;
            }
            None => out.push(ch),
        }
        i += 1;
    }
    out
}

/// Adds a `DELETE FROM` with no `WHERE` in the same statement.
fn unscoped_deletes(sql: &str, out: &mut Vec<RiskFinding>) {
    for sql in [uncommented(sql, true), uncommented(sql, false)] {
        for statement in sql.split(';') {
            let words: Vec<String> = statement.split(|c: char| c.is_whitespace() || c == '(' || c == ')').filter(|w| !w.is_empty()).map(str::to_ascii_uppercase).collect();
            if words.windows(2).any(|w| w[0] == "DELETE" && w[1] == "FROM") && !words.iter().any(|w| w == "WHERE") {
                red(out, RiskCategory::DatabaseDestructive, "DELETE without WHERE", "deletes every row of a table");
            }
        }
    }
}

// ---- Paths -----------------------------------------------------------------------------------

/// Which arguments of `name` it reads and which it writes, then the secrets, sensitive writes and
/// writes outside the repo among them.
fn paths(name: &str, args: &[&str], s: &Simple, ctx: &Ctx, at: &Cwd, out: &mut Vec<RiskFinding>) {
    use RiskCategory as C;
    let (mut fed, mut f) = (Vec::new(), Files::default());
    for (op, t) in &s.redirects {
        let dup = op.ends_with('&') && t.text.chars().all(|c| c.is_ascii_digit() || c == '-');
        if op.contains("<<") || t.text.is_empty() || dup {
            continue;
        }
        if op.contains('>') { f.writes.push(t.text.clone()) } else { fed.push(t.text.clone()) }
    }
    if !TEXT.contains(&name) && !name.is_empty() {
        let shell = f.writes.len();
        roles(name, args, ctx.budget, &mut f);
        if name == "git" {
            // The files git names count from the folder of `-C`; the shell's redirects do not. A
            // `HEAD:.env` is no path of this folder.
            let from_here = |w: &str| !w.starts_with(['/', '~', '$', '`']);
            let (mut dir, mut folders) = (String::new(), Vec::new());
            for step in git_folders(args) {
                dir = if dir.is_empty() || !from_here(step) { step.to_owned() } else { format!("{dir}/{step}") };
                if !ctx.budget.spend(dir.len()) {
                    return;
                }
                folders.push(dir.clone());
            }
            let reads = f.reads.iter_mut().filter(|w| !w.contains(':'));
            for w in f.writes[shell..].iter_mut().chain(reads).filter(|w| !dir.is_empty() && from_here(w)) {
                if !ctx.budget.spend(dir.len() + w.len()) {
                    return;
                }
                *w = format!("{dir}/{w}");
            }
            f.reads.extend(folders);
        }
    }
    // `rsync` writes to another machine too; every other write names a file here, whatever
    // characters its name holds.
    if name == "rsync" {
        f.writes.retain(|w| !remote_spec(w));
    }
    let all = s.texts();
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    let start = program_start(&all).0;
    if new_wrapper(&all[..start]) || all.get(start).is_some_and(|w| base(w) != name) {
        let value = |w: &&&str| if w.starts_with('-') { w.split_once('=').map(|(_, v)| v.to_owned()) } else { Some((**w).to_owned()) };
        f.named.extend(all.iter().filter_map(|w| value(&w)));
        f.named.extend(fed.iter().cloned());
    }
    let Files { reads, writes, named, text } = f;
    // `ls` arguments are names it lists, not files it reads.
    let listed = |w: &&String| name != "ls" || writes.contains(*w);
    // A `*`, `?` or `[` the shell expands: in a word it left as a glob. Quoted, it is a letter.
    let words = || s.words.iter().chain(s.redirects.iter().map(|(_, t)| t));
    let globs: HashSet<&str> = words().filter(|x| x.glob).map(|x| x.text.as_str()).collect();
    let globs_len: usize = globs.iter().map(|g| g.len()).sum();
    let globbed = |w: &str| globs.contains(w) || (ctx.budget.spend(globs_len) && globs.iter().any(|g| g.contains(w)));
    // A `$` or backtick the shell leaves as a letter (`'$OUT'`): every word with this text
    // expands nothing.
    let (plain, expanding): (Vec<&Word>, Vec<&Word>) = words().partition(|x| x.vars.is_empty() && x.subs.is_empty());
    let texts = |ws: Vec<&'_ Word>| ws.into_iter().map(|x| x.text.clone()).collect::<HashSet<String>>();
    let (plain, expanding) = (texts(plain), texts(expanding));
    let literal_word = |w: &str| plain.contains(w) && !expanding.contains(w);
    let place = |w: &str| {
        let home = ctx.home.as_deref();
        resolve(w, at.dir.as_deref(), home).or_else(|| resolve_literal(w, at.dir.as_deref(), home).filter(|_| literal_word(w)))
    };
    let far = |w: &str| past_link(w, at.dir.as_deref(), ctx.home.as_deref(), ctx.budget).filter(|_| !ctx.remote);
    // A URL or `host:path` where the program takes one.
    let foreign = |w: &str| (NETWORK.contains(&name) || DOWNLOADERS.contains(&name) || matches!(name, "git" | "docker" | "podman" | "open" | "gh")) && (w.contains("://") || remote_spec(w));
    let mut seen = HashSet::new();
    for w in fed.iter().chain(&reads).chain(&writes).filter(listed).chain(&named).filter(|w| seen.insert(*w)) {
        if !ctx.budget.spend(WORD) {
            return;
        }
        // A read through a link reads what the link points to (`envlink -> .env`).
        let linked = || place(w).filter(|_| !ctx.remote && !w.is_empty() && !foreign(w)).and_then(|p| ctx.budget.real(&far(w).unwrap_or(p)));
        let literal = wild(w) && !globbed(w);
        let check = |p: &str| if literal { secret(&literal_glob(p), ctx.budget) } else { secret(p, ctx.budget) };
        if let Some(kind) = check(w).or_else(|| linked().as_deref().and_then(check)) {
            red(out, C::SecretAccess, kind, format!("touches {w}"));
        }
    }
    if ctx.remote {
        return;
    }
    // These change the link itself, never the file it points to.
    let follows = !matches!(name, "rm" | "unlink" | "rmdir" | "mv" | "ln");
    let mut seen = HashSet::new();
    for w in writes.iter().filter(|w| seen.insert(*w)) {
        check_write(w, !literal_word(w), follows, ctx, at, out);
    }
    // The program text of `awk` and `jq` holds spaces and may start with `/`.
    let program_text = |w: &String| w.contains(char::is_whitespace) && text.contains(w);
    let mut seen = HashSet::new();
    for w in fed.iter().chain(reads.iter().filter(|w| !program_text(w))).filter(|w| !w.is_empty() && !foreign(w) && seen.insert(*w)) {
        if place(w).is_some_and(|p| outside(&p, ctx.root.as_deref(), ctx)) || far(w).is_some_and(|p| outside(&p, ctx.real_root.as_deref(), ctx)) {
            caution(out, C::ScopeEscape, "read outside repo", format!("reads {w}, outside the repo"));
        }
    }
}

/// The words of a command that name files: the ones it reads and writes, `named`: values an option
/// ward does not know holds in its own word (`grep -f.env`), which count only when they name a
/// secret, and `text`: words that hold a program, never a path.
#[derive(Default)]
struct Files {
    reads: Vec<String>,
    writes: Vec<String>,
    named: Vec<String>,
    text: Vec<String>,
}

/// Adds what a write to `w` risks: a sensitive place, a place outside the repo, or a place that
/// cannot be told (a variable or substitution ward does not expand, a dangling link, a relative path
/// after a `cd` ward cannot follow). `follows`:
/// the write goes through a link at `w` to what it points to.
fn check_write(w: &str, expands: bool, follows: bool, ctx: &Ctx, at: &Cwd, out: &mut Vec<RiskFinding>) {
    check_write_at(w, expands, follows, ctx, at, out);
    if !w.starts_with(['/', '~']) {
        for dir in &at.maybe {
            check_write_at(w, expands, follows, ctx, &Cwd { dir: Some(dir.clone()), moved: true, went: true, lost: false, maybe: Vec::new() }, out);
        }
    }
}

/// [`check_write`] with the command in the folder `at.dir`.
fn check_write_at(w: &str, expands: bool, follows: bool, ctx: &Ctx, at: &Cwd, out: &mut Vec<RiskFinding>) {
    use RiskCategory as C;
    if ctx.remote {
        return;
    }
    if w.is_empty() {
        return;
    }
    if let Some(far) = past_link(w, at.dir.as_deref(), ctx.home.as_deref(), ctx.budget) {
        check_write_at(&far, false, follows, ctx, at, out);
    }
    let resolved = resolve(w, at.dir.as_deref(), ctx.home.as_deref());
    if resolved.is_none() && expands && w.contains(['$', '`']) {
        unknown_write(out, format!("cannot tell where {w} is"));
        return;
    }
    // A `$` or backtick the shell leaves as a letter is part of the name.
    let resolved = resolved.or_else(|| resolve_literal(w, at.dir.as_deref(), ctx.home.as_deref()));
    if resolved.is_none() && ((at.lost && !w.starts_with(['/', '~'])) || w == "~-" || w.starts_with("~-/")) {
        unknown_write(out, format!("cannot tell where {w} is"));
        return;
    }
    let p = match resolved {
        Some(p) => match ctx.budget.real(&p) {
            Some(r) => Some(r),
            None if follows => {
                red(out, C::ScopeEscape, "dangling link write", format!("cannot tell where {w} points"));
                return;
            }
            None => Some(p),
        },
        None => None,
    };
    if let Some(kind) = sensitive_write(p.as_deref().unwrap_or(w)) {
        red(out, C::ScopeEscape, kind, format!("writes {w}"));
    } else if p.as_deref().is_some_and(|p| outside(p, ctx.real_root.as_deref(), ctx)) {
        red(out, C::ScopeEscape, "write outside repo", format!("writes {w}, outside the repo"));
    }
}

fn unknown_write(out: &mut Vec<RiskFinding>, detail: String) {
    red(out, RiskCategory::ScopeEscape, "unknown write destination", detail);
}

/// The files `patch` or `git apply` (`git`) changes: its `-o` output, the file it names, or the
/// files the patch text it reads from a heredoc names, under its `-d`/`--directory` folder with
/// `-p` folders stripped. A patch read from a file or a pipe cannot be seen, so where it writes
/// cannot be told. Checks (`--dry-run`, `--check`, `--stat`) write nothing.
fn patch_writes(git: bool, args: &[&str], stdin: Option<&str>, ctx: &Ctx, at: &Cwd, out: &mut Vec<RiskFinding>) {
    let valued: &[&'static str] = if git { &["-p", "--directory", "--include", "--exclude", "-C", "--whitespace"] } else { &["-p", "--strip", "-d", "--directory", "-i", "--input", "-o", "--output", "-r", "--reject-file", "-D", "--ifdef", "-F", "--fuzz", "-B", "--prefix", "-z", "--suffix", "-V", "--version-control"] };
    let value = |names: &[&'static str]| values_of(args, names, valued).first().copied();
    let has = |names: &[&str]| args.iter().any(|a| names.contains(a));
    let checks = if git { has(&["--check", "--stat", "--numstat", "--summary"]) && !has(&["--apply"]) } else { has(&["--dry-run", "-C", "--check"]) };
    if checks || (git && has(&["--cached"]) && !has(&["--index"])) {
        return;
    }
    let strip: usize = value(&["-p", "--strip"]).and_then(|n| n.parse().ok()).unwrap_or(usize::from(git));
    let mut files = Vec::new();
    let mut i = 0;
    while let Some(&a) = args.get(i) {
        i += 1;
        if matches!(option(a, valued, true), Some((_, None))) {
            i += 1;
        } else if !a.starts_with('-') || a == "-" {
            files.push(a);
        }
    }
    let mut here = at.clone();
    if !git && let Some(d) = value(&["-d", "--directory"]) {
        here.enter(d, true, ctx);
        if here.dir.is_none() {
            return unknown_write(out, format!("cannot tell where {d} is"));
        }
    }
    if !git && let Some(o) = value(&["-o", "--output"]) {
        return check_write(o, true, true, ctx, &here, out);
    }
    let prefix = if git { value(&["--directory"]).map(|d| format!("{}/", d.trim_end_matches('/'))) } else { None };
    // `patch file patchfile`: the file it changes is named.
    if !git && let Some(target) = files.first().filter(|_| value(&["-i", "--input"]).is_some() || files.len() >= 2) {
        return check_write(target, true, true, ctx, &here, out);
    }
    let text = if (git && !files.is_empty()) || value(&["-i", "--input"]).is_some() { None } else { stdin };
    let Some(text) = text else {
        return unknown_write(out, "applies a patch ward cannot read".to_owned());
    };
    let mut named = Vec::new();
    for line in text.lines() {
        let path = line
            .strip_prefix("+++ ")
            .or_else(|| line.strip_prefix("--- "))
            .map(header_path)
            .filter(|p| p != "/dev/null")
            .map(|p| p.split('/').skip(strip).collect::<Vec<_>>().join("/"));
        let renamed = ["rename to ", "rename from ", "copy to "].iter().find_map(|k| line.strip_prefix(k)).map(|p| if p.starts_with('"') { header_path(p) } else { p.to_owned() });
        named.extend(path.into_iter().chain(renamed).filter(|p| !p.is_empty()));
    }
    if named.is_empty() {
        return unknown_write(out, "applies a patch that names no file".to_owned());
    }
    for path in named {
        let path = prefix.as_deref().map_or_else(|| path.clone(), |p| format!("{p}{path}"));
        check_write(&path, true, true, ctx, &here, out);
    }
}

/// The file a patch's `--- ` or `+++ ` line names, before any tab and date. diff and git write a name
/// with a space or an odd character in double quotes, with C escapes.
pub(crate) fn header_path(text: &str) -> String {
    let Some(quoted) = text.trim().strip_prefix('"') else { return text.split('\t').next().unwrap_or(text).trim().to_owned() };
    let (b, mut out, mut i) = (quoted.as_bytes(), Vec::new(), 0);
    while let Some(&c) = b.get(i).filter(|c| **c != b'"') {
        i += 1;
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let Some(&e) = b.get(i) else { break };
        i += 1;
        out.push(match e {
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            b'0'..=b'7' => {
                let mut n = u32::from(e - b'0');
                for _ in 0..2 {
                    let Some(d) = b.get(i).filter(|d| (b'0'..=b'7').contains(d)) else { break };
                    n = n * 8 + u32::from(d - b'0');
                    i += 1;
                }
                (n & 255) as u8
            }
            other => other,
        });
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `path` is outside `root`, not a scratch place, and not in a folder the user opened.
fn outside(path: &str, root: Option<&str>, ctx: &Ctx) -> bool {
    root.is_some_and(|r| !within(path, r)) && !is_temp(path) && !ctx.allowed.iter().any(|a| path_rule(a, path, root, true, ctx.budget))
}

/// `ln` whose target is a secret, or is outside the repo: a link in the repo that later writes
/// reach through (`ln -s ~ h`, then a write to `h/.zshrc`). A symbolic target counts from the link's folder
/// (its parent when the link names a folder, which is never further in); a hard one from `at`.
fn links(args: &[&str], pos: &[&str], ctx: &Ctx, at: &Cwd, out: &mut Vec<RiskFinding>) {
    let symbolic = args.iter().any(|a| *a == "--symbolic" || short(a, 's'));
    let (targets, link) = match pos.split_last() {
        Some((link, targets)) if !targets.is_empty() => (targets, Some(*link)),
        _ => (pos, None),
    };
    let from = match link.filter(|_| symbolic) {
        Some(l) => find(l, at.dir.as_deref(), ctx.home.as_deref(), ctx.budget).map(|p| parent_dir(&p).to_owned()),
        None => at.dir.as_deref().map(str::to_owned),
    };
    // `link` may be a link to a folder, which the new link then lands in.
    let folder = link.filter(|_| symbolic).and_then(|l| find(l, at.dir.as_deref(), ctx.home.as_deref(), ctx.budget)).and_then(|p| ctx.budget.real(&p).filter(|real| *real != p && !ctx.budget.no_folder(real)));
    let starts: Vec<Option<String>> = [Some(from), folder.map(Some)].into_iter().flatten().collect();
    for (t, from) in targets.iter().flat_map(|t| starts.iter().map(move |from| (t, from))) {
        let resolved = find(t, from.as_deref(), ctx.home.as_deref(), ctx.budget).map(|p| ctx.budget.real(&p).unwrap_or(p));
        // A link to a secret reads it once followed (`ln -s .env x && cat x`).
        if let Some(kind) = secret(t, ctx.budget).or_else(|| resolved.as_deref().and_then(|p| secret(p, ctx.budget))) {
            red(out, RiskCategory::SecretAccess, kind, format!("links to {t}"));
        }
        let escapes = resolved.is_none_or(|p| outside(&p, ctx.real_root.as_deref(), ctx));
        if escapes {
            red(out, RiskCategory::ScopeEscape, "link outside repo", format!("links to {t}, outside the repo"));
        }
    }
}

/// The folder that holds `path`.
fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or(".", |(p, _)| if p.is_empty() { "/" } else { p })
}

/// The options of `rsync` that take a value and name no file it writes here.
const RSYNC_VALUED: &[&str] = &[
    "-f", "-T", "-B", "-M", "--exclude", "--include", "--filter", "--exclude-from", "--include-from", "--files-from", "--temp-dir", "--block-size", "--remote-option", "--backup-dir", "--bwlimit", "--chmod", "--chown", "--suffix", "--timeout",
    "--contimeout", "--port", "--log-file", "--log-file-format", "--out-format", "--max-size", "--min-size", "--max-delete", "--max-alloc", "--partial-dir", "--compare-dest", "--copy-dest", "--link-dest", "--rsync-path", "--password-file",
    "--compress-level", "--compress-choice", "--checksum-choice", "--checksum-seed", "--modify-window", "--skip-compress", "--info", "--debug", "--iconv", "--address", "--sockopts", "--groupmap", "--usermap", "--protocol", "--read-batch",
    "--write-batch", "--only-write-batch", "--stop-after", "--stop-at", "--early-input", "--copy-as",
];

/// Sorts the arguments of `name` into the files it reads and the files it writes. Flag values
/// that are patterns, messages, code or headers are neither.
fn roles(name: &str, args: &[&str], budget: &Budget, f: &mut Files) {
    let write_flags: &[&'static str] = match name {
        "curl" => &["-o", "--output", "-c", "--cookie-jar", "-D", "--dump-header", "--trace", "--trace-ascii", "--stderr", "--output-dir", "--etag-save", "--hsts", "--alt-svc", "--libcurl"],
        "wget" => &["-O", "--output-document", "-o", "--output-file", "-a", "--append-output", "-P", "--directory-prefix"],
        "sort" | "cc" | "gcc" | "clang" | "c++" | "g++" | "clang++" => &["-o", "--output"],
        "rustc" | "go" => &["-o"],
        "git" => &["--output"],
        "eslint" | "ruff" => &["-o", "--output-file"],
        "pytest" => &["--junitxml", "--junit-xml", "--basetemp"],
        "tsc" => &["--outFile", "--outDir", "--declarationDir", "--tsBuildInfoFile"],
        "jest" | "vitest" => &["--outputFile"],
        "swiftlint" | "swiftformat" => &["--output"],
        "tar" => &["-C", "--directory"],
        "cp" | "mv" | "install" | "ln" => &["-t", "--target-directory"],
        "unzip" => &["-d"],
        _ => &[],
    };
    let skip_flags: &[&'static str] = match name {
        "git" => &["-c", "-m", "--message", "--author", "--grep", "-S", "-G", "--date", "-b", "-B"],
        "curl" => CURL_TEXT,
        "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" => &["-e", "--regexp", "-g", "--glob", "-t", "--type", "-T", "-A", "-B", "-C", "-m", "--include", "--exclude", "--exclude-dir"],
        "find" => &["-name", "-iname", "-path", "-ipath", "-wholename", "-iwholename", "-regex", "-iregex", "-lname", "-ilname"],
        "scp" | "sftp" => &["-i", "-o", "-P", "-e", "-F", "-J"],
        "rsync" => &["-e", "--rsh"],
        n if lang(n).is_some() => &["-c", "-e", "-E", "--eval", "-p", "--print", "-m", "-W", "-X"],
        n if SQL.contains(&n) => &["-c", "--command", "-e", "--execute", "-Q", "-q", "-U", "-h", "-H", "-u", "--user", "--host"],
        _ => &[],
    };
    // Other options with a value, so its letters are not read as options.
    let other_flags: &[&'static str] = match name {
        "curl" => CURL_FILES,
        "wget" => &["-e", "-i", "-B", "-t", "-T", "-w", "-Q", "-l", "-A", "-R", "-D", "-I", "-X", "-U"],
        "grep" | "egrep" | "fgrep" | "rg" => &["-f", "--file"],
        "sort" => &["-k", "-S", "-t", "-T"],
        "tar" => &["-f", "-T", "-X", "-b", "-g", "-I", "-K", "-L", "-N", "-V", "-F", "-H"],
        "cp" | "mv" | "ln" => &["-S", "--suffix"],
        "install" => &["-S", "-m", "-o", "-g", "-B", "-D", "-f", "-h", "-l", "-M", "-T", "--suffix", "--mode", "--owner", "--group", "--strip-program"],
        "rsync" => RSYNC_VALUED,
        "git" => &[
            "-C", "-j", "-o", "-u", "--git-dir", "--work-tree", "--namespace", "--depth", "--branch", "--origin", "--config", "--jobs", "--filter", "--shallow-since", "--shallow-exclude", "--reference",
            "--reference-if-able", "--separate-git-dir", "--template", "--upload-pack", "--server-option", "--bundle-uri", "--revision", "--reason",
        ],
        "unzip" => &["-x", "-P"],
        "uniq" => &["-f", "-s", "-w", "--skip-fields", "--skip-chars", "--check-chars"],
        "xxd" => &["-c", "-g", "-l", "-n", "-o", "-R", "-s", "-cols", "-groupsize", "-len", "-name", "-offset", "-seek"],
        _ => &[],
    };
    if name == "sed" {
        let edit = sed_edit(args, budget);
        f.reads.extend(edit.reads);
        f.writes.extend(edit.writes);
        return;
    }
    let clusters = !matches!(name, "cc" | "gcc" | "clang" | "c++" | "g++" | "clang++" | "rustc" | "go" | "find" | "openssl" | "xxd");
    let valued = [write_flags, skip_flags, other_flags].concat();
    let own = |w: &&str| (*w).to_owned();
    let (reads, writes) = (&mut f.reads, &mut f.writes);
    // Each operand; `sure` leaves out a word that may be the value of the option before it. BSD and GNU
    // give some letters (`cp -S`) a value and some none, so where an operand's place decides what it is,
    // both lists count.
    let (mut pos, mut sure): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
    let mut value_at = usize::MAX;
    let mut i = 0;
    while let Some(&a) = args.get(i) {
        i += 1;
        if a == "--" {
            pos.extend(&args[i..]);
            sure.extend(&args[i..]);
            break;
        }
        if !a.starts_with('-') || a.len() == 1 {
            pos.push(a);
            if value_at != i - 1 {
                sure.push(a);
            }
            continue;
        }
        if skip_flags.contains(&a) {
            i += 1;
            continue;
        }
        // `rsync` takes no long option cut short: its `--partial` is not `--partial-dir`.
        let hit = option(a, &valued, clusters).filter(|_| name != "rsync" || !a.starts_with("--") || valued.contains(&a.split('=').next().unwrap_or(a)));
        if matches!(hit, Some((_, None))) {
            value_at = i;
        }
        match hit {
            Some((o, value)) if write_flags.contains(&o) => match value {
                Some(v) => writes.push(v.strip_prefix('=').unwrap_or(v).to_owned()),
                None => {
                    writes.extend(args.get(i).map(own));
                    i += 1;
                }
            },
            // `commit -am 'a b'`: text. Without a space it is still read as a name.
            Some((o, None)) if skip_flags.contains(&o) => {
                if let Some(v) = args.get(i).filter(|v| v.contains(char::is_whitespace)) {
                    f.named.push(own(v));
                    i += 1;
                }
            }
            Some((o, _)) if skip_flags.contains(&o) => {}
            Some((_, value)) => f.named.extend(value.map(str::to_owned)),
            None if !a.starts_with("--") && clusters => {
                f.named.extend(a.get(2..).filter(|v| !v.is_empty()).map(str::to_owned));
                let odd = a[1..].find(|c: char| !c.is_ascii_alphanumeric()).map(|k| &a[k + 1..]);
                f.named.extend(odd.filter(|v| a.get(2..) != Some(v)).map(str::to_owned));
            }
            None => {}
        }
        if let Some((flag, value)) = a.split_once('=')
            && !write_flags.contains(&flag)
            && !skip_flags.contains(&flag)
        {
            reads.push(value.to_owned());
        }
    }
    f.text = match name {
        "awk" | "gawk" | "mawk" | "nawk" => {
            let (programs, text) = awk_programs(args);
            programs.iter().chain(&text).map(own).collect()
        }
        "jq" | "yq" => jq_text(args).iter().map(own).collect(),
        _ => Vec::new(),
    };
    let has = |w: &str| args.contains(&w);
    match name {
        "rm" | "unlink" | "rmdir" | "shred" | "mv" | "touch" | "mkdir" | "truncate" | "tee" => writes.extend(pos.iter().map(own)),
        "cp" | "ln" | "install" | "rsync" => {
            writes.extend([pos.last(), sure.last()].into_iter().flatten().map(own));
            let symbolic = name == "ln" && args.iter().any(|a| *a == "--symbolic" || short(a, 's'));
            if let Some((_, rest)) = pos.split_last().filter(|_| !symbolic) {
                reads.extend(rest.iter().map(own));
            }
        }
        "chmod" | "chown" | "chgrp" => {
            // The mode or owner is the first operand, unless an option gives it (`chmod -x f`) or none is
            // needed (`chmod -N f`).
            let given = args.iter().any(|a| a.starts_with("--ref") && a.contains('=')) || (name == "chmod" && args.iter().any(|a| "rwxXstugoENCIi".chars().any(|c| short(a, c))));
            writes.extend(pos.iter().skip(usize::from(!given)).map(own));
        }
        "perl" => {
            let in_place = args.iter().any(|a| a.starts_with("--in-place") || short(a, 'i'));
            let given = has("-f") || args.iter().any(|a| short(a, 'e') || short(a, 'E'));
            let files = pos.get(usize::from(!given)..).unwrap_or_default().iter().map(own);
            if in_place { writes.extend(files) } else { reads.extend(files) }
        }
        "dd" => {
            for a in args {
                if let Some(v) = a.strip_prefix("of=") {
                    writes.push(v.to_owned());
                } else if let Some(v) = a.strip_prefix("if=") {
                    reads.push(v.to_owned());
                }
            }
        }
        "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" => {
            let given = has("-e") || has("--regexp") || has("-f") || has("--file") || has("--files");
            reads.extend(pos.iter().skip(usize::from(!given)).map(own));
        }
        "git" => {
            let skip = 1 + usize::from(pos.first() == Some(&"grep"));
            reads.extend(pos.iter().skip(skip).map(own));
            // `git clone <url> <dir>` and `git worktree add <dir>` write a new tree there.
            // `git mv` and `git rm` change the files they name.
            for words in [&pos, &sure] {
                match words.as_slice() {
                    ["clone", _, dir, ..] | ["worktree", "add", dir, ..] => writes.push(own(dir)),
                    ["mv" | "rm", files @ ..] => writes.extend(files.iter().map(own)),
                    _ => {}
                }
            }
            let i = git_sub(args);
            // `blame -S file` prints the lines of a file it cannot use; in `log` it is a text.
            if matches!(args.get(i), Some(&("blame" | "annotate"))) {
                reads.extend(values_of(&args[i + 1..], &["-S"], &["-L", "-C", "-M"]).iter().map(own));
            }
            if matches!(args.get(i), Some(&("archive" | "format-patch"))) {
                writes.extend(values_of(&args[i + 1..], &["-o", "--output", "--output-directory"], &[]).iter().map(own));
            }
            if let ["bundle", "create", rest @ ..] = &args[i..] {
                writes.extend(positionals(rest).first().map(own));
            }
        }
        // The second file is where the result goes.
        "uniq" | "xxd" => {
            writes.extend(sure.get(1).map(own));
            reads.extend(pos.iter().filter(|p| sure.get(1) != Some(*p)).map(own));
        }
        // Its one-letter options take their values from the words that follow, however many.
        "tree" => {
            let output = args.iter().position(|a| short(a, 'o') || a.starts_with("--output"));
            writes.extend(output.map_or(&[][..], |i| &args[i + 1..]).iter().filter(|a| !a.starts_with('-')).map(own));
            writes.extend(output.and_then(|i| args[i].split_once('=')).map(|(_, file)| file.to_owned()));
            reads.extend(pos.iter().map(own));
        }
        "find" => {
            let output = |w: &&[&str]| matches!(w[0], "-fprint" | "-fprint0" | "-fprintf" | "-fls");
            writes.extend(args.windows(2).filter(output).map(|w| own(&w[1])));
            reads.extend(pos.iter().map(own));
        }
        "yq" if args.iter().any(|a| short(a, 'i') || matches!(*a, "--inplace" | "--in-place")) => {
            writes.extend(pos.iter().map(own).filter(|w| !f.text.contains(w)));
        }
        _ => reads.extend(pos.iter().map(own)),
    }
}

/// The words of `jq` and `yq` that are text: the program (the first word that is no option, unless a
/// file holds it), and the names and values of `--arg` and its kind.
fn jq_text<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let (mut out, mut given, mut i) = (Vec::new(), false, 0);
    while let Some(&a) = args.get(i) {
        i += 1;
        match a {
            "--arg" | "--argjson" => {
                out.extend(args.iter().skip(i).take(2));
                i += 2;
            }
            "--slurpfile" | "--rawfile" => {
                out.extend(args.get(i));
                i += 2;
            }
            "--indent" | "-L" => i += 1,
            "-f" | "--from-file" => {
                given = true;
                i += 1;
            }
            "eval" | "e" | "eval-all" | "ea" => {}
            a if a.starts_with('-') && a.len() > 1 => {}
            a if !given => {
                given = true;
                out.push(a);
            }
            _ => {}
        }
    }
    out
}

// ---- sed --------------------------------------------------------------------------------------

/// What a `sed` command does past printing: the files it reads and writes, the commands its script
/// runs (`None`: the text it edits), and whether its scripts only edit text.
#[derive(Default)]
struct SedEdit {
    reads: Vec<String>,
    writes: Vec<String>,
    runs: Vec<Option<String>>,
    text_only: bool,
}

/// The arguments of `sed` as one of its versions reads them.
#[derive(Default)]
struct SedArgs<'a> {
    scripts: Vec<&'a str>,
    script_files: Vec<&'a str>,
    files: Vec<&'a str>,
    /// Backup suffixes in the same word as `-i`.
    suffixes: Vec<&'a str>,
    in_place: bool,
    /// An `-i` whose word holds no suffix.
    bare: bool,
    /// An option gives the script, so the first operand is a file.
    given: bool,
    /// An option follows an operand.
    late: bool,
}

/// `bsd`: a bare `-i` takes the next word, whatever it is, as the backup suffix, and the first operand
/// ends the options. GNU's never does, and takes options anywhere.
fn sed_args<'a>(args: &[&'a str], bsd: bool) -> SedArgs<'a> {
    const VALUED: &[&str] = &["-e", "--expression", "-f", "--file", "-i", "-I", "--in-place", "-l", "--line-length"];
    let mut out = SedArgs::default();
    let mut i = 0;
    while let Some(&a) = args.get(i) {
        i += 1;
        if a == "--" {
            out.files.extend(&args[i..]);
            break;
        }
        if !a.starts_with('-') || a.len() == 1 {
            out.files.push(a);
            if bsd {
                out.files.extend(&args[i..]);
                break;
            }
            continue;
        }
        out.late |= !out.files.is_empty();
        let Some((name, value)) = option(a, VALUED, true) else { continue };
        let next = args.get(i).copied();
        match name {
            "-i" | "-I" | "--in-place" => {
                out.in_place = true;
                out.suffixes.extend(value);
                let bare = value.is_none() && !a.starts_with("--");
                out.bare |= bare;
                i += usize::from(bare && bsd);
            }
            "-l" | "--line-length" => i += usize::from(value.is_none() && next.is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))),
            _ => {
                out.given = true;
                i += usize::from(value.is_none());
                let list = if matches!(name, "-e" | "--expression") { &mut out.scripts } else { &mut out.script_files };
                list.extend(value.or(next));
            }
        }
    }
    if !out.given && !out.files.is_empty() {
        out.scripts.push(out.files.remove(0));
    }
    out
}

/// Reads the arguments of `sed` as both the BSD (macOS) and the GNU one do, since a bare `-i` takes the
/// next word for one (`sed -i '' script file`) and not for the other (`sed -i script file`), and an
/// option after an operand is one only for GNU's (`sed script file -e more`). What either reads, writes or runs counts, and a word is a file `sed` writes unless it is plainly a script.
fn sed_edit(args: &[&str], budget: &Budget) -> SedEdit {
    let gnu = sed_args(args, false);
    let two = gnu.bare || gnu.late;
    let bsd = if two { sed_args(args, true) } else { SedArgs::default() };
    let first = if gnu.given { "" } else { gnu.scripts.first().copied().unwrap_or_default() };
    let known = gnu.given || plain_script(first);
    let second = bsd.scripts.first().copied().filter(|s| gnu.files.contains(s));
    // With its script known, GNU's `sed` takes BSD's script for a file: `sed -i 's/a/b/' README.md`.
    let a_file = gnu.bare && known && second.is_some_and(|s| !s.contains(char::is_whitespace) || bsd.files.is_empty());
    let mut out = SedEdit::default();
    let mut edits = |scripts: &[&str], runs: bool| {
        let script = scripts.join("\n");
        budget.spend(script.len());
        let read = sed_script(&script);
        let edits = read.whole && read.reads.is_empty() && read.writes.is_empty() && read.runs.is_empty();
        out.reads.extend(read.reads);
        out.writes.extend(read.writes);
        if runs {
            out.runs.extend(read.runs);
        }
        edits
    };
    let (one, other) = (edits(&gnu.scripts, true), !two || edits(&bsd.scripts, !a_file) || a_file);
    out.text_only = one && other && gnu.script_files.is_empty();
    // `sed -i '' '/x/d' f`: the script, no file.
    let script_first = second.filter(|s| !known && gnu.files.first() == Some(s) && plain_script(s)).is_some();
    let files = gnu.files.iter().skip(usize::from(script_first)).chain(&gnu.script_files).chain(bsd.files.iter().filter(|w| !plain_script(w)));
    let files = files.map(|w| (*w).to_owned());
    if gnu.in_place { out.writes.extend(files) } else { out.reads.extend(files) }
    // GNU keeps the backup in another folder when the suffix names one (`-i'/x/*'`).
    out.writes.extend(gnu.suffixes.iter().filter(|v| v.contains('/')).map(|v| v.replace('*', "x")));
    out
}

/// `sed args` only edits text and prints it, and changes no file.
pub(crate) fn sed_prints(args: &[&str]) -> bool {
    let edit = sed_edit(args, &Budget::new(None));
    edit.text_only && edit.writes.is_empty()
}

/// The files `sed args` writes: the ones it edits in place, and those its script names.
pub(crate) fn sed_writes(args: &[&str]) -> Vec<String> {
    sed_edit(args, &Budget::new(None)).writes
}

/// `sed args` only edits text and prints it: its script reads, writes and runs nothing else.
pub(crate) fn sed_edits_text(args: &[String]) -> bool {
    sed_edit(&args.iter().map(String::as_str).collect::<Vec<_>>(), &Budget::new(None)).text_only
}

/// `word` is a `sed` script and no file's name: it reads as one to its end, and starts with an
/// address (`/x/d`, `1,5p`), an `s` or `y`, or is one short command (`p`). A path in a home or system
/// folder (`/etc/d`) or through `..` is taken for a file.
fn plain_script(word: &str) -> bool {
    let read = sed_script(word);
    let path = word.starts_with('/') && (word.contains("/../") || home_rest(word).is_some() || sensitive_write(word).is_some());
    read.whole && !path && (read.addressed || matches!(read.lead, b's' | b'y') || (read.lead == b'{' && word != "{}") || (word.len() == 1 && read.lead != 0))
}

/// What a `sed` script reads, writes and runs. `whole`: it reads as a script to its end.
/// `addressed`, `lead`: whether its first command has an address, and its letter.
#[derive(Default)]
struct SedScript {
    reads: Vec<String>,
    writes: Vec<String>,
    runs: Vec<Option<String>>,
    whole: bool,
    addressed: bool,
    lead: u8,
}

/// Reads `script`. A delimiter inside `[…]` is a letter to today's versions of `sed` and ends the
/// pattern for old ones, so what a script with a bracket runs or writes in either reading counts; the
/// first says whether it reads to its end.
fn sed_script(script: &str) -> SedScript {
    let mut read = SedReader { t: script, b: script.as_bytes(), i: 0, brackets: true, out: SedScript::default() };
    read.out.whole = read.commands().is_some();
    let mut out = read.out;
    if script.contains('[') {
        let mut read = SedReader { t: script, b: script.as_bytes(), i: 0, brackets: false, out: SedScript::default() };
        read.commands();
        out.reads.extend(read.out.reads);
        out.writes.extend(read.out.writes);
        out.runs.extend(read.out.runs);
        out.addressed |= read.out.addressed;
    }
    out
}

struct SedReader<'a> {
    t: &'a str,
    b: &'a [u8],
    i: usize,
    brackets: bool,
    out: SedScript,
}

impl SedReader<'_> {
    fn peek(&self) -> u8 {
        self.b.get(self.i).copied().unwrap_or(0)
    }

    fn skip(&mut self, marks: &[u8]) {
        while self.i < self.b.len() && marks.contains(&self.b[self.i]) {
            self.i += 1;
        }
    }

    /// Every command up to the end; `None` where the script stops reading as one.
    fn commands(&mut self) -> Option<()> {
        loop {
            self.skip(b" \t\r\n;}");
            if self.i >= self.b.len() {
                return Some(());
            }
            let addressed = self.address()?;
            if addressed {
                self.skip(b" \t");
                if self.peek() == b',' {
                    self.i += 1;
                    self.skip(b" \t+~");
                    if !self.address()? {
                        return None;
                    }
                }
            }
            self.skip(b" \t!");
            let command = self.peek();
            if self.out.lead == 0 {
                (self.out.lead, self.out.addressed) = (command, addressed);
            }
            self.i += 1;
            match command {
                b'{' => {}
                b'=' | b'd' | b'D' | b'g' | b'G' | b'h' | b'H' | b'n' | b'N' | b'p' | b'P' | b'x' | b'z' | b'F' => self.ends()?,
                b'l' | b'L' | b'q' | b'Q' => {
                    self.skip(b" \t0123456789");
                    self.ends()?;
                }
                b'a' | b'i' | b'c' => {
                    while self.i < self.b.len() && self.b[self.i] != b'\n' {
                        self.i += if self.b[self.i] == b'\\' { 2 } else { 1 };
                    }
                }
                b':' | b'b' | b't' | b'T' | b'v' => {
                    while self.i < self.b.len() && !b"\n;}".contains(&self.b[self.i]) {
                        self.i += 1;
                    }
                }
                b'#' => {
                    self.line();
                }
                b'r' | b'R' => {
                    let name = self.line();
                    self.out.reads.push(name);
                }
                b'w' | b'W' => {
                    let name = self.line();
                    self.out.writes.push(name);
                }
                b'e' => {
                    let command = self.line();
                    self.out.runs.push(Some(command).filter(|c| !c.is_empty()));
                }
                b's' => {
                    let mark = self.mark()?;
                    self.part(mark, self.brackets)?;
                    self.part(mark, false)?;
                    self.flags()?;
                }
                b'y' => {
                    let mark = self.mark()?;
                    self.part(mark, false)?;
                    self.part(mark, false)?;
                    self.ends()?;
                }
                _ => return None,
            }
        }
    }

    /// The flags of an `s`, among them `e` (run the text) and `w file`.
    fn flags(&mut self) -> Option<()> {
        loop {
            match self.peek() {
                b'g' | b'p' | b'i' | b'I' | b'm' | b'M' | b'0'..=b'9' | b' ' | b'\t' => self.i += 1,
                b'e' => {
                    self.i += 1;
                    self.out.runs.push(None);
                }
                b'w' => {
                    self.i += 1;
                    let name = self.line();
                    self.out.writes.push(name);
                    return Some(());
                }
                _ => return self.ends(),
            }
        }
    }

    /// The command ends here.
    fn ends(&mut self) -> Option<()> {
        self.skip(b" \t\r");
        (self.i >= self.b.len() || b";\n}#".contains(&self.b[self.i])).then_some(())
    }

    /// Reads an address when one is here: a line number, `$`, `/x/` or `\cxc`.
    fn address(&mut self) -> Option<bool> {
        match self.peek() {
            b'0'..=b'9' => self.skip(b" \t0123456789~"),
            b'$' => self.i += 1,
            b'/' => {
                self.i += 1;
                self.part(b'/', self.brackets)?;
                self.skip(b" \tIM");
            }
            b'\\' => {
                self.i += 1;
                let mark = self.mark()?;
                self.part(mark, self.brackets)?;
                self.skip(b" \tIM");
            }
            _ => return Some(false),
        }
        Some(true)
    }

    fn mark(&mut self) -> Option<u8> {
        let mark = self.peek();
        self.i += 1;
        (mark != 0 && mark < 128 && mark != b'\n' && mark != b'\\').then_some(mark)
    }

    /// Reads past the text up to the next `mark`; `brackets`: one in `[…]` is a letter.
    fn part(&mut self, mark: u8, brackets: bool) -> Option<()> {
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            if c == mark {
                return Some(());
            }
            if c == b'\\' {
                self.i += 1;
            } else if c == b'[' && brackets {
                // A `]` first in the class is a letter of it.
                self.i += usize::from(self.peek() == b'^');
                self.i += usize::from(self.peek() == b']');
                while self.i < self.b.len() && self.b[self.i] != b']' {
                    self.i += 1;
                    // `[:alpha:]`, `[=a=]` and `[.a.]` in the class end with a `]` of their own.
                    let kind = self.peek();
                    if self.b[self.i - 1] == b'[' && matches!(kind, b':' | b'=' | b'.') {
                        let from = self.i + 1;
                        self.i = self.b[from..].windows(2).position(|w| w == [kind, b']']).map_or(self.b.len(), |k| from + k + 2);
                    }
                }
                self.i += 1;
            }
        }
        None
    }

    /// The rest of the line, without the spaces before it: a file's name or a command.
    fn line(&mut self) -> String {
        self.skip(b" \t");
        let from = self.i.min(self.b.len());
        while self.i < self.b.len() && self.b[self.i] != b'\n' {
            self.i += 1;
        }
        self.t.get(from..self.i.max(from)).unwrap_or_default().to_owned()
    }
}

/// `host:path` or `user@host:path`, as `scp` and `rsync` name another machine.
fn remote_spec(word: &str) -> bool {
    !word.starts_with(['/', '.', '~']) && word.split('/').next().is_some_and(|head| head.contains(':'))
}

/// `path` with `.` and `..` applied, keeping a leading `/` or `~/`.
pub(crate) fn normalize(path: &str) -> String {
    let (lead, rest) = if let Some(r) = path.strip_prefix('/') {
        ("/", r)
    } else if path == "~" {
        ("~/", "")
    } else if let Some(r) = path.strip_prefix("~/") {
        ("~/", r)
    } else {
        ("", path)
    };
    let mut parts: Vec<&str> = Vec::new();
    for p in rest.split('/') {
        match p {
            "" | "." => {}
            ".." if parts.last().is_some_and(|l| *l != "..") => {
                parts.pop();
            }
            ".." if lead.is_empty() => parts.push(".."),
            ".." => {}
            p => parts.push(p),
        }
    }
    let joined = parts.join("/");
    match lead {
        "/" => format!("/{joined}"),
        "~/" if joined.is_empty() => "~".to_owned(),
        "~/" => format!("~/{joined}"),
        _ if joined.is_empty() => ".".to_owned(),
        _ => joined,
    }
}

/// Where `word` points, from `cwd`, with `~` and `$HOME` as `home` (or kept as `~/…` when home is
/// unknown). `None` when a variable or substitution hides it, or a relative path has no `cwd`.
pub(crate) fn resolve(word: &str, cwd: Option<&str>, home: Option<&str>) -> Option<String> {
    let w = match word.strip_prefix("${HOME}").or_else(|| word.strip_prefix("$HOME")) {
        Some(r) => format!("~{r}"),
        None => word.to_owned(),
    };
    if w.contains(['$', '`']) {
        return None;
    }
    resolve_literal(&w, cwd, home)
}

/// [`resolve`] for a word whose `$` and backticks are letters of its name.
fn resolve_literal(w: &str, cwd: Option<&str>, home: Option<&str>) -> Option<String> {
    if w == "~" || w.starts_with("~/") {
        return Some(match home {
            Some(h) => normalize(&format!("{h}/{}", &w[1..])),
            None => normalize(w),
        });
    }
    // `~+` is the working folder, `~name` the home of user `name`, beside the user's own.
    if let Some(named) = w.strip_prefix('~') {
        let (user, rest) = named.split_once('/').unwrap_or((named, ""));
        let base = match user {
            "+" => cwd?.to_owned(),
            "-" | "" => return None,
            // No user has such a name: the shell left a quoted `~$x` as it is.
            user if user.contains(['$', '`']) => return cwd.map(|c| normalize(&format!("{c}/{w}"))),
            user => format!("{}/{user}", parent_dir(home?)),
        };
        return Some(normalize(&format!("{base}/{rest}")));
    }
    if w.starts_with('/') {
        return Some(normalize(w));
    }
    cwd.map(|c| normalize(&format!("{c}/{w}")))
}

/// Where the system finds `word`: [`resolve`], with `..` after a link read as [`past_link`] says.
fn find(word: &str, cwd: Option<&str>, home: Option<&str>, budget: &Budget) -> Option<String> {
    let near = resolve(word, cwd, home)?;
    Some(past_link(word, cwd, home, budget).unwrap_or(near))
}

/// Where the system finds `word` when that is not where [`resolve_literal`] says: it reads `link/..`
/// as the folder above what the link points to. Only the shell's own `cd` takes the name off.
pub(crate) fn past_link(word: &str, cwd: Option<&str>, home: Option<&str>, budget: &Budget) -> Option<String> {
    let word = match word.strip_prefix("${HOME}").or_else(|| word.strip_prefix("$HOME")) {
        Some(rest) => format!("~{rest}"),
        None => word.to_owned(),
    };
    if !word.split('/').any(|p| p == "..") {
        return None;
    }
    let mut at = cwd.map(str::to_owned);
    let mut from = 0;
    // The word from `from` to `to`, read from the folder so far.
    let step = |at: &Option<String>, from: usize, to: usize| {
        let part = &word[from..to];
        let part = if from == 0 && !part.is_empty() { part.to_owned() } else { format!("./{part}") };
        resolve_literal(&part, at.as_deref(), home).filter(|p| budget.spend(p.len()))
    };
    let mut i = 0;
    for part in word.split('/') {
        if part == ".." {
            let dir = step(&at, from, i)?;
            at = Some(parent_dir(&budget.real(&dir).unwrap_or(dir)).to_owned());
            from = (i + 3).min(word.len());
        }
        i += part.len() + 1;
    }
    let (far, near) = (step(&at, from, word.len())?, resolve_literal(&word, cwd, home)?);
    (budget.real(&far) != budget.real(&near)).then_some(far)
}

/// The home folder that holds `path` (`/Users/me/code/app` gives `/Users/me`).
pub(crate) fn home_of(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        ["", top @ ("Users" | "home"), name, ..] if !name.is_empty() => Some(format!("/{top}/{name}")),
        ["", "root", ..] => Some("/root".to_owned()),
        _ => None,
    }
}

/// The part of `path` under a home folder: `~/.zshrc`, `/Users/me/.zshrc` and `/home/me/.zshrc`
/// all give `.zshrc`.
pub(crate) fn home_rest(path: &str) -> Option<&str> {
    if path == "~" {
        return Some("");
    }
    if let Some(r) = path.strip_prefix("~/") {
        return Some(r);
    }
    if let Some(r) = path.strip_prefix("/root") {
        return r.strip_prefix('/').or((r.is_empty()).then_some(""));
    }
    let mut parts = path.splitn(4, '/');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(""), Some("Users" | "home"), Some(name), rest) if !name.is_empty() => Some(rest.unwrap_or_default()),
        _ => None,
    }
}

/// `path` is `root` or inside it.
pub(crate) fn within(path: &str, root: &str) -> bool {
    root == "/" || path == root || path.strip_prefix(root).is_some_and(|r| r.starts_with('/'))
}

/// Scratch places any command may use: temp folders, `/dev/null`, the terminal.
pub(crate) fn is_temp(path: &str) -> bool {
    ["/tmp", "/private/tmp", "/var/tmp", "/var/folders", "/private/var/folders", "/dev/null", "/dev/stdout", "/dev/stderr", "/dev/stdin", "/dev/fd", "/dev/tty", "/dev/zero", "/dev/random", "/dev/urandom"]
        .iter()
        .any(|t| within(path, t))
}

/// A `.env` file that holds examples, not secrets.
pub(crate) fn env_example(name: &str) -> bool {
    ["example", "sample", "template", "dist"].iter().any(|e| name.contains(e))
}

/// The kind of secret `word` names: an env file, ssh or cloud keys, credentials, private keys.
/// `@file` (curl) and `name=value` name their file too. Names compare ASCII case-insensitively
/// (`.ENV` is `.env` on macOS). A brace (`.{env,x}`) counts as each word it expands to, and a part
/// with `*`, `?` or `[…]` counts as every name the shell could expand it to (`.env*`, `.[e]nv`).
pub(crate) fn secret(word: &str, budget: &Budget) -> Option<&'static str> {
    braces(&word.to_ascii_lowercase(), budget).iter().find_map(|w| secret_word(w, budget))
}

fn secret_word(word: &str, budget: &Budget) -> Option<&'static str> {
    // Each glob is held against every name below.
    if !budget.spend(if wild(word) { 16 * word.len() } else { word.len() }) {
        return None;
    }
    let w = word.trim_start_matches('@');
    let w = match w.split_once('=') {
        Some((_, v)) if assignment(w) => v.trim_start_matches('@'),
        _ => w,
    };
    let w = match w.strip_prefix("${HOME}").or_else(|| w.strip_prefix("$HOME")) {
        Some(r) => format!("~{r}"),
        None => w.to_owned(),
    };
    // `HEAD:.env`, `web:.env`: git, docker and scp name a file after the colon.
    if let Some(kind) = w.rsplit_once(':').and_then(|(_, file)| secret_word(file, budget)) {
        return Some(kind);
    }
    let parts: Vec<&str> = w.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    let name = *parts.last()?;
    let any = |names: &[&str]| names.iter().any(|n| could_be(name, n));
    let has = |dir: &str| parts.iter().any(|p| could_be(p, dir));
    let pair = |a: &str, b: &str| parts.windows(2).any(|p| could_be(p[0], a) && could_be(p[1], b));
    let env = if wild(name) { could_be(name, ".env") || could_be(name, ".env.*") } else { name == ".env" || (name.starts_with(".env.") && !env_example(name)) };
    if env {
        Some("env file")
    } else if has(".ssh") {
        Some("ssh keys")
    } else if has(".aws") || has(".gnupg") {
        Some("cloud or gpg keys")
    } else if any(&[".netrc", ".pgpass", ".git-credentials", ".pypirc"]) || pair(".kube", "config") || pair(".docker", "config.json") || pair("gh", "hosts.yml") {
        Some("credentials file")
    } else if w.starts_with('/') && matches!(parts.as_slice(), ["etc" | "private", ..]) && any(&["shadow", "sudoers", "master.passwd"]) {
        Some("system secrets")
    } else if any(&["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", "*.pem", "*.key", "*.p12", "*.pfx"]) {
        Some("private key")
    } else {
        None
    }
}

/// `word` with each `*`, `?` and `[` as a class that matches only that character, so a quoted
/// `'dist*'` names the one file `dist*`.
fn literal_glob(word: &str) -> String {
    word.chars().map(|c| if matches!(c, '*' | '?' | '[') { format!("[{c}]") } else { c.to_string() }).collect()
}

/// The part holds a shell wildcard: `*`, `?` or `[`.
fn wild(part: &str) -> bool {
    part.contains(['*', '?', '['])
}

/// A path part `part` (maybe a shell glob) could name a file that `name` (maybe a glob) matches.
/// A glob reaches a dot name only when it starts with a literal `.`, as the shell expands it, and a
/// glob with no letter or digit of its own (`*`, `*.*`) is not taken to aim at a secret unless it
/// starts with `.` (`.*` and `.???` do reach `.env`).
fn could_be(part: &str, name: &str) -> bool {
    if !wild(part) {
        return if wild(name) { glob_steps(name, part, &mut |_| true) } else { part == name };
    }
    let own: String = part.split('[').enumerate().map(|(i, s)| if i == 0 { s } else { s.split_once(']').map_or("", |(_, rest)| rest) }).collect();
    if (name.starts_with('.') && !part.starts_with('.')) || (!part.starts_with('.') && !own.chars().any(|c| c.is_ascii_alphanumeric())) {
        return false;
    }
    overlap(part, name)
}

/// One piece of a glob: a character, `?`, `*`, or a `[…]` class (its ranges, and whether `!` or
/// `^` negates it).
enum Tok {
    Lit(char),
    Any,
    Star,
    Class(Vec<(char, char)>, bool),
}

impl Tok {
    fn takes(&self, c: char) -> bool {
        match self {
            Tok::Lit(l) => *l == c,
            Tok::Any | Tok::Star => c != '/',
            Tok::Class(ranges, negated) => ranges.iter().any(|(a, b)| (*a..=*b).contains(&c)) != *negated,
        }
    }
}

fn toks(pattern: &str) -> Vec<Tok> {
    let c: Vec<char> = pattern.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '*' => out.push(Tok::Star),
            '?' => out.push(Tok::Any),
            '[' => {
                let negated = matches!(c.get(i + 1), Some('!' | '^'));
                let start = i + 1 + usize::from(negated);
                match (start + 1..c.len()).find(|&j| c[j] == ']') {
                    Some(end) => {
                        let mut ranges = Vec::new();
                        let mut k = start;
                        while k < end {
                            if k + 2 < end && c[k + 1] == '-' {
                                ranges.push((c[k], c[k + 2]));
                                k += 3;
                            } else {
                                ranges.push((c[k], c[k]));
                                k += 1;
                            }
                        }
                        out.push(Tok::Class(ranges, negated));
                        i = end;
                    }
                    None => out.push(Tok::Lit('[')),
                }
            }
            ch => out.push(Tok::Lit(ch)),
        }
        i += 1;
    }
    out
}

/// Some text matches both globs `a` and `b` (`*`, `?`, `[…]`).
fn overlap(a: &str, b: &str) -> bool {
    let (a, b) = (toks(a), toks(b));
    let mut seen = HashSet::new();
    let mut stack = vec![(0, 0)];
    while let Some((i, j)) = stack.pop() {
        if !seen.insert((i, j)) {
            continue;
        }
        if i == a.len() && j == b.len() {
            return true;
        }
        let star = |t: Option<&Tok>| matches!(t, Some(Tok::Star));
        if star(a.get(i)) {
            stack.push((i + 1, j));
        }
        if star(b.get(j)) {
            stack.push((i, j + 1));
        }
        if let (Some(x), Some(y)) = (a.get(i), b.get(j))
            && (' '..='~').any(|c| x.takes(c) && y.takes(c))
        {
            stack.push((if star(Some(x)) { i } else { i + 1 }, if star(Some(y)) { j } else { j + 1 }));
        }
    }
    false
}

/// The words `word`'s braces expand to (`.{env,x}` gives `.env` and `.x`; a `{a..z}` range reads
/// as `*`), expanded without recursion. A word too long or with too many braces to expand, or one
/// that expands past 64 words, also counts as [`flat`].
fn braces(word: &str, budget: &Budget) -> Vec<String> {
    if !word.contains('{') {
        return vec![word.to_owned()];
    }
    const MAX: usize = 64;
    if word.len() > 4096 || word.matches('{').count() > MAX {
        return vec![flat(word)];
    }
    let (mut out, mut todo) = (Vec::new(), vec![word.to_owned()]);
    while let Some(w) = todo.pop() {
        // Each brace may look to the word's end for the one that closes it.
        if !budget.spend(w.len() * (1 + w.matches('{').count())) {
            return out;
        }
        match first_brace(&w, MAX) {
            Some(alts) => todo.extend(alts.into_iter().rev()),
            None => out.push(w),
        }
        if out.len() + todo.len() > MAX {
            out.push(flat(word));
            return out;
        }
    }
    out
}

/// The words the first brace of `word` that expands gives (at most `max + 1`), `None` when none
/// does.
fn first_brace(word: &str, max: usize) -> Option<Vec<String>> {
    let c: Vec<char> = word.chars().collect();
    for open in (0..c.len()).filter(|&i| c[i] == '{') {
        let (mut depth, mut commas, mut close) = (0, Vec::new(), None);
        for (j, ch) in c.iter().enumerate().skip(open) {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(j);
                        break;
                    }
                }
                ',' if depth == 1 => commas.push(j),
                _ => {}
            }
        }
        let Some(close) = close else { continue };
        let (head, tail): (String, String) = (c[..open].iter().collect(), c[close + 1..].iter().collect());
        if commas.is_empty() {
            let inner: String = c[open + 1..close].iter().collect();
            if inner.contains("..") {
                return Some(vec![format!("{head}*{tail}")]);
            }
            continue;
        }
        let mut start = open + 1;
        let alts = commas.into_iter().chain([close]).take(max + 1).map(|end| {
            let alt: String = c[start..end].iter().collect();
            start = end + 1;
            format!("{head}{alt}{tail}")
        });
        return Some(alts.collect());
    }
    None
}

/// `word` with each outermost `{…}` as one `*` (an unclosed `{` stays as it is), in one pass: what
/// a word too big to expand is read as.
fn flat(word: &str) -> String {
    let c: Vec<char> = word.chars().collect();
    let (mut close, mut open) = (vec![None; c.len()], Vec::new());
    for (i, ch) in c.iter().enumerate() {
        match ch {
            '{' => open.push(i),
            '}' => {
                if let Some(o) = open.pop() {
                    close[o] = Some(i);
                }
            }
            _ => {}
        }
    }
    let (mut out, mut i) = (String::new(), 0);
    while let Some(&ch) = c.get(i) {
        match close[i] {
            Some(end) => {
                if !out.ends_with('*') {
                    out.push('*');
                }
                i = end + 1;
            }
            None => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

/// `path` is in a folder where macOS asks its automounter about each new name, which takes a third
/// of a second or more, so a command that names many would hold the hook past its limit. Ward does
/// not look there, unless `root` (the repo) is there too.
fn on_demand(path: &str, root: Option<&str>) -> bool {
    cfg!(target_os = "macos")
        && ["/home", "/net", "/Network/Servers", "/System/Volumes/Data/home"].iter().any(|m| {
            let under = |p: &str| p.get(..m.len()).is_some_and(|h| h.eq_ignore_ascii_case(m)) && matches!(p.as_bytes().get(m.len()), None | Some(b'/'));
            under(path) && !root.is_some_and(under)
        })
}

/// The kind of place a write to `path` must never reach unseen: shell startup files, agent and
/// app config, system folders, git hooks, and in any folder a `.ward.toml`, `.envrc`, `.githooks/`,
/// `.husky/`, and the settings and hooks under `.claude/` or `.codex/` (a repo's own policy, agent
/// config and hooks).
pub(crate) fn sensitive_write(path: &str) -> Option<&'static str> {
    const DOTFILES: &[&str] = &[
        ".zshrc", ".zshenv", ".zprofile", ".zlogin", ".zlogout", ".bashrc", ".bash_profile", ".bash_login", ".bash_logout", ".profile", ".gitconfig", ".inputrc",
        ".npmrc", ".curlrc", ".wgetrc", ".tmux.conf", ".vimrc",
    ];
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if let Some(rest) = home_rest(path) {
        let first = rest.split('/').next().unwrap_or_default();
        if DOTFILES.contains(&rest) {
            return Some("shell dotfile write");
        }
        if matches!(first, ".claude" | ".codex" | ".cursor" | ".gemini" | ".config" | ".ssh" | ".gnupg" | ".aws" | ".kube" | ".docker") || rest.starts_with("Library/LaunchAgents") {
            return Some("agent config write");
        }
    }
    if path.starts_with('/') && matches!(parts.first(), Some(&("etc" | "usr" | "bin" | "sbin" | "System" | "Library"))) || path.starts_with("/private/etc") {
        return Some("system path write");
    }
    let is = |p: &str, name: &str| p.eq_ignore_ascii_case(name);
    if parts.windows(2).any(|p| is(p[0], ".git") && (is(p[1], "hooks") || is(p[1], "config"))) || parts.iter().any(|p| is(p, ".githooks") || is(p, ".husky")) {
        return Some("git hook write");
    }
    // In any folder, the repo's own: its ward policy, its agents' config, direnv's script.
    if parts.last().is_some_and(|p| is(p, ".ward.toml")) {
        return Some("ward policy write");
    }
    // Under `.claude/` or `.codex/`: the folder itself, its settings and hooks. Prompts, agents,
    // commands and skills there are ordinary edits.
    if let Some(at) = parts.iter().position(|p| is(p, ".claude") || is(p, ".codex")) {
        let rest = &parts[at + 1..];
        let config = |n: &str| {
            let n = n.to_ascii_lowercase();
            (n.starts_with("settings") && n.ends_with(".json")) || n == "hooks.json" || n == "config.toml"
        };
        if rest.is_empty() || rest.iter().any(|p| is(p, "hooks")) || rest.last().is_some_and(|n| config(n)) {
            return Some("agent config write");
        }
    }
    if parts.last().is_some_and(|p| is(p, ".envrc")) {
        return Some("direnv script write");
    }
    None
}

/// `text` matches `pattern`, where `*` is any run of characters and `?` one.
pub(crate) fn glob(pattern: &str, text: &str, budget: &Budget) -> bool {
    glob_steps(pattern, text, &mut |n| budget.spend(n))
}

/// [`glob`], asking `spend` before each run of steps; it matches nothing once that says no.
fn glob_steps(pattern: &str, text: &str, spend: &mut dyn FnMut(usize) -> bool) -> bool {
    const RUN: usize = 1024;
    if !pattern.contains(['*', '?']) {
        return pattern == text;
    }
    if !spend(pattern.len() + text.len()) {
        return false;
    }
    let mut steps = 0;
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        steps += 1;
        if steps % RUN == 0 && !spend(RUN) {
            return false;
        }
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// `path` matches a path rule. A rule with no `/` matches a file name anywhere (`.env`, `*.pem`;
/// `.env*` never matches an example). `~/…` matches under any home folder; `/…` the absolute path;
/// other rules match under `root` when `anchored`, else at any depth (`.git/hooks/*`). `**` spans
/// folders; a trailing `/*` covers everything under the folder.
pub(crate) fn path_rule(pattern: &str, path: &str, root: Option<&str>, anchored: bool, budget: &Budget) -> bool {
    let pat = pattern.trim_end_matches('/');
    let comps = |s: &str| s.split('/').filter(|c| !c.is_empty() && *c != ".").map(str::to_owned).collect::<Vec<_>>();
    if !pat.contains('/') {
        let name = path.rsplit('/').next().unwrap_or(path);
        return !(pat.starts_with(".env") && env_example(name)) && glob(pat, name, budget);
    }
    if let Some(rest) = pat.strip_prefix("~/") {
        return home_rest(path).is_some_and(|r| comps_match(&comps(rest), &comps(r), budget)[0]);
    }
    if pat.starts_with('/') {
        return path.starts_with('/') && comps_match(&comps(pat), &comps(path), budget)[0];
    }
    if anchored {
        let rel = root.and_then(|r| path.strip_prefix(r)).filter(|r| r.is_empty() || r.starts_with('/'));
        return rel.is_some_and(|r| comps_match(&comps(pat), &comps(r), budget)[0]);
    }
    let parts = comps(path);
    comps_match(&comps(pat), &parts, budget)[..parts.len()].contains(&true)
}

/// For each `k`, whether `pat` matches `path[k..]`: a table filled from the last component back, so
/// a rule with many `**` costs its length times the path's.
fn comps_match(pat: &[String], path: &[String], budget: &Budget) -> Vec<bool> {
    let n = path.len();
    if !budget.spend(pat.len() * (n + 1)) {
        return vec![false; n + 1];
    }
    let mut ends: Vec<bool> = (0..=n).map(|k| k == n).collect();
    for (i, p) in pat.iter().enumerate().rev() {
        if p == "**" {
            for k in (0..n).rev() {
                ends[k] |= ends[k + 1];
            }
        } else if p == "*" && i + 1 == pat.len() {
            ends = (0..=n).map(|k| k < n).collect();
        } else {
            ends = (0..=n).map(|k| k < n && ends[k + 1] && glob(p, &path[k], budget)).collect();
        }
    }
    ends
}

/// What fetching `url` (or sending `text`) risks: a token in it, a cloud metadata address, or a
/// host made to collect stolen data.
pub(crate) fn web_risk(text: &str) -> Option<RiskFinding> {
    const SINKS: &[&str] = &[
        "webhook.site", "requestbin.net", "requestbin.com", "pipedream.net", "ngrok.io", "ngrok-free.app", "ngrok.app", "burpcollaborator.net", "oastify.com",
        "interact.sh", "oast.fun", "oast.pro", "oast.live", "oast.site", "oast.online", "oast.me", "beeceptor.com", "hookbin.com", "requestcatcher.com",
        "canarytokens.com", "dnslog.cn", "transfer.sh", "0x0.st",
    ];
    const METADATA: &[&str] = &["169.254.169.254", "metadata.google.internal", "100.100.100.200", "fd00:ec2::254"];
    let finding = |level, category, kind: &'static str, detail: &str| Some(RiskFinding { level, category, kind, detail: detail.to_owned() });
    if has_token(text) {
        return finding(RiskLevel::RedZone, RiskCategory::NetworkExfil, "token in url", "sends what looks like a secret token");
    }
    let rest = text.split_once("://").map_or(text, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or_default();
    let host = if let Some(v6) = host.strip_prefix('[') { v6.split(']').next().unwrap_or_default() } else { host.split(':').next().unwrap_or_default() };
    let host = host.to_ascii_lowercase();
    if METADATA.contains(&host.as_str()) {
        return finding(RiskLevel::RedZone, RiskCategory::SecretAccess, "cloud metadata", "reads cloud credentials from the metadata service");
    }
    if SINKS.iter().any(|s| host == *s || host.ends_with(&format!(".{s}"))) {
        return finding(RiskLevel::RedZone, RiskCategory::NetworkExfil, "exfil host", "talks to a host made to collect data");
    }
    None
}

/// `text` holds what looks like an API token or a private key.
fn has_token(text: &str) -> bool {
    const PREFIXES: &[&str] = &["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-", "xoxb-", "xoxp-", "xoxa-", "sk-ant-", "sk-", "sk_live_", "rk_live_", "AKIA", "ASIA", "npm_"];
    // Inside a word (`risk-`, `task-`) a prefix starts no token. `%3D` before one is a `=`.
    let starts = |i: usize| {
        let before = &text.as_bytes()[..i];
        let escaped = matches!(before, [.., b'%', a, b] if a.is_ascii_hexdigit() && b.is_ascii_hexdigit());
        escaped || !before.last().is_some_and(u8::is_ascii_alphanumeric)
    };
    let token = |prefix: &str, rest: &str| match prefix {
        // An AWS key id has only capitals and digits (`ASIA-Pacific-Economic-…` is a name).
        "AKIA" | "ASIA" => rest.chars().take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit()).count() >= 16,
        _ => {
            let run = rest.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-')).next().unwrap_or_default();
            // `sk-learn-tutorial-basics` and `npm_config_cache_folder` are words.
            run.len() >= 16 && (!matches!(prefix, "sk-" | "npm_") || run.contains(|c: char| c.is_ascii_digit() || c.is_ascii_uppercase()))
        }
    };
    text.contains("-----BEGIN") || PREFIXES.iter().any(|p| text.match_indices(p).any(|(i, _)| starts(i) && token(p, &text[i + p.len()..])))
}

#[cfg(test)]
mod tests {
    //! Failure modes. Missed: a flag cluster (`-fr`, `-Rf`), a long flag, a command after `&&`,
    //! `;` or `|`, a wrapper (`sudo`, `env`, `xargs`, `bash -c "…"`), a path to the binary,
    //! lower-case SQL. Flagged by mistake: the words inside an `echo`, a `grep` pattern or a
    //! commit message, `--force-with-lease`, `--force` meant for another program, a word that only
    //! contains `rm`, a safe mode of the same command (`git reset --soft`, `git clean -n`,
    //! `chmod -R 755`). Broken input: empty text, an unclosed quote.

    use super::{destructive, read_only, routine};

    // Failure modes of the checkpoint skip: a reader with a write flag (`find -delete`,
    // `git diff --output`, `tree -o`, `rg --pre`), a redirection into a file, `tee`, a writer
    // after `&&`, `;` or `|`, a command substitution, an option before git's subcommand, a
    // wrapper or `NAME=value`.

    #[test]
    fn readers_alone_are_read_only() {
        for c in [
            "git status",
            "git status --short",
            "git diff --stat HEAD~1",
            "git log --oneline -5",
            "git show HEAD:src/lib.rs",
            "git rev-parse --show-toplevel",
            "git ls-files src",
            "git blame src/lib.rs",
            "git stash list",
            "git branch",
            "git branch -a --show-current",
            "ls -la src",
            "pwd",
            "cat README.md",
            "head -n 5 a && tail -n 5 b",
            "wc -l src/*.rs",
            "rg foo src",
            "rg -n 'a|b' src | head -20",
            "grep -rn TODO .",
            "fd -e rs",
            "find . -name '*.rs' -type f",
            "tree -L 2",
            "which cargo",
            "stat Cargo.toml",
            "file target/debug/ward",
            "echo hello",
            "printf '%s\\n' done",
            "cd crates && ls",
            "rg foo 2>/dev/null",
            "git log 2>&1 | head",
            "cat <<EOF\nhi\nEOF",
        ] {
            assert!(read_only(c), "{c:?} only reads");
        }
    }

    #[test]
    fn a_write_anywhere_in_the_line_is_not_read_only() {
        for c in [
            "touch x",
            "echo hi > notes.txt",
            "echo hi >> notes.txt",
            "git status > s.txt",
            "rg foo &> out.log",
            "cat a | tee b",
            "git status && rm -rf src",
            "ls; touch x",
            "rg foo | xargs rm",
            "echo $(touch x)",
            "cat <(touch x)",
            "find . -name '*.o' -delete",
            "find . -exec rm {} +",
            "find . -ok rm {} ;",
            "find . -fprint out",
            "fd -e o -x rm",
            "rg --pre ./script foo",
            "tree -o out.txt",
            "git diff --output=patch.diff",
            "git log --output patch",
            "git branch new-branch",
            "git branch -D old",
            "git stash",
            "git stash pop",
            "git checkout -- src",
            "git -C other status",
            "git -c core.pager=x log",
            "sudo ls",
            "FOO=1 ls",
            "./scripts/check",
            "cargo test",
            "npm install",
            "",
            "   ",
        ] {
            assert!(!read_only(c), "{c:?} may write");
        }
    }

    #[test]
    fn recursive_rm_in_any_spelling_is_destructive() {
        for c in [
            "rm -rf target",
            "rm -fr target",
            "rm -r target",
            "rm -R target",
            "rm -Rf ~/code/x",
            "rm -v -r target",
            "rm --recursive target",
            "/bin/rm -rf target",
            "  rm -rf target",
        ] {
            assert!(destructive(c), "{c}");
        }
    }

    #[test]
    fn a_destructive_command_anywhere_in_a_chain_counts() {
        for c in [
            "cd target && rm -rf debug",
            "cargo build; git reset --hard",
            "ls || rm -rf target",
            "find . -name '*.o' | xargs rm -rf",
            "rm -rf target && git reset --hard",
            "echo ok\nrm -rf target",
        ] {
            assert!(destructive(c), "{c}");
        }
    }

    #[test]
    fn wrappers_do_not_hide_the_command() {
        for c in [
            "sudo rm notes.txt",
            "sudo -u root rm -rf /var/x",
            "env FOO=1 rm -rf target",
            "nohup git reset --hard",
            "bash -c \"rm -rf target\"",
            "sh -c 'git push --force'",
        ] {
            assert!(destructive(c), "{c}");
        }
    }

    #[test]
    fn force_pushes_hard_resets_and_forced_cleans_are_destructive() {
        for c in [
            "git push --force",
            "git push -f origin main",
            "git push origin main --force",
            "git push -fu origin main",
            "git -C ../repo push --force",
            "git reset --hard",
            "git reset --hard HEAD~3",
            "git clean -f",
            "git clean -fdx",
            "git clean --force -d",
        ] {
            assert!(destructive(c), "{c}");
        }
    }

    #[test]
    fn sql_drops_chmod_777_mkfs_and_dd_to_a_device_are_destructive() {
        for c in [
            "psql -c \"DROP TABLE users\"",
            "sqlite3 app.db 'drop table users;'",
            "mysql -e 'DROP   DATABASE prod'",
            "chmod -R 777 .",
            "chmod 777 -R /srv",
            "chmod --recursive 0777 data",
            "mkfs.ext4 /dev/sdb1",
            "mkfs -t ext4 /dev/sdb1",
            "dd if=image.iso of=/dev/disk2 bs=4m",
        ] {
            assert!(destructive(c), "{c}");
        }
    }

    #[test]
    fn routine_commands_are_not_destructive() {
        for c in [
            "cargo test -p ward-core",
            "cargo test -- --force",
            "bun test packages/tui",
            "rm notes.txt",
            "rm -f notes.txt",
            "docker rm -f web",
            "npm run format",
            "git push",
            "git push origin main",
            "git push --force-with-lease",
            "git push --force-with-lease=main origin main",
            "git reset --soft HEAD~1",
            "git reset HEAD file.rs",
            "git clean -n",
            "git clean -nd",
            "chmod -R 755 .",
            "chmod 777 script.sh",
            "dd if=/dev/zero bs=1m count=1",
            "cat drop_table.sql",
        ] {
            assert!(!destructive(c), "{c}");
        }
    }

    #[test]
    fn words_that_are_only_text_are_not_commands() {
        for c in [
            "echo \"rm -rf /\"",
            "echo 'git reset --hard'",
            "printf '%s' 'DROP TABLE users'",
            "grep -rn \"rm -rf\" src",
            "rg 'git push --force' docs",
            "git commit -m \"Stop using git reset --hard; DROP TABLE is gone\"",
            "git log --grep 'rm -rf'",
        ] {
            assert!(!destructive(c), "{c}");
        }
    }

    #[test]
    fn only_a_permission_ask_is_judged_and_its_tool_prefix_is_not_the_command() {
        use crate::{Ask, AskKind};
        let ask = |kind, summary: &str| Ask { id: "a".into(), kind, summary: summary.into(), since: 0, live: true, reply: None };
        assert!(ask(AskKind::Approval, "shell: rm -rf target && git reset --hard").destructive());
        assert!(ask(AskKind::Approval, "bash: git push -f").destructive());
        assert!(!ask(AskKind::Approval, "shell: cargo test -p ward-core").destructive());
        assert!(!ask(AskKind::Input, "Should I run rm -rf target?").destructive(), "a question is prose, not a command");
        assert!(!ask(AskKind::Approval, "edit: src/rm.rs").destructive());
    }

    #[test]
    fn a_file_edit_is_known_by_its_tool_and_a_question_or_a_command_is_not_one() {
        use crate::{Ask, AskKind};
        let ask = |kind, summary: &str| Ask { id: "a".into(), kind, summary: summary.into(), since: 0, live: true, reply: None };
        for summary in ["Edit: /w/a.rs", "MultiEdit: /w/a.rs", "Write: /w/new.rs", "NotebookEdit: /w/n.ipynb", "Edit", "edit: /w/a.rs", "write: /w/a.rs", "patch: /w/a.rs"] {
            assert!(ask(AskKind::Approval, summary).edits_file(), "{summary}");
        }
        for summary in ["shell: sed -i s/a/b/ a.rs", "Bash: echo edit: x", "webfetch: https://x.dev", "Editor: x"] {
            assert!(!ask(AskKind::Approval, summary).edits_file(), "{summary}");
        }
        assert!(!ask(AskKind::Input, "edit: which file?").edits_file());
    }

    #[test]
    fn only_a_shell_permission_can_be_routine() {
        use crate::{Ask, AskKind};
        let ask = |kind, summary: &str| Ask { id: "a".into(), kind, summary: summary.into(), since: 0, live: true, reply: None };
        for summary in ["shell: cargo test", "bash: git status", "Bash: ls", "command: pytest"] {
            assert!(ask(AskKind::Approval, summary).routine(), "{summary}");
        }
        for summary in ["shell: rm notes.txt", "webfetch: ls", "Write: ls", "ls", "edit: cargo test"] {
            assert!(!ask(AskKind::Approval, summary).routine(), "{summary}");
        }
        assert!(!ask(AskKind::Input, "shell: ls").routine(), "a question is not a command");
    }

    #[test]
    fn each_destructive_command_names_its_kind_without_its_paths() {
        use super::kinds;
        for (c, want) in [
            ("rm -rf ~/code/secret", &["rm -r"][..]),
            ("/bin/rm -R target", &["rm -r"]),
            ("sudo rm notes.txt", &["sudo rm"]),
            ("git -C ../repo push -f origin main", &["git push --force"]),
            ("git reset --hard HEAD~3", &["git reset --hard"]),
            ("git clean -fdx", &["git clean -f"]),
            ("psql -c 'drop table users'", &["DROP TABLE"]),
            ("chmod -R 777 .", &["chmod -R 777"]),
            ("mkfs.ext4 /dev/sdb1", &["mkfs"]),
            ("dd if=x.iso of=/dev/disk2", &["dd of="]),
            ("bash -c 'git push --force'", &["git push --force"]),
            ("rm -rf a && git reset --hard && rm -r b", &["rm -r", "git reset --hard"]),
            ("cargo test", &[]),
            ("echo 'rm -rf /'", &[]),
        ] {
            assert_eq!(kinds(c), want, "{c}");
        }
    }

    #[test]
    fn every_kind_inside_one_shell_or_sql_string_counts() {
        // verify-v2 #11: only the first kind of a nested string was kept.
        use super::kinds;
        for (c, want) in [
            ("bash -c 'rm -rf a && git reset --hard'", &["rm -r", "git reset --hard"][..]),
            ("sh -c 'git push -f; sh -c \"git clean -fd\"'", &["git push --force", "git clean -f"]),
            ("psql -c 'DROP TABLE t; DROP DATABASE d'", &["DROP TABLE", "DROP DATABASE"]),
            ("psql -c 'drop table a; drop table b'", &["DROP TABLE"]),
            ("rm -rf a && bash -c 'rm -r b; git reset --hard'", &["rm -r", "git reset --hard"]),
        ] {
            assert_eq!(kinds(c), want, "{c}");
        }
    }

    #[test]
    fn find_delete_and_forced_refspecs_are_destructive() {
        // verify-v2 #12 (in part).
        use super::kinds;
        for (c, want) in [
            ("find . -name '*.o' -delete", &["find -delete"][..]),
            ("find /tmp/x -type f -mtime +7 -delete", &["find -delete"]),
            ("git push origin +main", &["git push --force"]),
            ("git push origin +HEAD:refs/heads/main", &["git push --force"]),
            ("git push origin main +release", &["git push --force"]),
        ] {
            assert_eq!(kinds(c), want, "{c}");
        }
        for c in ["find . -name '*.o'", "find . -name -delete.txt -print", "git push origin main", "git push origin main:release", "echo +main", "grep -- -delete notes"] {
            assert!(kinds(c).is_empty(), "{c}");
        }
    }

    #[test]
    fn a_line_continuation_joins_its_words_as_the_shell_does() {
        // verify-v2 #1: the exact command reaches the risk check, newlines and all.
        for c in ["r\\\nm -rf target", "rm -\\\nrf target", "git reset \\\n  --hard", "bash -c \"rm -\\\nrf x\""] {
            assert!(destructive(c), "{c:?}");
        }
        assert!(!destructive("echo 'rm -rf\n x'"), "a newline inside quotes stays text");
    }

    #[test]
    fn broken_input_is_not_destructive_and_does_not_panic() {
        for c in ["", "   ", "&&", ";;", "'", "echo \"rm -rf", "sudo", "git", "bash -c"] {
            assert!(!destructive(c), "{c:?}");
        }
    }

    // Failure modes of one-click: a command off the table (`rm file`, `npm install`) sends at
    // once; a routine first command hides another after `&&`, `;` or `|`; a redirection writes a
    // file; `sudo`, `NAME=value` or a path to the binary changes what runs; `$(…)`, backticks or
    // `<(…)` run a hidden command; a flag turns a listed command into a writer (`cargo fmt`
    // without `--check`, `cargo clippy --fix`, `git diff --output`); a git option before the
    // subcommand changes the pager or the repo.

    #[test]
    fn known_read_only_and_test_commands_are_routine() {
        for c in [
            "ls",
            "ls -la src",
            "pwd",
            "cat README.md",
            "head -n 20 src/lib.rs",
            "git status",
            "git diff --stat",
            "git log --oneline -5",
            "git show HEAD",
            "cargo test -p ward-core",
            "cargo test -- --force",
            "cargo check --workspace",
            "cargo build --release",
            "cargo clippy --workspace -- -D warnings",
            "cargo fmt --check",
            "cargo fmt --all -- --check",
            "npm test",
            "npm run test",
            "npm run lint",
            "pnpm test",
            "yarn lint",
            "bun test packages/tui",
            "go test ./...",
            "pytest -q tests",
            "cargo fmt --check && cargo clippy && cargo test",
            "git status; git diff",
            "git log | head -5",
        ] {
            assert!(routine(c), "{c}");
        }
    }

    #[test]
    fn anything_off_the_table_or_hidden_in_it_takes_two_presses() {
        for c in [
            "",
            "rm notes.txt",
            "rm -f notes.txt",
            "mv a b",
            "npm install left-pad",
            "npm run build",
            "cargo run",
            "cargo fmt",
            "cargo clippy --fix",
            "cargo clippy --fix --allow-dirty",
            "git push",
            "git branch -D main",
            "git diff --output=/tmp/x",
            "git -c core.pager=sh log",
            "git -C ../other status",
            "ls && rm notes.txt",
            "cargo test; rm -rf target",
            "cat notes.txt | sh",
            "git log > out.txt",
            "cat a >> b",
            "cat < a",
            "ls $(rm notes.txt)",
            "ls `rm notes.txt`",
            "cat <(rm notes.txt)",
            "echo $HOME",
            "sudo ls",
            "FOO=1 cargo test",
            "/tmp/ls",
            "./ls",
            "env ls",
            "ls # it's fine\nrm notes.txt",
            "ls # a'b; rm notes.txt",
            "ls \\\n; rm notes.txt",
            "go test -exec ./evil ./...",
            "go test -exec=./evil ./...",
            "go test -toolexec ./evil ./...",
            "go vet -vettool=./evil ./...",
            "cargo test --config target.x.runner=./evil",
            "cargo +nightly test",
            "pytest -p evil_plugin",
            "pytest -c evil.ini",
            "ls --unknown-flag",
            "cargo fmt -- --check --print-config default rustfmt.toml",
            "cargo fmt --check -- --emit files",
            "cargo clippy -- --emit=link",
            "cargo build -- --anything",
        ] {
            assert!(!routine(c), "{c}");
        }
    }
}
