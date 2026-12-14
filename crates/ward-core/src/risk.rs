//! Which shell commands destroy work, so the rail marks their asks and makes their confirm burn,
//! and which are routine, so one-click Allow may send them on the first press.

/// True when `command` would delete files or history that a plain undo cannot bring back:
/// `rm -r`, any `sudo rm` or `doas rm`, `find -delete`, `git push --force` or a `+` refspec, `git reset
/// --hard`, `git clean -f`, an SQL client running `DROP TABLE` or `DROP DATABASE`, `chmod -R
/// 777`, `mkfs` and `dd of=`. The command is
/// split into words as a shell would, so quoted text (an `echo`, a `grep` pattern) stays an
/// argument and is never read as a command; only `sh -c` and an SQL client read theirs.
pub fn destructive(command: &str) -> bool {
    !kinds(command).is_empty()
}

/// The kinds of destructive command in `command`, once each in the order they appear, named
/// without their arguments (`rm -r`, `git push --force`), so a report can count them and never
/// print a path.
pub fn kinds(command: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    collect(command, &mut out);
    out
}

/// Adds the kinds in `command` to `out`, each once, reading into `sh -c` strings, `$(…)` and
/// backticks, and SQL.
fn collect(command: &str, out: &mut Vec<&'static str>) {
    for words in commands(command) {
        judge(&words, out);
    }
    for inner in substitutions(command) {
        collect(&inner, out);
    }
}

/// The commands a shell runs to fill in `line`: each `$(…)` and `` `…` `` outside single
/// quotes, which run inside double quotes too. An unclosed one runs to the end.
fn substitutions(line: &str) -> Vec<String> {
    let (mut out, mut single, mut double) = (Vec::new(), false, false);
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !double => single = !single,
            _ if single => {}
            '"' => double = !double,
            '\\' => {
                chars.next();
            }
            '$' if chars.next_if_eq(&'(').is_some() => {
                let (mut depth, mut inner) = (1, String::new());
                for c in chars.by_ref() {
                    depth += match c {
                        '(' => 1,
                        ')' => -1,
                        _ => 0,
                    };
                    if depth == 0 {
                        break;
                    }
                    inner.push(c);
                }
                out.push(inner);
            }
            // Inside backticks `\`` is a nested backtick and `\\` a backslash.
            '`' => {
                let mut inner = String::new();
                while let Some(c) = chars.next().filter(|&c| c != '`') {
                    match (c, chars.peek()) {
                        ('\\', Some(&n @ ('`' | '\\'))) => {
                            inner.push(n);
                            chars.next();
                        }
                        _ => inner.push(c),
                    }
                }
                out.push(inner);
            }
            _ => {}
        }
    }
    out
}

fn add(out: &mut Vec<&'static str>, kind: &'static str) {
    if !out.contains(&kind) {
        out.push(kind);
    }
}

/// A command "Allow routine commands in one click" sends on the first press: a program, the
/// words that must follow it, and a flag it must carry. Each only reads, or builds and tests.
struct Routine {
    program: &'static str,
    words: &'static [&'static str],
    needs: Option<&'static str>,
}

const fn r(program: &'static str, words: &'static [&'static str]) -> Routine {
    Routine { program, words, needs: None }
}

/// The routine commands, in one table.
const ROUTINE: &[Routine] = &[
    r("ls", &[]),
    r("pwd", &[]),
    r("cat", &[]),
    r("head", &[]),
    r("tail", &[]),
    r("wc", &[]),
    r("git", &["status"]),
    r("git", &["diff"]),
    r("git", &["log"]),
    r("git", &["show"]),
    r("cargo", &["test"]),
    r("cargo", &["check"]),
    r("cargo", &["build"]),
    r("cargo", &["clippy"]),
    Routine { program: "cargo", words: &["fmt"], needs: Some("--check") },
    r("npm", &["test"]),
    r("npm", &["run", "test"]),
    r("npm", &["run", "lint"]),
    r("pnpm", &["test"]),
    r("pnpm", &["run", "test"]),
    r("pnpm", &["lint"]),
    r("pnpm", &["run", "lint"]),
    r("yarn", &["test"]),
    r("yarn", &["run", "test"]),
    r("yarn", &["lint"]),
    r("yarn", &["run", "lint"]),
    r("bun", &["test"]),
    r("bun", &["run", "test"]),
    r("bun", &["run", "lint"]),
    r("go", &["test"]),
    r("go", &["vet"]),
    r("pytest", &[]),
];

/// The only flags each routine program may carry, with or without `=value`. Any other flag takes
/// two presses: some write files (`cargo clippy --fix`), some run another program
/// (`go test -exec`, `go vet -vettool`, `cargo --config`, `pytest -p`). `-5` style counts pass.
/// For cargo, the words after `--` follow [`cargo_passes`].
const FLAGS: &[(&str, &[&str])] = &[
    ("ls", &["-l", "-a", "-la", "-al", "-lh", "-lah", "-h", "-1", "-R"]),
    ("pwd", &[]),
    ("cat", &["-n"]),
    ("head", &["-n"]),
    ("tail", &["-n"]),
    ("wc", &["-l", "-w", "-c"]),
    ("git", &["--stat", "--oneline", "--name-only", "--name-status", "-p", "--patch", "--short", "-s", "-b", "--porcelain", "--cached", "--staged", "--graph", "--decorate", "--all", "-n"]),
    ("cargo", &["-p", "--package", "--workspace", "--all", "--all-targets", "--all-features", "--no-default-features", "-F", "--features", "--lib", "--bins", "--tests", "--release", "-q", "--quiet", "-v", "--verbose", "--check", "--no-fail-fast", "--locked", "--frozen", "--offline"]),
    ("npm", &[]),
    ("pnpm", &[]),
    ("yarn", &[]),
    ("bun", &[]),
    ("go", &["-v", "-race", "-count", "-run", "-short", "-cover"]),
    ("pytest", &["-q", "-x", "-v", "-k", "-s", "--maxfail"]),
];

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
    count || FLAGS.iter().any(|(p, flags)| *p == program && flags.contains(&name))
}

