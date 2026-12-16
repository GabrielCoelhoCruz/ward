//! Property tests (tear-pbt) for the two safety tables in `risk`: a destructive command must stay
//! destructive in every shell context that runs it, quoted text must never count, and a command
//! one-click Allow sends must never be destructive.

use tear_pbt::prelude::*;
use ward_core::risk::{destructive, routine};

/// Commands that destroy work, one of each kind.
const DESTRUCTIVE: &[&str] = &[
    "rm -rf target",
    "rm -R build",
    "sudo rm notes.txt",
    "git push --force",
    "git push origin +main",
    "git reset --hard",
    "git clean -fdx",
    "find . -delete",
    "chmod -R 777 .",
    "mkfs.ext4 /dev/sdb1",
    "dd if=x.iso of=/dev/disk2",
    "psql -c 'DROP TABLE users'",
];

/// Commands that change nothing a plain undo cannot bring back.
const SAFE: &[&str] = &["ls -la", "cargo test", "git status", "rm notes.txt", "git push", "echo hi", "cat a.txt"];

/// A shell context that runs `{}` as a command, the way bash and zsh do.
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
    "while false; do {}; done",
    "for f in a b; do {}; done",
    "until true; do {}; done",
    "echo $({})",
    "echo \"$({})\"",
    "echo `{}`",
    "cat <({})",
    "eval '{}'",
    "bash -c '{}'",
    "sh -c -- '{}'",
    "zsh -lc '{}'",
    "sudo {}",
    "sudo -p pw {}",
    "sudo -u root {}",
    "env FOO=1 {}",
    "env -u FOO {}",
    "nice -n 10 {}",
    "nohup {}",
    "time {}",
    "timeout 30 {}",
    "xargs {}",
    "xargs -n 1 {}",
    "xargs -I x {}",
    "exec {}",
    "command {}",
    "doas {}",
    "find . -exec {} \\;",
    "find . -execdir {} +",
];

#[tear_pbt::test(runs = 200)]
fn git_options_before_the_subcommand_do_not_hide_it() {
    let opts = gens::vec(gens::constant_from(vec!["-C ../repo", "-c core.x=y", "--git-dir .git", "--git-dir=.git", "--work-tree .", "--namespace ns", "--no-pager", "-P"]), 0..=3);
    let sub = gens::constant_from(vec![
        "push --force",
        "push -f origin main",
        "reset --hard",
        "clean -fd",
        "config --global user.name x",
        "config core.hooksPath .h",
        "rm -rf .",
        "update-ref -d refs/heads/x",
        "filter-branch --tree-filter x HEAD",
        "filter-repo --path src",
        "gc --prune=now",
        "worktree remove --force ../w",
        "reflog expire --expire=now --all",
    ]);
    property(gens::tuple((opts, sub)), |_cx, (opts, sub)| {
        let command = format!("git {} {sub}", opts.join(" "));
        prop_assert!(destructive(&command), "missed: {command}");
    })
    .check();
}

/// A shell context where `{}` is only text: an argument, a pattern, a message.
const TEXT: &[&str] = &["echo '{}'", "printf '%s' '{}'", "grep -n '{}' src", "git commit -m '{}'", "rg -- '{}' docs", "echo '$({})'"];

/// `inner` in `context`, with single quotes inside `'…'` and backticks inside `` `…` `` escaped as
/// the shell needs them.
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

/// `inner` wrapped in up to three contexts drawn from `table`.
fn nest(table: &'static [&'static str], inner: &'static [&'static str]) -> Gen<String> {
    gens::tuple((gens::constant_from(inner.to_vec()), gens::vec(gens::constant_from(table.to_vec()), 0..=3))).map(|(core, contexts)| contexts.iter().fold(core.to_owned(), |c, ctx| fill(ctx, &c)))
}

#[tear_pbt::test(runs = 500)]
fn a_destructive_command_stays_destructive_in_every_context_that_runs_it() {
    property(nest(RUNS, DESTRUCTIVE), |_cx, command| {
        prop_assert!(destructive(&command), "missed: {command}");
    })
    .check();
}

#[tear_pbt::test(runs = 500)]
fn a_safe_command_stays_safe_in_every_context_that_runs_it() {
    property(nest(RUNS, SAFE), |_cx, command| {
        // `env FOO=1 (ls)` is a syntax error that runs nothing: a `(` opens a subshell only where
        // a command may start.
        assume!(!subshell_after_a_word(&command));
        // A plain `rm` is destructive when it runs privileged or over many inputs (`xargs`,
        // `find -exec`): what it deletes is not the one file the line names.
        let wide_rm = ["sudo", "doas", "xargs", "-exec"].iter().any(|w| command.contains(w)) && command.contains("rm ");
        prop_assert!(wide_rm || !destructive(&command), "flagged: {command}");
    })
    .check();
}

