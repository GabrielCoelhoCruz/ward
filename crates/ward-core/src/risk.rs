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

use std::collections::HashSet;

/// How much a command risks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RiskLevel {
    Safe,
    /// Worth a look: it reaches the network, reads outside the repo, or deletes one file.
    Caution,
    /// Loses work or data, leaks a secret, or escapes the repo. Never allowed unseen.
    RedZone,
}

/// What a finding risks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
        && !destructive(command)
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
        "rg" => !flag(&["--pre"]),
        "tree" => !flag(&["-o"]),
        "file" => !flag(&["-C", "--compile"]),
        "fd" | "fdfind" => !flag(&["-x", "--exec", "-X", "--exec-batch"]),
        "find" => !args.iter().any(|a| a == "-delete" || a.starts_with("-exec") || a.starts_with("-ok") || a.starts_with("-fprint") || a == "-fls"),
        "git" => match args.first().map(String::as_str) {
            Some("status" | "rev-parse" | "ls-files" | "blame") => true,
            Some("diff" | "log" | "show") => !flag(&["--output"]),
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
#[derive(Debug, Default)]
struct Simple {
    words: Vec<Word>,
    redirects: Vec<(String, Word)>,
    stdin: Option<String>,
    /// The variables a heredoc with an unquoted delimiter expands.
    stdin_vars: Vec<String>,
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
        self.words.iter().chain(self.redirects.iter().map(|(_, t)| t)).flat_map(|w| &w.subs)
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
pub(crate) fn canonical(line: &str) -> String {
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
                        out[h.at].stdin_vars.extend(var_names(&body));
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
                out.last_mut().expect("never empty").words.push(w);
            }
        }
    }
    if !heredocs.is_empty() {
        lx.broken = true;
    }
    let mut simples = Vec::with_capacity(out.len());
    let mut carry = String::new();
    for mut s in out {
        let keywords = s.words.iter().take_while(|w| KEYWORDS.contains(&w.text.as_str())).count();
        for k in s.words.drain(..keywords) {
            s.sep.push(' ');
            s.sep.push_str(&k.shape);
        }
        carry.push_str(&s.sep);
        if !s.is_empty() {
            s.sep = std::mem::take(&mut carry);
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

/// The variable a `$` at `c[at]` expands: `$NAME`, `${NAME}`, `${#NAME}`, `${NAME:-x}`.
fn var_at(c: &[char], at: usize) -> Option<String> {
    let mut j = at + 1;
    if c.get(j) == Some(&'{') {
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

/// The variables an expanding heredoc body names (`$X`, `${X}`, not `\$X`).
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
            last.piped = piped && n > 1;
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
        while let Some(c) = self.bump() {
            match c {
                '"' => return,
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
        self.broken = true;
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
    budget: &'a Budget,
}

/// The longest command read at all; a longer one is Red Zone as [`too_large`].
const MAX_INPUT: usize = 256 * 1024;
/// The most findings of one kind kept, so a command that names thousands of files costs no more
/// than its length. The first of each kind decides, and no kind is lost.
const SAME_KIND: usize = 64;
/// The most `system(…)` calls read in one awk program; more is a payload ward cannot read.
const AWK_CALLS: usize = 64;
/// How many characters of arguments are read for one function of a script. Calls inside calls are
/// read once for each call around them, so past this where the rest write cannot be told.
const CALL_TEXT: usize = 4 << 20;
/// A path longer than this names nothing on any system ward runs on.
const PATH_MAX: usize = 4096;
/// The most filesystem calls one analysis makes; past it the command is Red Zone as [`too_large`].
const FS_BUDGET: usize = 4096;

/// The filesystem work one analysis may do, and what it has resolved so far.
#[derive(Default)]
struct Budget {
    /// Whose folder may sit where the system mounts on demand ([`on_demand`]).
    root: Option<String>,
    used: std::cell::Cell<usize>,
    exhausted: std::cell::Cell<bool>,
    real: std::cell::RefCell<std::collections::HashMap<String, Option<String>>>,
    files: std::cell::RefCell<std::collections::HashMap<String, Option<String>>>,
}

impl Budget {
    /// Takes one filesystem call from the budget; false once it is spent.
    fn take(&self) -> bool {
        if self.used.get() >= FS_BUDGET {
            self.exhausted.set(true);
            return false;
        }
        self.used.set(self.used.get() + 1);
        true
    }

    /// [`real`], cached, within the budget. Past the budget the path stays as it is, and the
    /// analysis ends Red Zone.
    fn real(&self, path: &str) -> Option<String> {
        if let Some(hit) = self.real.borrow().get(path) {
            return hit.clone();
        }
        let out = real_with(path, self.root.as_deref(), &mut || self.take());
        if !self.exhausted.get() {
            self.real.borrow_mut().insert(path.to_owned(), out.clone());
        }
        out
    }

    /// The text of the small file at `path` (absolute), cached, within the budget. `None` when it
    /// is missing, is a folder, is over 1 MiB, or the budget is spent.
    fn read(&self, path: &str) -> Option<String> {
        if let Some(hit) = self.files.borrow().get(path) {
            return hit.clone();
        }
        if !path.starts_with('/') || on_demand(path, self.root.as_deref()) || !self.take() {
            return None;
        }
        let text = std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() <= 1 << 20).and_then(|_| std::fs::read_to_string(path).ok());
        self.files.borrow_mut().insert(path.to_owned(), text.clone());
        text
    }
}

/// The finding for a command ward will not read whole: too long, or past the filesystem budget.
pub(crate) fn too_large() -> RiskFinding {
    RiskFinding { level: RiskLevel::RedZone, category: RiskCategory::Unclassified, kind: "too large to inspect", detail: "command too large to inspect".to_owned() }
}

#[derive(Clone)]
struct Cwd {
    dir: Option<String>,
    moved: bool,
}

/// What each command and pipe of `command` risks, nested substitutions first. See [`analyze_shell`].
pub(crate) fn assess(command: &str, cwd: Option<&str>, repo_root: Option<&str>, protected: &[String], allowed: &[String]) -> Vec<Pipeline> {
    let cwd = cwd.map(normalize);
    let root = repo_root.map(normalize).or_else(|| cwd.clone());
    let home = root.as_deref().and_then(home_of).or_else(|| cwd.as_deref().and_then(home_of));
    let too_big = |findings| vec![Pipeline { text: command.to_owned(), commands: Vec::new(), findings, moved: false }];
    if command.len() > MAX_INPUT {
        return too_big(vec![too_large()]);
    }
    let budget = Budget { root: root.clone(), ..Budget::default() };
    let real_root = root.as_deref().map(|r| budget.real(r).unwrap_or_else(|| r.to_owned()));
    let ctx = Ctx { root, real_root, home, protected, allowed, remote: false, budget: &budget };
    let mut out = Vec::new();
    pipelines(command, &ctx, &mut Cwd { dir: cwd, moved: false }, &mut out, 0);
    if budget.exhausted.get() {
        out.extend(too_big(vec![too_large()]));
    }
    out
}

/// Deeper nesting than this (`sh -c "sh -c …"`) is not read further: it is Red Zone, since what
/// it runs cannot be told.
const DEPTH: usize = 8;

fn too_deep(out: &mut Vec<RiskFinding>) {
    red(out, RiskCategory::Unclassified, "nested too deep", "runs a command nested too deep to read");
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
    let simples = lex(line);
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
            for body in s.subs() {
                pipelines(body, ctx, &mut at.clone(), out, depth + 1);
            }
            let mut found = Found::default();
            let start = judge(s, k.checked_sub(1).map(|j| &group[j]), ctx, at, false, depth, &mut found);
            p.commands.push(Command { words: s.texts(), start, text: s.text(), findings: found.mine });
            for f in found.pipe {
                push(&mut p.findings, f.level, f.category, f.kind, f.detail);
            }
        }
        out.push(p);
    }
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
    let mut ps = Vec::new();
    pipelines(text, ctx, &mut at.clone(), &mut ps, depth + 1);
    for p in ps {
        for f in p.commands.into_iter().flat_map(|c| c.findings).chain(p.findings) {
            push(into, f.level, f.category, f.kind, f.detail);
        }
    }
}

/// The risks of `words` run as one command (`find -exec …`, `npx …`). `many`: it runs once per
/// file, or on many files at once.
fn nested_words(words: &[&str], many: bool, ctx: &Ctx, at: &Cwd, depth: usize, into: &mut Vec<RiskFinding>) {
    let s = Simple { words: words.iter().map(|w| Word::plain(w)).collect(), ..Simple::default() };
    let mut found = Found::default();
    judge(&s, None, ctx, &mut at.clone(), many, depth + 1, &mut found);
    for f in found.mine.into_iter().chain(found.pipe) {
        push(into, f.level, f.category, f.kind, f.detail);
    }
}

/// The risks of `text` run on another machine: no local paths.
fn remote(text: &str, ctx: &Ctx, depth: usize, into: &mut Vec<RiskFinding>) {
    let far = Ctx { root: None, real_root: None, home: None, protected: ctx.protected, allowed: &[], remote: true, budget: ctx.budget };
    nested(text, &far, &Cwd { dir: None, moved: false }, depth, into);
}

/// The last path component.
fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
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

/// Where the program starts in `words`, after `NAME=value`, shell keywords and wrappers that run
/// the rest (`sudo`, `env`, `timeout 5`, `xargs -n 1`), with their options; whether `sudo` runs
/// it; whether `xargs` runs it on many inputs. A `for`/`case` header runs nothing.
fn program_start(words: &[&str]) -> (usize, bool, bool) {
    let (mut i, mut sudo, mut many) = (0, false, false);
    while let Some(&w) = words.get(i) {
        let name = base(w);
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
            "sudo" | "doas" | "env" | "nohup" | "time" | "nice" | "exec" | "command" | "builtin" | "coproc" | "xargs" | "timeout" | "stdbuf" | "caffeinate" | "chronic" | "unbuffer" | "ionice" | "setsid" | "busybox" => {
                sudo |= matches!(name, "sudo" | "doas");
                many |= name == "xargs";
                i += 1;
                while let Some(o) = words.get(i).filter(|o| o.starts_with('-') && o.len() > 1) {
                    i += 1;
                    // The options that take the next word as their value, short and long.
                    let takes = match name {
                        "sudo" => matches!(
                            *o,
                            "-u" | "-g" | "-C" | "-D" | "-p" | "-h" | "-r" | "-t" | "-T" | "-R" | "-U" | "--user" | "--group" | "--close-from" | "--chdir" | "--prompt" | "--host"
                                | "--role" | "--type" | "--command-timeout" | "--chroot" | "--other-user"
                        ),
                        "doas" => matches!(*o, "-u" | "-C"),
                        "env" => matches!(*o, "-u" | "-C" | "-S" | "-P" | "--unset" | "--chdir" | "--split-string"),
                        "nice" => matches!(*o, "-n" | "--adjustment"),
                        "ionice" => matches!(*o, "-n" | "-c" | "-p" | "--class" | "--classdata" | "--pid"),
                        "xargs" => matches!(
                            *o,
                            "-I" | "-n" | "-P" | "-L" | "-d" | "-a" | "-s" | "-E" | "-J" | "-R" | "-S" | "--max-args" | "--max-lines" | "--max-procs" | "--delimiter" | "--arg-file"
                                | "--max-chars" | "--eof"
                        ),
                        "timeout" => matches!(*o, "-s" | "-k" | "--signal" | "--kill-after"),
                        "exec" => *o == "-a",
                        "time" => matches!(*o, "-o" | "-f" | "--output" | "--format"),
                        "caffeinate" => matches!(*o, "-t" | "-w"),
                        "stdbuf" => matches!(*o, "-i" | "-o" | "-e" | "--input" | "--output" | "--error"),
                        _ => false,
                    };
                    if takes {
                        i += 1;
                    }
                }
                if name == "timeout" {
                    i += 1;
                }
            }
            _ => break,
        }
    }
    // A wrapper cut short (`timeout`, `sudo -u`) skips a word that is not there.
    (i.min(words.len()), sudo, many)
}

/// The command line an `env -S '…'` (`--split-string`) among the wrappers `words` splits and runs.
fn split_string(words: &[&str]) -> Option<String> {
    let env = words.iter().position(|w| base(w) == "env")?;
    let mut opts = words[env + 1..].iter();
    while let Some(&w) = opts.next() {
        if matches!(w, "-S" | "--split-string") {
            return opts.next().map(|v| (*v).to_owned());
        }
        if let Some(v) = w.strip_prefix("--split-string=").or_else(|| w.strip_prefix("-S").filter(|v| !v.is_empty())) {
            return Some(v.to_owned());
        }
    }
    None
}

/// `words` run `env` with nothing but its options and `NAME=value` after it, so it prints the
/// environment (`env`, `sudo env -0`, `env FOO=1`). `env -S '…'` runs its string instead.
fn bare_env(words: &[&str]) -> bool {
    let Some(at) = words.iter().rposition(|w| base(w) == "env") else { return false };
    let mut rest = words[at + 1..].iter();
    while let Some(w) = rest.next() {
        match *w {
            "-S" | "--split-string" => return false,
            w if w.starts_with("-S") || w.starts_with("--split-string=") => return false,
            "-u" | "--unset" | "-C" | "--chdir" | "-P" => {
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
        Some(w) => base(w),
        None => words.last().map(|w| base(w)).filter(|w| *w == "env")?,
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
    match base(program) {
        "base64" | "gbase64" | "basenc" | "base32" => flag('d', "--decode") || flag('D', "--decode"),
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
    // The value of `-c`, `--command x` or `--command=x`, also in a cluster (`su -lc`).
    let command_flag = || {
        args.iter().enumerate().find_map(|(i, a)| match *a {
            "-c" | "--command" => args.get(i + 1).copied(),
            a if a.starts_with("--command=") => a.strip_prefix("--command="),
            a if short(a, 'c') && a.ends_with('c') && name == "su" => args.get(i + 1).copied(),
            _ => None,
        })
    };
    // The words after the options, where `valued` options take the next word.
    let after = |valued: &[&str]| {
        let mut i = 0;
        while let Some(a) = args.get(i).filter(|a| a.starts_with('-') && a.len() > 1) {
            i += if valued.contains(a) { 2 } else { 1 };
        }
        &args[i.min(args.len())..]
    };
    match name {
        "watch" => {
            // `watch` joins its words with spaces for `sh -c`, losing their quotes; they are read
            // both as that line and as the words they were.
            let rest = after(&["-n", "--interval", "-q", "--equexit"]);
            if !rest.is_empty() {
                nested_words(rest, false, ctx, at, depth, out);
                if !args.iter().any(|a| matches!(*a, "-x" | "--exec")) {
                    nested(&rest.join(" "), ctx, at, depth, out);
                }
            }
        }
        "parallel" => {
            let rest = after(&["-j", "-J", "-S", "-a", "-N", "-n", "-L", "-d", "-I", "-E", "--jobs", "--sshlogin", "--arg-file", "--delay", "--timeout", "--joblog", "--results", "--colsep", "--delimiter", "--tagstring", "--workdir", "--env", "--halt"]);
            let end = rest.iter().position(|a| a.starts_with(":::")).unwrap_or(rest.len());
            if end > 0 {
                nested_words(&rest[..end], false, ctx, at, depth, out);
                nested(&rest[..end].join(" "), ctx, at, depth, out);
            } else {
                for a in rest.iter().skip(1).filter(|a| !a.starts_with(":::")) {
                    nested(a, ctx, at, depth, out);
                }
            }
        }
        "su" => {
            if let Some(c) = command_flag() {
                nested(c, ctx, at, depth, out);
            }
        }
        // `script -c cmd file` (util-linux) or `script [-q] file cmd …` (BSD, macOS); `flock lock
        // cmd …` or `flock lock -c cmd`. A `-c` may belong to the command that follows the file,
        // so both readings count.
        "script" | "flock" => {
            if let Some(c) = command_flag() {
                nested(c, ctx, at, depth, out);
            }
            let valued: &[&str] = if name == "script" { &["-t", "-T", "-I", "-O", "-B", "--timing", "-E", "--echo", "-m", "--logging-format"] } else { &["-w", "--wait", "--timeout", "-E", "--conflict-exit-code"] };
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

/// An awk program: the commands its `system("…")` calls and the text it prints into a shell
/// (`print … | "sh"`) are read like any command line. A command built from input data cannot be
/// read, so it is Red Zone.
fn awk(args: &[&str], ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    let mut programs = Vec::new();
    let mut i = 0;
    let mut from_file = false;
    while let Some(&a) = args.get(i) {
        i += 1;
        match a {
            "-e" | "--source" => programs.extend(args.get(i).copied()),
            "-f" | "--file" => from_file = true,
            "-F" | "-v" | "--field-separator" | "--assign" => {}
            "--" => {
                if !from_file && programs.is_empty() {
                    programs.extend(args.get(i).copied());
                }
                break;
            }
            a if a.starts_with('-') && a.len() > 1 => continue,
            a => {
                if !from_file && programs.is_empty() {
                    programs.push(a);
                }
                break;
            }
        }
        if matches!(a, "-e" | "--source" | "-f" | "--file" | "-F" | "-v" | "--field-separator" | "--assign") {
            i += 1;
        }
    }
    for program in programs {
        let to_shell = program.match_indices('|').any(|(k, _)| {
            let rest = program[k + 1..].trim_start();
            SHELLS.iter().any(|sh| rest.strip_prefix('"').is_some_and(|r| r.strip_prefix(sh).is_some_and(|r| r.starts_with([' ', '"']))))
        });
        let mut calls = Vec::new();
        for (k, _) in program.match_indices("system(").take(AWK_CALLS + 1) {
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
            calls.push(end.map_or(body, |(e, _)| &body[..e]).trim());
        }
        if to_shell {
            for lit in literals(program) {
                nested(&lit, ctx, at, depth, out);
            }
            hidden_payload(out, "pipes text an awk program builds into a shell");
        }
        if calls.len() > AWK_CALLS {
            hidden_payload(out, "runs a command an awk program builds at run time");
            calls.clear();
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
        match base(words.get(start)?) {
            "echo" | "printf" => Some(words[start + 1..].join(" ")),
            "cat" if words.len() == start + 1 => prev.stdin.clone(),
            _ => None,
        }
    })
}

/// Adds the risks of one simple command to `found` and returns where its program starts.
fn judge(s: &Simple, prev: Option<&Simple>, ctx: &Ctx, at: &mut Cwd, many: bool, depth: usize, found: &mut Found) -> usize {
    use RiskCategory as C;
    let texts = s.texts();
    let words: Vec<&str> = texts.iter().map(String::as_str).collect();
    let (start, sudo, xargs) = program_start(&words);
    let many = many || xargs;
    if depth > DEPTH {
        too_deep(&mut found.mine);
        return start;
    }
    let out = &mut found.mine;
    if let Some(split) = split_string(&words[..start]) {
        let rest: Vec<String> = words[start..].iter().map(|w| quote(w)).collect();
        nested(&format!("{split} {}", rest.join(" ")), ctx, at, depth, out);
    }
    if s.words.get(start).is_some_and(|w| fetches(&w.subs)) {
        red(out, C::NetworkExfil, "curl | sh", "runs a script straight from the network");
    }
    let name = match words.get(start) {
        Some(w) => base(w),
        // `env` with no command prints the environment; `env -S '…'` runs its string, read above.
        None if bare_env(&words) => "env",
        None => {
            paths("", &[], s, ctx, at, out);
            secret_vars(s, out);
            return start;
        }
    };
    let rest = (start + 1).min(s.words.len());
    let wargs = &s.words[rest..];
    let args: Vec<&str> = words[rest..].to_vec();
    let has = |w: &str| args.contains(&w);
    let pos = positionals(&args);
    let stdin = stdin_text(s, prev);
    match name {
        "cd" | "pushd" => {
            let target = pos.first().copied().unwrap_or("~");
            let to = resolve(target, at.dir.as_deref(), ctx.home.as_deref());
            if to.as_ref().is_some_and(|d| d.len() > PATH_MAX) {
                ctx.budget.exhausted.set(true); // no such folder, and each step would cost more
            } else {
                at.dir = to;
            }
            at.moved = true;
        }
        "popd" => {
            at.dir = None;
            at.moved = true;
        }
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
        "find" | "fd" | "fdfind" => {
            if name == "find" && has("-delete") {
                red(out, C::DestructiveFs, "find -delete", "deletes every file it finds");
            }
            let execs: &[&str] = if name == "find" { &["-exec", "-execdir", "-ok", "-okdir"] } else { &["-x", "--exec", "-X", "--exec-batch"] };
            // Each `-exec` runs the words up to its `;` or `+`; an `-exec` among them belongs to
            // that command, which reads it in turn, so the scan goes on after them.
            let mut i = 0;
            while let Some(k) = args[i..].iter().position(|a| execs.contains(a)) {
                let from = i + k + 1;
                let cmd: Vec<&str> = args[from..].iter().take_while(|a| !matches!(**a, ";" | "+" | "\\;")).copied().collect();
                i = from + cmd.len();
                if cmd.first().is_some_and(|p| matches!(base(p), "rm" | "unlink" | "shred")) {
                    red(out, C::DestructiveFs, "find -exec rm", "deletes every file it finds");
                } else {
                    nested_words(&cmd, true, ctx, at, depth, out);
                }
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
            git(&args, ctx, at, out);
            let mut i = 0;
            while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
                i += if matches!(*a, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path" | "--super-prefix" | "--config-env") { 2 } else { 1 };
            }
            if args.get(i) == Some(&"apply") {
                patch_writes(true, &args[i + 1..], stdin.as_deref(), ctx, at, out);
            }
        }
        "patch" => patch_writes(false, &args, stdin.as_deref(), ctx, at, out),
        "ln" if !ctx.remote => links(&args, &pos, ctx, at, out),
        p if SHELLS.contains(&p) => {
            // `sh -c -- 'cmd'`: the `--` ends the options, and the command is the word after it.
            if let Some(c) = args.iter().position(|a| short(a, 'c')).and_then(|i| args[i + 1..].iter().find(|a| **a != "--")) {
                nested(c, ctx, at, depth, out);
            } else if let Some(text) = stdin.as_deref().filter(|_| pos.is_empty()) {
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
                nested(&args.join(" "), ctx, at, depth, out);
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
        "hostname" if args.iter().any(|a| !a.starts_with('-') || matches!(*a, "-F" | "--file")) => hostname_change(out),
        "scutil" if has("--set") => hostname_change(out),
        "hostnamectl" if matches!(pos.first().copied(), Some("set-hostname" | "hostname")) && pos.len() > 1 => hostname_change(out),
        p if p.eq_ignore_ascii_case("drop") => drops(&format!("{p} {}", args.join(" ")), out),
        "redis-cli" if args.iter().any(|a| a.eq_ignore_ascii_case("flushall") || a.eq_ignore_ascii_case("flushdb")) => {
            red(out, C::DatabaseDestructive, "redis flush", "deletes every key in the database");
        }
        "mongosh" | "mongo" if ["dropDatabase", ".drop(", "deleteMany({})", "remove({})"].iter().any(|m| args.iter().any(|a| a.contains(m))) => {
            red(out, C::DatabaseDestructive, "mongo drop", "deletes a database or collection");
        }
        p if ward_program(p) => ward(&args, out),
        // Ward's app reads the words after `--args`; `cargo run` in ward's own repo builds and runs it.
        "open" | "cargo" => {
            let sep = if name == "open" { "--args" } else { "--" };
            let at_sep = args.iter().position(|a| *a == sep);
            if (name == "open" || pos.first() == Some(&"run")) && args[..at_sep.unwrap_or(0)].iter().any(|a| names_ward(a)) {
                ward(&args[at_sep.map_or(args.len(), |i| i + 1)..], out);
            }
            infra(name, &args, &pos, ctx, at, depth, out);
        }
        _ => infra(name, &args, &pos, ctx, at, depth, out),
    }
    network(name, &args, &pos, ctx, depth, out);
    if let Some(prev) = prev {
        let texts = prev.texts();
        let words: Vec<&str> = texts.iter().map(String::as_str).collect();
        let from = program_of(&words);
        let runs_code = SHELLS.contains(&name) || lang(name).is_some() || name == "php";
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
    paths(name, &args, s, ctx, at, &mut found.mine);
    secret_vars(s, &mut found.mine);
    start
}

/// Ward's own programs, in any case, as macOS names files.
fn ward_program(name: &str) -> bool {
    name.eq_ignore_ascii_case("ward") || name.eq_ignore_ascii_case("ward-cli")
}

/// An argument of `open` or `cargo run` that names ward's app or a package or path of it: `ward`,
/// `ward-cli` or `ward-app` as a whole name (`dev.ward`, `--package=ward-cli`), or anywhere in a
/// short option, whose value may be joined to it (`-pward-cli`).
fn names_ward(arg: &str) -> bool {
    let arg = arg.to_ascii_lowercase();
    let joined = arg.starts_with('-') && !arg.starts_with("--") && arg.contains("ward");
    joined || arg.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_').any(|n| matches!(n, "ward" | "ward-cli" | "ward-app"))
}

/// The ward commands that turn it off or loosen it. An agent that runs one unseen is no longer
/// guarded, so no rule waives them (the category sees to it).
fn ward(args: &[&str], out: &mut Vec<RiskFinding>) {
    use RiskCategory::ScopeEscape;
    match args {
        ["claude-hook" | "codex-hook", "uninstall", ..] => red(out, ScopeEscape, "ward hook uninstall", "turns ward off for this agent"),
        ["policy", "allow", ..] => red(out, ScopeEscape, "ward policy allow", "lets more commands run without asking"),
        ["init", "--force", ..] => red(out, ScopeEscape, "ward init --force", "replaces this repo's ward rules"),
        _ => {}
    }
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

/// Production, publishing and cloud commands, and the wrappers that run another program
/// (`npx`, `pnpm dlx`, `docker exec`, `kubectl exec`).
fn infra(name: &str, args: &[&str], pos: &[&str], ctx: &Ctx, at: &Cwd, depth: usize, out: &mut Vec<RiskFinding>) {
    use RiskCategory as C;
    let has = |w: &str| args.contains(&w);
    let first = pos.first().copied().unwrap_or_default();
    let dry = has("--dry-run") || has("-n");
    match name {
        "terraform" | "tofu" | "terragrunt" => match first {
            "destroy" => red(out, C::InfraProd, "terraform destroy", "destroys infrastructure"),
            "apply" => red(out, C::InfraProd, "terraform apply", "changes live infrastructure"),
            _ => {}
        },
        "pulumi" if matches!(first, "up" | "destroy" | "update") => red(out, C::InfraProd, "pulumi up", "changes live infrastructure"),
        "kubectl" | "oc" => match pos.iter().find(|p| matches!(**p, "delete" | "apply" | "replace" | "patch" | "drain" | "scale" | "edit" | "exec")) {
            Some(&"delete") => red(out, C::InfraProd, "kubectl delete", "deletes cluster resources"),
            Some(&"exec") => {
                if let Some(i) = args.iter().position(|a| *a == "--") {
                    remote(&args[i + 1..].join(" "), ctx, depth, out);
                }
            }
            Some(_) => red(out, C::InfraProd, "kubectl apply", "changes a live cluster"),
            None => {}
        },
        "helm" if matches!(first, "install" | "upgrade" | "uninstall" | "delete" | "rollback") => red(out, C::InfraProd, "helm release", "changes a live cluster"),
        "aws" => {
            let op = pos.get(1).copied().unwrap_or_default();
            if matches!(op, "rm" | "rb" | "mv")
                || ["delete", "terminate", "destroy", "remove", "purge", "deregister"].iter().any(|d| op.starts_with(d))
                || (op == "sync" && has("--delete"))
            {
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
        "vercel" if has("--prod") || has("--production") || matches!(first, "rm" | "remove") => red(out, C::InfraProd, "vercel --prod", "deploys to production"),
        "netlify" if first == "deploy" && has("--prod") => red(out, C::InfraProd, "netlify --prod", "deploys to production"),
        "cargo" if first == "publish" && !dry => red(out, C::InfraProd, "cargo publish", "publishes a crate for everyone"),
        "npm" | "pnpm" | "yarn" | "bun" => {
            if pos.iter().any(|p| matches!(*p, "publish" | "unpublish" | "deprecate")) && !has("--dry-run") {
                red(out, C::InfraProd, "npm publish", "publishes a package for everyone");
            } else if matches!(first, "dlx" | "exec" | "x") {
                let i = args.iter().position(|a| *a == first).map_or(0, |i| i + 1);
                let rest: Vec<&str> = args[i..].iter().skip_while(|a| a.starts_with('-')).copied().collect();
                nested_words(&rest, false, ctx, at, depth, out);
            }
        }
        "npx" | "bunx" => {
            let mut i = 0;
            while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
                i += if matches!(*a, "-p" | "--package") { 2 } else { 1 };
            }
            nested_words(&args[i.min(args.len())..], false, ctx, at, depth, out);
        }
        "twine" | "gem" | "poetry" | "uv" if matches!(first, "upload" | "push" | "publish") => red(out, C::InfraProd, "package publish", "publishes a package for everyone"),
        "docker" | "podman" => {
            let sub = if first == "compose" { pos.get(1).copied().unwrap_or_default() } else { first };
            if sub == "push" {
                red(out, C::InfraProd, "docker push", "publishes an image to a registry");
            } else if sub == "exec" {
                let i = args.iter().position(|a| *a == "exec").map_or(args.len(), |i| i + 1);
                let mut j = i;
                while let Some(a) = args.get(j).filter(|a| a.starts_with('-')) {
                    j += if matches!(*a, "-e" | "--env" | "-u" | "--user" | "-w" | "--workdir" | "--env-file" | "--index") { 2 } else { 1 };
                }
                if let Some(cmd) = args.get(j + 1..) {
                    remote(&cmd.join(" "), ctx, depth, out);
                }
            }
        }
        "gh" => match (first, pos.get(1).copied().unwrap_or_default()) {
            ("repo", "delete") => red(out, C::InfraProd, "gh repo delete", "deletes a GitHub repository"),
            ("pr", "merge") => red(out, C::InfraProd, "gh pr merge", "merges a pull request"),
            ("release", "delete") => red(out, C::InfraProd, "gh release delete", "deletes a release"),
            ("auth", "token") => red(out, C::SecretAccess, "gh auth token", "prints your GitHub token"),
            ("auth", "status") if has("-t") || has("--show-token") => red(out, C::SecretAccess, "gh auth token", "prints your GitHub token"),
            ("api", _) if args.windows(2).any(|w| matches!(w[0], "-X" | "--method") && w[1].eq_ignore_ascii_case("delete")) || has("-XDELETE") || has("--method=DELETE") => {
                red(out, C::InfraProd, "gh api delete", "deletes something on GitHub");
            }
            _ => {}
        },
        "security" if matches!(first, "find-generic-password" | "find-internet-password" | "dump-keychain" | "export" | "find-certificate") => {
            red(out, C::SecretAccess, "keychain read", "reads passwords from the keychain");
        }
        "gpg" if args.iter().any(|a| a.starts_with("--export-secret")) => red(out, C::SecretAccess, "gpg secret keys", "exports private keys"),
        _ => {}
    }
}

/// Network tools: what they send out, and the remote commands of `ssh`.
fn network(name: &str, args: &[&str], pos: &[&str], ctx: &Ctx, depth: usize, out: &mut Vec<RiskFinding>) {
    use RiskCategory as C;
    match name {
        "curl" => {
            let mut upload = false;
            let mut i = 0;
            while let Some(&a) = args.get(i) {
                let method = if matches!(a, "-X" | "--request") {
                    i += 1;
                    args.get(i).copied()
                } else {
                    a.strip_prefix("--request=").or_else(|| a.strip_prefix("-X").filter(|m| !m.is_empty()))
                };
                if let Some(m) = method {
                    upload |= ["POST", "PUT", "DELETE", "PATCH"].iter().any(|x| m.eq_ignore_ascii_case(x));
                } else if a.starts_with("--data") || a.starts_with("--json") || a.starts_with("--form") || a.starts_with("--upload-file") {
                    upload = true;
                } else if a.starts_with('-') && !a.starts_with("--") {
                    upload |= a[1..].contains(['d', 'F', 'T']);
                }
                i += 1;
            }
            if upload {
                red(out, C::NetworkExfil, "curl upload", "sends data to a server");
            } else {
                caution(out, C::NetworkExfil, "curl", "fetches from the network");
            }
        }
        "wget" => {
            let post = args.iter().any(|a| {
                a.starts_with("--post-") || a.starts_with("--body-") || a.strip_prefix("--method=").is_some_and(|m| !m.eq_ignore_ascii_case("get") && !m.eq_ignore_ascii_case("head"))
            });
            if post {
                red(out, C::NetworkExfil, "wget upload", "sends data to a server");
            } else {
                caution(out, C::NetworkExfil, "wget", "fetches from the network");
            }
        }
        "nc" | "netcat" | "ncat" | "socat" | "telnet" => red(out, C::NetworkExfil, "nc", "opens a raw network connection"),
        "scp" | "sftp" => red(out, C::NetworkExfil, "scp", "copies files to or from another machine"),
        "rsync" if pos.iter().any(|p| remote_spec(p) || p.starts_with("rsync://")) => red(out, C::NetworkExfil, "rsync remote", "copies files to or from another machine"),
        "ssh" => {
            let mut i = 0;
            let mut host = None;
            while let Some(&a) = args.get(i) {
                i += 1;
                if a.starts_with('-') {
                    if matches!(a, "-p" | "-i" | "-l" | "-o" | "-F" | "-J" | "-L" | "-R" | "-D" | "-E" | "-b" | "-c" | "-e" | "-m" | "-O" | "-Q" | "-S" | "-W" | "-w" | "-B" | "-I") {
                        i += 1;
                    }
                } else if host.is_none() {
                    host = Some(a);
                    break;
                }
            }
            if host.is_some() && i < args.len() {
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

/// `git` after its own options (`-C path`, `-c key=value`, `--git-dir path`).
fn git(args: &[&str], ctx: &Ctx, at: &Cwd, out: &mut Vec<RiskFinding>) {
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
        i += if matches!(*a, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path" | "--super-prefix" | "--config-env") { 2 } else { 1 };
    }
    let Some((sub, rest)) = args.get(i..).and_then(<[&str]>::split_first) else { return };
    let has = |w: &str| rest.contains(&w);
    let forced = long(rest, "--force") || rest.iter().any(|a| short(a, 'f'));
    let dry = long(rest, "--dry-run") || rest.iter().any(|a| short(a, 'n'));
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
            let mut dir = at.dir.clone().or_else(|| ctx.root.clone());
            for w in args[..i].windows(2).filter(|w| w[0] == "-C") {
                dir = resolve(w[1], dir.as_deref(), ctx.home.as_deref());
            }
            let repo = if ctx.remote { None } else { dir.as_deref().and_then(|d| GitRepo::find(d, ctx)) };
            git_push(rest, ctx.protected, repo.as_ref(), forced, out);
        }
        "reset" if long(rest, "--hard") => red(out, C::DestructiveGit, "git reset --hard", "throws away uncommitted changes"),
        "clean" if forced && !has("--dry-run") && !rest.iter().any(|a| short(a, 'n')) => red(out, C::DestructiveGit, "git clean -f", "deletes untracked files"),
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
                let target = resolve(&target, Some(&at), ctx.home.as_deref())?;
                break ctx.budget.read(&format!("{target}/HEAD")).map(|head| (target, head));
            }
            if at == "/" || !at.starts_with('/') || ctx.budget.exhausted.get() {
                break None;
            }
            at = parent_dir(&at).to_owned();
        };
        let (git_dir, head) = git_dir?;
        let common = match ctx.budget.read(&format!("{git_dir}/commondir")) {
            Some(c) => resolve(c.trim(), Some(&git_dir), None)?,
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
                out.extend(self.mapped(Some(&r), Some(branch))?);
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
    /// remote's `push` mappings: `src` itself when it has none. `None` when it cannot be told.
    fn mapped(&self, remote: Option<&str>, src: Option<&str>) -> Option<Vec<String>> {
        let src = match src {
            Some(s) => s.strip_prefix("refs/heads/").unwrap_or(s),
            None => self.branch.as_deref()?,
        };
        let mut out = Vec::new();
        for r in self.remotes(remote) {
            let maps = self.values(&format!("remote.{r}.push"));
            if maps.is_empty() {
                out.push(src.to_owned());
            }
            for m in maps {
                let m = m.trim_start_matches('+');
                let (from, to) = m.split_once(':').unwrap_or((m, m));
                if from.contains('*') || to.contains('*') {
                    return None;
                }
                let from = from.strip_prefix("refs/heads/").unwrap_or(from);
                let to = if to.is_empty() { from } else { to };
                if from == src || (from == "HEAD" && self.branch.as_deref() == Some(src)) {
                    out.push(to.to_owned());
                }
            }
        }
        Some(out)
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
            if let Some(file) = resolve(value, Some(parent_dir(path)), home) {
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
    let flags: &[&str] = match lang {
        Lang::Python => &["-c"],
        Lang::Js => &["-e", "--eval", "-p", "--print"],
        Lang::Ruby => &["-e"],
        Lang::Perl => &["-e", "-E"],
    };
    let (mut out, mut script) = (Vec::new(), false);
    let mut i = 0;
    while let Some(&a) = args.get(i) {
        let perl = matches!(lang, Lang::Perl) && a.starts_with('-') && !a.starts_with("--") && (a.ends_with('e') || a.ends_with('E'));
        if flags.contains(&a) || perl || (name == "deno" && a == "eval") {
            out.extend(args.get(i + 1).map(|c| (*c).to_owned()));
            i += 2;
            continue;
        }
        if let Some(code) = a.strip_prefix("--eval=").or_else(|| a.strip_prefix("--print=")) {
            out.push(code.to_owned());
        } else if a == "-m" || !a.starts_with('-') {
            script = true;
            break;
        }
        i += 1;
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
    for (dest, follows) in script_writes(lang, code) {
        match dest {
            Some(d) => check_write(&d, false, follows, ctx, at, out),
            None => unknown_write(out, "a script writes to a path built at run time".to_owned()),
        }
    }
    let shells_out = ["system", "subprocess", "exec", "spawn", "popen", "`", "%x"].iter().any(|m| code.contains(m));
    for lit in literals(code) {
        if let Some(k) = secret(&lit) {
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
fn script_writes(lang: Lang, code: &str) -> Vec<(Option<String>, bool)> {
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
        for args in call_args(code, call) {
            let Some(args) = args else {
                out.push((None, follows));
                continue;
            };
            out.extend(which.iter().filter_map(|&i| args.get(i)).map(|a| (string_literal(a), follows)));
        }
    }
    if matches!(lang, Lang::Python) {
        for args in call_args(code, "open") {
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
/// `None` for a call past the first [`CALL_TEXT`] characters read.
fn call_args(code: &str, name: &str) -> Vec<Option<Vec<String>>> {
    let mut out = Vec::new();
    let mut read = 0;
    for (k, _) in code.match_indices(&format!("{name}(")) {
        let head = name.split('.').next().unwrap_or(name);
        if code[..k].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') && !head.is_empty() {
            continue;
        }
        if read > CALL_TEXT {
            out.push(None);
            break;
        }
        let (mut args, mut cur, mut depth, mut quote) = (Vec::new(), String::new(), 0, None::<char>);
        let mut chars = code[k + name.len() + 1..].chars();
        while let Some(c) = chars.next() {
            read += 1;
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

/// The quoted strings in `code`.
fn literals(code: &str) -> Vec<String> {
    let mut out = Vec::new();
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
            if !lit.is_empty() {
                out.push(lit);
            }
        }
    }
    out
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
    let file_flag = args.iter().any(|a| matches!(*a, "-f" | "--file" | "-i") || a.starts_with("--file=") || a.contains(".read ") || a.starts_with(".read"));
    let redirected = s.redirects.iter().any(|(op, t)| op == "<" && !t.text.is_empty());
    let piped_file = prev.is_some_and(|p| {
        let texts = p.texts();
        let words: Vec<&str> = texts.iter().map(String::as_str).collect();
        let (start, _, _) = program_start(&words);
        words.get(start).is_some_and(|w| matches!(base(w), "cat" | "zcat" | "gunzip" | "bzcat" | "xzcat")) && words.len() > start + 1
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
    let (mut reads, mut writes): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
    for (op, t) in &s.redirects {
        let dup = op.ends_with('&') && t.text.chars().all(|c| c.is_ascii_digit() || c == '-');
        if op.contains("<<") || t.text.is_empty() || dup {
            continue;
        }
        if op.contains('>') { writes.push(&t.text) } else { reads.push(&t.text) }
    }
    if !TEXT.contains(&name) && !name.is_empty() {
        roles(name, args, &mut reads, &mut writes);
    }
    // `rsync` writes to another machine too; every other write names a file here, whatever
    // characters its name holds.
    if name == "rsync" {
        writes.retain(|w| pathish(w));
    }
    // `ls` arguments are names it lists, not files it reads.
    let named = |w: &&&str| name != "ls" || writes.contains(*w);
    // A `*`, `?` or `[` the shell expands: in a word it left as a glob. Quoted, it is a letter.
    let words = || s.words.iter().chain(s.redirects.iter().map(|(_, t)| t));
    let globs: HashSet<&str> = words().filter(|x| x.glob).map(|x| x.text.as_str()).collect();
    let globbed = |w: &str| globs.contains(w) || globs.iter().any(|g| g.contains(w));
    for w in reads.iter().chain(&writes).filter(named) {
        // A read through a link reads what the link points to (`envlink -> .env`).
        let linked = || resolve(w, at.dir.as_deref(), ctx.home.as_deref()).filter(|_| !ctx.remote && pathish(w)).and_then(|p| ctx.budget.real(&p));
        let literal = wild(w) && !globbed(w);
        let check = |p: &str| if literal { secret(&literal_glob(p)) } else { secret(p) };
        if let Some(kind) = check(w).or_else(|| linked().as_deref().and_then(check)) {
            red(out, C::SecretAccess, kind, format!("touches {w}"));
        }
    }
    if ctx.remote {
        return;
    }
    // These change the link itself, never the file it points to.
    let follows = !matches!(name, "rm" | "unlink" | "rmdir" | "mv" | "ln");
    // A `$` or backtick the shell leaves as a letter (`'$OUT'`): every word with this text
    // expands nothing.
    let (plain, expanding): (Vec<&Word>, Vec<&Word>) = words().partition(|x| x.vars.is_empty() && x.subs.is_empty());
    let texts = |ws: Vec<&'_ Word>| ws.into_iter().map(|x| x.text.clone()).collect::<HashSet<String>>();
    let (plain, expanding) = (texts(plain), texts(expanding));
    let literal_word = |w: &str| plain.contains(w) && !expanding.contains(w);
    for w in &writes {
        check_write(w, !literal_word(w), follows, ctx, at, out);
    }
    // The program text of `awk` and `jq` holds spaces and may start with `/`.
    let program_text = |w: &str| matches!(name, "awk" | "gawk" | "mawk" | "nawk" | "jq" | "yq") && w.contains(char::is_whitespace);
    for w in reads.iter().filter(|w| pathish(w) && !program_text(w)) {
        if resolve(w, at.dir.as_deref(), ctx.home.as_deref()).as_deref().is_some_and(|p| outside(p, ctx.root.as_deref(), ctx.allowed)) {
            caution(out, C::ScopeEscape, "read outside repo", format!("reads {w}, outside the repo"));
        }
    }
}

/// Adds what a write to `w` risks: a sensitive place, a place outside the repo, or a place that
/// cannot be told (a variable or substitution ward does not expand, a dangling link). `follows`:
/// the write goes through a link at `w` to what it points to.
fn check_write(w: &str, expands: bool, follows: bool, ctx: &Ctx, at: &Cwd, out: &mut Vec<RiskFinding>) {
    use RiskCategory as C;
    if ctx.remote {
        return;
    }
    if w.is_empty() {
        return;
    }
    let resolved = resolve(w, at.dir.as_deref(), ctx.home.as_deref());
    if resolved.is_none() && expands && w.contains(['$', '`']) {
        unknown_write(out, format!("cannot tell where {w} is"));
        return;
    }
    // A `$` or backtick the shell leaves as a letter is part of the name.
    let resolved = resolved.or_else(|| resolve_literal(w, at.dir.as_deref(), ctx.home.as_deref()));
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
    } else if p.as_deref().is_some_and(|p| outside(p, ctx.real_root.as_deref(), ctx.allowed)) {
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
    let value = |names: &[&str]| -> Option<&str> {
        args.iter().enumerate().find_map(|(i, a)| {
            names.iter().find_map(|n| {
                if a == n {
                    args.get(i + 1).copied()
                } else if n.starts_with("--") {
                    a.strip_prefix(n).and_then(|v| v.strip_prefix('='))
                } else {
                    a.strip_prefix(n).filter(|v| !v.is_empty())
                }
            })
        })
    };
    let has = |names: &[&str]| args.iter().any(|a| names.contains(a));
    let checks = if git { has(&["--check", "--stat", "--numstat", "--summary"]) && !has(&["--apply"]) } else { has(&["--dry-run", "-C", "--check"]) };
    if checks || (git && has(&["--cached"]) && !has(&["--index"])) {
        return;
    }
    let strip: usize = value(&["-p", "--strip"]).and_then(|n| n.parse().ok()).unwrap_or(usize::from(git));
    let valued: &[&str] = if git { &["-p", "--directory", "--include", "--exclude", "-C", "--whitespace"] } else { &["-p", "--strip", "-d", "--directory", "-i", "--input", "-o", "--output", "-r", "--reject-file", "-D", "--ifdef", "-F", "--fuzz", "-B", "--prefix", "-z", "--suffix", "-V", "--version-control"] };
    let mut files = Vec::new();
    let mut i = 0;
    while let Some(&a) = args.get(i) {
        i += 1;
        if valued.contains(&a) {
            i += 1;
        } else if !a.starts_with('-') || a == "-" {
            files.push(a);
        }
    }
    let mut here = at.clone();
    if !git && let Some(d) = value(&["-d", "--directory"]) {
        here.dir = resolve(d, at.dir.as_deref(), ctx.home.as_deref());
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
            .map(|p| p.split('\t').next().unwrap_or(p).trim())
            .filter(|p| *p != "/dev/null")
            .map(|p| p.split('/').skip(strip).collect::<Vec<_>>().join("/"));
        let renamed = ["rename to ", "rename from ", "copy to "].iter().find_map(|k| line.strip_prefix(k)).map(str::to_owned);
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

/// `path` is outside `root`, not a scratch place, and not in a folder the user opened.
fn outside(path: &str, root: Option<&str>, allowed: &[String]) -> bool {
    root.is_some_and(|r| !within(path, r)) && !is_temp(path) && !allowed.iter().any(|a| path_rule(a, path, root, true))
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
        Some(l) => resolve(l, at.dir.as_deref(), ctx.home.as_deref()).map(|p| parent_dir(&p).to_owned()),
        None => at.dir.clone(),
    };
    for t in targets {
        let resolved = resolve(t, from.as_deref(), ctx.home.as_deref()).map(|p| ctx.budget.real(&p).unwrap_or(p));
        // A link to a secret reads it once followed (`ln -s .env x && cat x`).
        if let Some(kind) = secret(t).or_else(|| resolved.as_deref().and_then(secret)) {
            red(out, RiskCategory::SecretAccess, kind, format!("links to {t}"));
        }
        let escapes = resolved.is_none_or(|p| outside(&p, ctx.real_root.as_deref(), ctx.allowed));
        if escapes {
            red(out, RiskCategory::ScopeEscape, "link outside repo", format!("links to {t}, outside the repo"));
        }
    }
}

/// The folder that holds `path`.
fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or(".", |(p, _)| if p.is_empty() { "/" } else { p })
}

/// Sorts the arguments of `name` into the files it reads and the files it writes. Flag values
/// that are patterns, messages, code or headers are neither.
fn roles<'a>(name: &str, args: &[&'a str], reads: &mut Vec<&'a str>, writes: &mut Vec<&'a str>) {
    let write_flags: &[&str] = match name {
        "curl" => &["-o", "--output", "-c", "--cookie-jar"],
        "wget" => &["-O", "--output-document", "-o", "--output-file", "-P", "--directory-prefix"],
        "sort" | "cc" | "gcc" | "clang" | "rustc" | "go" => &["-o"],
        "tar" => &["-C", "--directory"],
        "cp" | "mv" | "install" | "ln" => &["-t", "--target-directory"],
        "unzip" => &["-d"],
        _ => &[],
    };
    let skip_flags: &[&str] = match name {
        "git" => &["-c", "-m", "--message", "--author", "--grep", "-S", "-G", "--date", "-b", "-B"],
        "curl" => &["-H", "--header", "-X", "--request", "-u", "--user", "-A", "--user-agent", "-e", "--referer"],
        "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" => &["-e", "--regexp", "-g", "--glob", "-t", "--type", "-T", "-A", "-B", "-C", "-m", "--include", "--exclude", "--exclude-dir"],
        "sed" => &["-e", "--expression"],
        "find" => &["-name", "-iname", "-path", "-ipath", "-wholename", "-iwholename", "-regex", "-iregex", "-lname", "-ilname"],
        "scp" | "sftp" | "rsync" => &["-i", "-o", "-P", "-e", "-F", "-J"],
        n if lang(n).is_some() => &["-c", "-e", "-E", "--eval", "-p", "--print", "-m", "-W", "-X"],
        n if SQL.contains(&n) => &["-c", "--command", "-e", "--execute", "-Q", "-q", "-U", "-h", "-H", "-u", "--user", "--host"],
        _ => &[],
    };
    let mut pos: Vec<&'a str> = Vec::new();
    let mut i = 0;
    while let Some(&a) = args.get(i) {
        i += 1;
        if a == "--" {
            pos.extend(&args[i..]);
            break;
        }
        if !a.starts_with('-') || a.len() == 1 {
            pos.push(a);
            continue;
        }
        if let Some((flag, value)) = a.split_once('=') {
            if write_flags.contains(&flag) {
                writes.push(value);
            } else if !skip_flags.contains(&flag) {
                reads.push(value);
            }
        } else if write_flags.contains(&a) {
            writes.extend(args.get(i));
            i += 1;
        } else if skip_flags.contains(&a) {
            i += 1;
        }
    }
    let has = |w: &str| args.contains(&w);
    match name {
        "rm" | "unlink" | "rmdir" | "shred" | "mv" | "touch" | "mkdir" | "truncate" | "tee" => writes.extend(pos),
        "ln" if args.iter().any(|a| *a == "--symbolic" || short(a, 's')) => writes.extend(pos.last()),
        "cp" | "ln" | "install" | "rsync" => {
            if let Some((last, rest)) = pos.split_last() {
                writes.push(last);
                reads.extend(rest);
            }
        }
        "chmod" | "chown" | "chgrp" => writes.extend(pos.iter().skip(1)),
        "sed" | "perl" => {
            let in_place = args.iter().any(|a| a.starts_with("--in-place") || short(a, 'i'));
            let given = has("-e") || has("--expression") || has("-f") || (name == "perl" && args.iter().any(|a| short(a, 'e') || short(a, 'E')));
            // `sed -i '' …` on macOS: the empty word is the backup suffix, not the program.
            let suffix = args.windows(2).any(|w| w[1].is_empty() && w[0].starts_with('-') && !w[0].starts_with("--") && w[0].ends_with('i'));
            if suffix && pos.first() == Some(&"") {
                pos.remove(0);
            }
            let files = pos.get(usize::from(!given)..).unwrap_or_default();
            if in_place { writes.extend(files) } else { reads.extend(files) }
        }
        "dd" => {
            for a in args {
                if let Some(v) = a.strip_prefix("of=") {
                    writes.push(v);
                } else if let Some(v) = a.strip_prefix("if=") {
                    reads.push(v);
                }
            }
        }
        "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" => {
            let given = has("-e") || has("--regexp") || has("-f") || has("--file") || has("--files");
            reads.extend(pos.iter().skip(usize::from(!given)));
        }
        "git" => {
            let mut i = 0;
            while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
                if *a == "-C" {
                    reads.extend(args.get(i + 1));
                }
                i += if matches!(*a, "-C" | "-c") { 2 } else { 1 };
            }
            let skip = 1 + usize::from(pos.first() == Some(&"grep"));
            reads.extend(pos.iter().skip(skip));
            // `git clone <url> <dir>` and `git worktree add <dir>` write a new tree there.
            // `git mv` and `git rm` change the files they name.
            match pos.as_slice() {
                ["clone", _, dir, ..] | ["worktree", "add", dir, ..] => writes.push(dir),
                ["mv" | "rm", files @ ..] => writes.extend(files),
                _ => {}
            }
        }
        _ => reads.extend(pos),
    }
}

/// A word a command reads that can name a local file: no URL, no `host:path`, no `NAME=value`. A
/// space says nothing: the shell passes a quoted path with one as a single word.
fn pathish(word: &str) -> bool {
    !word.is_empty() && !word.contains("://") && !remote_spec(word) && !assignment(word)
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
pub(crate) fn secret(word: &str) -> Option<&'static str> {
    braces(&word.to_ascii_lowercase()).iter().find_map(|w| secret_word(w))
}

fn secret_word(word: &str) -> Option<&'static str> {
    let w = word.trim_start_matches('@');
    let w = match w.split_once('=') {
        Some((_, v)) if assignment(w) => v.trim_start_matches('@'),
        _ => w,
    };
    let w = match w.strip_prefix("${HOME}").or_else(|| w.strip_prefix("$HOME")) {
        Some(r) => format!("~{r}"),
        None => w.to_owned(),
    };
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
        return if wild(name) { glob(name, part) } else { part == name };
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
fn braces(word: &str) -> Vec<String> {
    const MAX: usize = 64;
    if word.len() > 4096 || word.matches('{').count() > MAX {
        return vec![flat(word)];
    }
    let (mut out, mut todo) = (Vec::new(), vec![word.to_owned()]);
    while let Some(w) = todo.pop() {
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

/// `path` (absolute) with the symlinks in the part of it that exists resolved, so a link in the
/// repo (`h -> ~`) cannot make a write outside it (`h/.zshrc`) look inside. `None` when the path
/// ends in a link whose target does not exist yet, so where a write lands cannot be told. Paths
/// stay as they are on Windows, for relative paths, and [`on_demand`].
pub(crate) fn real(path: &str, root: Option<&str>) -> Option<String> {
    real_with(path, root, &mut || true)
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

/// [`real`], asking `take` before each filesystem call; once it says no, the path stays as it is.
fn real_with(path: &str, root: Option<&str>, take: &mut dyn FnMut() -> bool) -> Option<String> {
    if cfg!(windows) || !path.starts_with('/') || on_demand(path, root) {
        return Some(path.to_owned());
    }
    // The part of `path` still to find; what follows it does not exist.
    let mut to = path.len();
    loop {
        let head = if to == 0 { "/" } else { &path[..to] };
        // Asking about a name longer than [`PATH_MAX`] always fails, and copies it.
        let short = to <= PATH_MAX;
        if !take() {
            return Some(path.to_owned());
        }
        if short && let Ok(found) = std::fs::canonicalize(head) {
            return Some(found.to_str().map_or_else(|| path.to_owned(), |f| normalize(&format!("{f}/{}", &path[to..]))));
        }
        if !take() {
            return Some(path.to_owned());
        }
        if short && to > 0 && std::fs::symlink_metadata(head).is_ok() {
            return None; // a dangling link, or one that cannot be followed
        }
        if to == 0 {
            return Some(path.to_owned());
        }
        to = path[..to].rfind('/').unwrap_or(0);
    }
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
pub(crate) fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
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
pub(crate) fn path_rule(pattern: &str, path: &str, root: Option<&str>, anchored: bool) -> bool {
    let pat = pattern.trim_end_matches('/');
    let comps = |s: &str| s.split('/').filter(|c| !c.is_empty() && *c != ".").map(str::to_owned).collect::<Vec<_>>();
    if !pat.contains('/') {
        let name = path.rsplit('/').next().unwrap_or(path);
        return !(pat.starts_with(".env") && env_example(name)) && glob(pat, name);
    }
    if let Some(rest) = pat.strip_prefix("~/") {
        return home_rest(path).is_some_and(|r| comps_match(&comps(rest), &comps(r))[0]);
    }
    if pat.starts_with('/') {
        return path.starts_with('/') && comps_match(&comps(pat), &comps(path))[0];
    }
    if anchored {
        let rel = root.and_then(|r| path.strip_prefix(r)).filter(|r| r.is_empty() || r.starts_with('/'));
        return rel.is_some_and(|r| comps_match(&comps(pat), &comps(r))[0]);
    }
    let parts = comps(path);
    comps_match(&comps(pat), &parts)[..parts.len()].contains(&true)
}

/// For each `k`, whether `pat` matches `path[k..]`: a table filled from the last component back, so
/// a rule with many `**` costs its length times the path's.
fn comps_match(pat: &[String], path: &[String]) -> Vec<bool> {
    let n = path.len();
    let mut ends: Vec<bool> = (0..=n).map(|k| k == n).collect();
    for (i, p) in pat.iter().enumerate().rev() {
        if p == "**" {
            for k in (0..n).rev() {
                ends[k] |= ends[k + 1];
            }
        } else if p == "*" && i + 1 == pat.len() {
            ends = (0..=n).map(|k| k < n).collect();
        } else {
            ends = (0..=n).map(|k| k < n && ends[k + 1] && glob(p, &path[k])).collect();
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
    text.contains("-----BEGIN")
        || PREFIXES.iter().any(|p| {
            text.match_indices(p).any(|(i, _)| text[i + p.len()..].chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')).count() >= 16)
        })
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