/// True when every command in `command` is on [`ROUTINE`], with no redirection (`>`, `<`), no
/// expansion or substitution (`$`, backticks), no comment (`#`) or line continuation (`\`), no
/// `sudo`, `NAME=value` or path to the program, and no flag outside [`FLAGS`]. Anything else takes
/// two presses.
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
                *program == r.program && args.len() >= r.words.len() && args.iter().zip(r.words).all(|(a, w)| a == w) && r.needs.is_none_or(|n| args.iter().any(|a| a == n))
            };
            !writes && ROUTINE.iter().any(listed)
        })
}

/// The simple commands in `line`, each as its words with quotes removed. `;`, `&&`, `||`, `|`,
/// `&`, `(`, `)` and newlines outside quotes end a command, so a subshell's commands count; a
/// backslash before a newline outside single quotes joins the lines. An unclosed quote runs to
/// the end.
fn commands(line: &str) -> Vec<Vec<String>> {
    let (mut out, mut words, mut word) = (Vec::new(), Vec::new(), None::<String>);
    let mut quote = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None | Some('"'), '\\') if chars.next_if_eq(&'\n').is_some() => {}
            (Some('"'), '\\') => word.get_or_insert_default().extend(chars.next()),
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, '\\') => word.get_or_insert_default().extend(chars.next()),
            (None, ';' | '&' | '|' | '\n' | '(' | ')') => {
                words.extend(word.take());
                out.push(std::mem::take(&mut words));
            }
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    out.push(words);
    out.retain(|w| !w.is_empty());
    out
}

/// A short flag cluster (`-rf`) that holds `flag`.
fn short(word: &str, flag: char) -> bool {
    word.starts_with('-') && !word.starts_with("--") && word.contains(flag)
}

/// Programs that run the command after them, with their options that take the next word as a
/// value. `timeout` also takes a duration before the command.
const WRAPPERS: &[(&str, &[&str])] = &[
    ("sudo", &["-u", "-g", "-C", "-p", "-h", "-U", "-r", "-t", "-D", "-R", "-T"]),
    ("doas", &["-u", "-C"]),
    ("env", &["-u", "-C", "-S", "--unset", "--chdir", "--split-string"]),
    ("nohup", &[]),
    ("time", &["-o", "-f"]),
    ("nice", &["-n", "--adjustment"]),
    ("exec", &["-a"]),
    ("command", &[]),
    ("xargs", &["-I", "-J", "-n", "-L", "-P", "-R", "-s", "-d", "-E", "-a", "--max-args", "--max-procs", "--delimiter", "--arg-file", "--max-lines", "--max-chars"]),
    ("timeout", &["-s", "-k", "--signal", "--kill-after"]),
];

/// Shell words that come before a command and are not its program.
const KEYWORDS: &[&str] = &["{", "}", "!", "if", "then", "elif", "else", "while", "until", "do"];