/// A `(` right after an argument (`env FOO=1 (…)`), where the shell reads a syntax error.
fn subshell_after_a_word(command: &str) -> bool {
    command.match_indices(" (").any(|(i, _)| {
        let before = command[..i].split_whitespace().last().unwrap_or("");
        !before.is_empty() && !matches!(before, "then" | "do" | "else" | "if" | "while" | "until" | "!" | "{" | "&&" | "||" | "|" | "(") && !before.ends_with(';')
    })
}

#[tear_pbt::test(runs = 300)]
fn a_destructive_command_as_text_is_not_destructive() {
    let text = gens::tuple((gens::constant_from(DESTRUCTIVE.to_vec()), gens::constant_from(TEXT.to_vec()), gens::constant_from(RUNS.to_vec())))
        .map(|(core, text, outer)| fill(outer, &fill(text, core)));
    property(text, |_cx, command| {
        prop_assert!(!destructive(&command), "flagged text: {command}");
    })
    .check();
}

/// Words a command line is built from: routine programs, their flags, destructive words and
/// shell punctuation.
const WORDS: &[&str] = &[
    "ls", "cat", "git", "status", "log", "diff", "push", "reset", "clean", "cargo", "test", "fmt", "rm", "find", "chmod", "dd", "sudo", "env", "bash", "-c", "-r", "-rf", "-f", "-R", "--hard", "--force",
    "-delete", "-exec", "777", "of=/dev/x", "+main", "--", "-n", "-la", "--check", "a.txt", "'", "\"", ";", "&&", "|", "(", ")", "{", "}", "!", "then", "do", "\n", "=", "x=1",
];

#[tear_pbt::test(runs = 2000)]
fn a_routine_command_is_never_destructive() {
    let line = gens::vec(gens::constant_from(WORDS.to_vec()), 1..=8).map(|w| w.join(" "));
    property(line, |cx, command| {
        let r = routine(&command);
        cx.collect(if r { "routine" } else { "two presses" });
        prop_assert!(!(r && destructive(&command)), "one-click destructive: {command:?}");
    })
    .check();
}

#[tear_pbt::test(runs = 1000)]
fn any_text_is_judged_without_a_panic() {
    property(gens::string().max_len(40), |_cx, text| {
        let _ = (destructive(&text), routine(&text), ward_core::risk::kinds(&text));
    })
    .check();
}


/// Plain words and the operators between them.
const PLAIN: &[&str] = &["rm", "-rf", "dist", "git", "push", "origin", "main", "cat", "a.txt", "--force", "&&", ";", "|", "||"];

/// `word` quoted one of the ways that leaves its text as it is.
fn requote(word: &str, how: usize) -> String {
    if matches!(word, "&&" | ";" | "|" | "||") {
        return word.to_owned();
    }
    match how {
        0 => word.to_owned(),
        1 => format!("'{word}'"),
        2 => format!("\"{word}\""),
        _ => format!("\\{word}"),
    }
}

#[tear_pbt::test(runs = 500)]
fn quoting_plain_words_keeps_the_same_command_and_the_same_risk() {
    use ward_core::risk::{kinds, same_command};
    let g = gens::vec(gens::tuple((gens::constant_from(PLAIN.to_vec()), gens::usize_range(0..=3))), 1..=8);
    property(g, |cx, words| {
        let a = words.iter().map(|(w, _)| *w).collect::<Vec<_>>().join(" ");
        let b = words.iter().map(|(w, how)| requote(w, *how)).collect::<Vec<_>>().join("  ");
        cx.collect(if a == b.replace("  ", " ") { "unchanged" } else { "requoted" });
        prop_assert!(same_command(&a, &b), "{a:?} vs {b:?}");
        prop_assert_eq!(kinds(&a), kinds(&b), "{a:?} vs {b:?}");
    })
    .check();
}

#[tear_pbt::test(runs = 500)]
fn quoting_an_expansion_differently_is_another_command() {
    use ward_core::risk::same_command;
    let special = gens::constant_from(vec!["$OUT", "${OUT}", "dist*", "~/x", "{a,b}", "$(date)", "`date`", "a?b", "[ab]"]);
    let ways = gens::constant_from(vec![("{}", "'{}'"), ("{}", "\"{}\""), ("'{}'", "\"{}\"")]);
    property(gens::tuple((special, ways, gens::constant_from(vec!["echo {}", "rm -rf {}", "cat {} > out", "ls && rm {}"]))), |cx, (word, (x, y), line)| {
        // Single and double quotes differ only for what double quotes still expand.
        assume!(x == "{}" || word.contains(['$', '`']));
        let (a, b) = (line.replace("{}", &x.replace("{}", word)), line.replace("{}", &y.replace("{}", word)));
        cx.collect(format!("{x} vs {y}"));
        prop_assert!(!same_command(&a, &b), "{a:?} vs {b:?}");
    })
    .check();
}