/// Adds the kinds of one simple command to `out`.
fn judge(words: &[String], out: &mut Vec<&'static str>) {
    let mut words = words.iter().map(String::as_str).peekable();
    let mut sudo = false;
    // Shell keywords, wrappers and `NAME=value` before the program, with their options.
    while let Some(&w) = words.peek() {
        let name = w.rsplit('/').next().unwrap_or(w);
        if KEYWORDS.contains(&w) || (w.contains('=') && !w.starts_with('-')) {
            words.next();
        } else if let Some((_, valued)) = WRAPPERS.iter().find(|(n, _)| *n == name) {
            sudo |= matches!(name, "sudo" | "doas");
            words.next();
            while let Some(opt) = words.next_if(|o| o.starts_with('-')) {
                if valued.contains(&opt) {
                    // `env -S` splits its value into the command it runs.
                    if let Some(value) = words.next()
                        && matches!(opt, "-S" | "--split-string")
                    {
                        collect(value, out);
                    }
                }
            }
            if name == "timeout" {
                words.next();
            }
        } else {
            break;
        }
    }
    let Some(program) = words.next() else { return };
    let args: Vec<&str> = words.collect();
    let has = |w: &str| args.contains(&w);
    let kind = |yes: bool, kind| yes.then_some(kind);
    let one = match program.rsplit('/').next().unwrap_or(program) {
        "rm" if has("--recursive") || args.iter().any(|a| short(a, 'r') || short(a, 'R')) => Some("rm -r"),
        "rm" => kind(sudo, "sudo rm"),
        "git" => git(&args),
        "find" => {
            // `-exec rm -rf {} ;` runs its words up to `;` or `+` for each file.
            let mut rest = args.iter();
            while rest.any(|a| matches!(*a, "-exec" | "-execdir" | "-ok" | "-okdir")) {
                let run: Vec<String> = rest.by_ref().take_while(|a| !matches!(**a, ";" | "+")).map(|a| (*a).to_owned()).collect();
                judge(&run, out);
            }
            kind(has("-delete"), "find -delete")
        }
        "sh" | "bash" | "zsh" | "dash" => {
            if let Some(c) = args.iter().position(|a| short(a, 'c')).and_then(|i| args[i + 1..].iter().find(|a| **a != "--")) {
                collect(c, out);
            }
            None
        }
        "eval" => {
            collect(&args.join(" "), out);
            None
        }
        "chmod" => kind((has("--recursive") || args.iter().any(|a| short(a, 'R'))) && args.iter().any(|a| matches!(*a, "777" | "0777")), "chmod -R 777"),
        "dd" => kind(args.iter().any(|a| a.starts_with("of=")), "dd of="),
        "psql" | "mysql" | "mariadb" | "sqlite3" | "sqlcmd" | "duckdb" => {
            drops(&args.join(" "), out);
            None
        }
        p if p == "mkfs" || p.starts_with("mkfs.") => Some("mkfs"),
        p if p.eq_ignore_ascii_case("drop") => {
            drops(&format!("{p} {}", args.join(" ")), out);
            None
        }
        _ => None,
    };
    if let Some(kind) = one {
        add(out, kind);
    }
}

/// `git` after its own options (`-C path`, `-c key=value`, `--git-dir path`).
fn git(args: &[&str]) -> Option<&'static str> {
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += if matches!(*a, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") { 2 } else { 1 };
    }
    let (sub, rest) = args.get(i..).and_then(<[&str]>::split_first)?;
    let has = |w: &str| rest.contains(&w);
    let forced = has("--force") || rest.iter().any(|a| short(a, 'f'));
    match *sub {
        // A `+` refspec (`+main`, `+HEAD:main`) forces that one ref.
        "push" if forced || rest.iter().any(|a| a.len() > 1 && a.starts_with('+')) => Some("git push --force"),
        "reset" if has("--hard") => Some("git reset --hard"),
        "clean" if forced && !has("--dry-run") && !rest.iter().any(|a| short(a, 'n')) => Some("git clean -f"),
        _ => None,
    }
}

/// Adds each drop in `sql` to `out`, in any case and spacing: `DROP TABLE`, `DROP DATABASE`.
fn drops(sql: &str, out: &mut Vec<&'static str>) {
    let words: Vec<String> = sql.split(|c: char| c.is_whitespace() || c == ';').filter(|w| !w.is_empty()).map(str::to_ascii_uppercase).collect();
    for w in words.windows(2) {
        match (w[0].as_str(), w[1].as_str()) {
            ("DROP", "TABLE") => add(out, "DROP TABLE"),
            ("DROP", "DATABASE") => add(out, "DROP DATABASE"),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    //! Failure modes. Missed: a flag cluster (`-fr`, `-Rf`), a long flag, a command after `&&`,
    //! `;` or `|`, a wrapper (`sudo`, `env`, `xargs`, `bash -c "…"`), a path to the binary,
    //! lower-case SQL. Flagged by mistake: the words inside an `echo`, a `grep` pattern or a
    //! commit message, `--force-with-lease`, `--force` meant for another program, a word that only
    //! contains `rm`, a safe mode of the same command (`git reset --soft`, `git clean -n`,
    //! `chmod -R 755`). Broken input: empty text, an unclosed quote.

    use super::{destructive, routine};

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
