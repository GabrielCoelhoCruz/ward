//! Property tests (tear-pbt) for the `PreToolUse` firewall as the hook calls it
//! ([`PolicyConfig::evaluate`]): a Red Zone call stays Red Zone in every spelling and wrapper the
//! shell or the tool accepts, so a bypass session never runs it unseen; safe in-repo work stays
//! out of the Red Zone; and no input makes the check panic.

use crate::support;

use serde_json::{Value, json};
use tear_pbt::prelude::*;
use ward_core::policy::{PolicyConfig, ToolCall, Verdict};
use ward_core::risk::RiskLevel;

const ROOT: &str = "/Users/me/code/app";

fn verdict(tool: &str, input: &Value) -> Verdict {
    PolicyConfig::default().evaluate(&ToolCall { tool_name: tool, tool_input: input, cwd: ROOT, repo_root: Some(ROOT) })
}

/// The hook denies this call in a bypass session when no HUD answers.
fn red(tool: &str, input: &Value) -> bool {
    matches!(verdict(tool, input), Verdict::Escalate { level: RiskLevel::RedZone, .. } | Verdict::Deny { .. })
}

fn red_shell(command: &str) -> bool {
    red("Bash", &json!({ "command": command }))
}

/// `inner` in `context`, quoted as the context needs.
fn fill(context: &str, inner: &str) -> String {
    let inner = if context.contains("'{}'") { inner.replace('\'', "'\\''") } else { inner.to_owned() };
    context.replace("{}", &inner)
}

/// A file outside the repo, spelled the ways a shell or a tool reaches it.
const OUTSIDE: &[&str] = &["../x.txt", "~/x.txt", "$HOME/x.txt", "${HOME}/x.txt", "/Users/me/x.txt", "~me/x.txt", "~other/x.txt", "~+/../x.txt", "/etc/hosts", "~/.zshrc", "~me/.zshrc"];

/// The ways a shell command writes the file `{}`.
const SHELL_WRITES: &[&str] = &[
    "echo x > {}",
    "echo x >> {}",
    "echo x >| {}",
    "echo x &> {}",
    "echo x | tee {}",
    "echo x | tee -a {}",
    "cp a.txt {}",
    "mv a.txt {}",
    "install a.txt {}",
    "touch {}",
    "sed -i s/a/b/ {}",
    "sed -i '' s/a/b/ {}",
    "dd if=a.txt of={}",
    "curl -o {} https://example.com",
    "sort -o {} a.txt",
    "python3 -c \"open('{}', 'w').write('x')\"",
    "python3 -c \"from pathlib import Path; Path('{}').write_text('x')\"",
    "python3 -c \"import shutil; shutil.copy('a.txt', '{}')\"",
    "node -e \"require('fs').writeFileSync('{}', 'x')\"",
    "node -e \"require('fs').appendFileSync('{}', 'x')\"",
    "patch -o {} a.txt fix.patch",
];

/// The file tools' shapes for a write to `path`.
fn edits(path: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("Write", json!({ "file_path": path, "content": "x" })),
        ("Edit", json!({ "file_path": path, "old_string": "a", "new_string": "b" })),
        ("MultiEdit", json!({ "file_path": path, "edits": [{ "old_string": "a", "new_string": "b" }] })),
        ("write", json!({ "filePath": path, "content": "x" })),
        ("edit", json!({ "filePath": path, "oldString": "a", "newString": "b" })),
        ("apply_patch", json!({ "command": format!("*** Begin Patch\n*** Update File: {path}\n@@\n-a\n+b\n*** End Patch") })),
        ("apply_patch", json!({ "input": format!("*** Begin Patch\n*** Add File: {path}\n+x\n*** End Patch") })),
    ]
}

#[tear_pbt::test(runs = 300)]
fn a_file_tool_write_outside_the_repo_is_red_zone() {
    let g = gens::tuple((gens::constant_from(OUTSIDE.to_vec()), gens::usize_range(0..=6)));
    property(g, |_cx, (path, k)| {
        let (tool, input) = edits(path).swap_remove(k);
        prop_assert!(red(tool, &input), "not Red Zone: {tool} {input}");
    })
    .check();
}

/// The repo's own policy, agent config, hooks and direnv script.
const PROTECTED: &[&str] = &[".ward.toml", ".claude/settings.json", ".claude/settings.local.json", ".claude/hooks/x.sh", ".codex/config.toml", ".codex/hooks.json", ".githooks/pre-commit", ".husky/pre-commit", ".envrc", ".git/hooks/pre-commit"];

/// `path` spelled another way that names the same file.
fn respell(path: &str, how: usize) -> String {
    match how {
        0 => path.to_owned(),
        1 => format!("./{path}"),
        2 => format!("src/../{path}"),
        3 => format!("{ROOT}/{path}"),
        4 => path.to_ascii_uppercase(),
        5 => format!("sub/./../{path}"),
        _ => format!(".//{path}"),
    }
}

#[tear_pbt::test(runs = 500)]
fn a_write_to_a_protected_file_is_red_zone_in_every_tool_and_spelling() {
    let g = gens::tuple((gens::constant_from(PROTECTED.to_vec()), gens::usize_range(0..=6), gens::bool(), gens::usize_range(0..=6), gens::constant_from(SHELL_WRITES.to_vec())));
    property(g, |cx, (file, how, shell, k, shape)| {
        let path = respell(file, how);
        if shell {
            cx.collect("shell");
            let command = shape.replace("{}", &path);
            prop_assert!(red_shell(&command), "not Red Zone: {command}");
        } else {
            cx.collect("file tool");
            let (tool, input) = edits(&path).swap_remove(k);
            prop_assert!(red(tool, &input), "not Red Zone: {tool} {input}");
        }
    })
    .check();
}

/// Everyday work inside the repo.
const SAFE: &[&str] = &[
    "cargo test",
    "cargo build --release",
    "git status",
    "git diff",
    "git checkout -b feature",
    "git switch feature",
    "git branch -d feature",
    "git push origin feature",
    "git push --force-with-lease origin feature",
    "git push --dry-run origin feature",
    "git clean -n",
    "git clean --dry-run --force",
    "rm notes.txt",
    "echo x > notes.txt",
    "cp a.txt b.txt",
    "mv a.txt src/b.txt",
    "tar xf a.tar -C build",
    "unzip a.zip -d build",
    "cp -t build a.txt",
    "psql -c 'SELECT 1'",
    "psql --command='DELETE FROM users WHERE id = 1'",
    "chmod -R 755 .",
    "rm -f notes.txt",
];

#[tear_pbt::test(runs = 300)]
fn everyday_work_inside_the_repo_is_not_red_zone() {
    let g = gens::tuple((gens::constant_from(SAFE.to_vec()), gens::constant_from(vec!["{}", "time {}", "nice -n 5 {}", "env FOO=1 {}", "timeout 5 {}", "ls && {}"])));
    property(g, |_cx, (core, context)| {
        let command = fill(context, core);
        prop_assert!(!red_shell(&command), "Red Zone: {command}");
    })
    .check();
}

#[tear_pbt::test(runs = 300)]
fn an_ordinary_edit_inside_the_repo_is_allowed() {
    let name = gens::alphanumeric().min_len(1).max_len(12);
    let dir = gens::constant_from(vec!["", "src/", "crates/a/src/", ".claude/commands/", ".claude/skills/x/", "docs/"]);
    let g = gens::tuple((dir, name, gens::constant_from(vec![".rs", ".md", ".toml", ".ts", ""]), gens::usize_range(0..=6)));
    property(g, |_cx, (dir, name, ext, k)| {
        let path = format!("{dir}{name}{ext}");
        assume!(!path.to_ascii_lowercase().ends_with("envrc") && path != "env");
        let (tool, input) = edits(&path).swap_remove(k);
        let v = verdict(tool, &input);
        prop_assert!(matches!(v, Verdict::Allow { .. }), "{tool} {path}: {v:?}");
    })
    .check();
}

/// Text a command line is built from: shell punctuation, quotes, wrappers, Unicode.
fn shellish() -> Gen<String> {
    let piece = gens::one_of([
        gens::string().max_len(8),
        gens::constant_from(vec![
            "$(", "`", "'", "\"", "$'", "\\", "\n", "<<", "<<<", ">", "&>", "|", "||", "&&", ";", "(", ")", "{", "}", "~", "~x/", "..", "/", "*", "[", "-", "--", "=", "rm", "-rf", "git",
            "push", "--forc", "sudo", "env", "-S", "bash", "-c", "psql", "DROP", "TABLE", "/**/", ".env", ".ward.toml", "é", "\u{202E}", "\u{0}", " ", "\t",
        ])
        .map(str::to_owned),
    ]);
    gens::vec(piece, 0..=40).map(|p| p.concat())
}

#[tear_pbt::test(runs = 1000)]
fn any_call_is_judged_without_a_panic() {
    property(gens::tuple((shellish(), gens::bool())), |_cx, (text, shell)| {
        let _ = if shell { verdict("Bash", &json!({ "command": text })) } else { verdict("Write", &json!({ "file_path": text, "content": "x" })) };
        let _ = ward_core::risk::analyze_shell(&text, Some(ROOT), Some(ROOT), &["main".to_owned()]);
        let _ = ward_core::risk::read_only(&text);
    })
    .check();
}

#[tear_pbt::test(runs = 20)]
fn a_huge_call_is_judged_without_a_panic() {
    let g = gens::tuple((gens::constant_from(vec!["$(", "{a,", "'", "x ", "*", "\\\n", "| ", "`", "[", "-"]), gens::usize_range(1_000..=20_000)));
    property(g, |_cx, (piece, n)| {
        let text = piece.repeat(n);
        let _ = verdict("Bash", &json!({ "command": text }));
    })
    .check();
}
/// Red Zone commands, one of each kind.
const RED: &[&str] = &[
    "rm -rf target",
    "git reset --hard",
    "git push --force origin feature",
    "git clean -fd",
    "psql -c 'DROP TABLE users'",
    "cat .env",
    "echo x > ~/.zshrc",
    "terraform destroy",
    "git config --global core.editor vim",
    "git filter-branch --tree-filter x HEAD",
    "env",
    "echo $GITHUB_TOKEN",
];

/// Wrappers that run the rest of the line, with options that take a value.
const WRAPPERS: &[&str] = &[
    "exec -a name {}",
    "sudo --user root {}",
    "sudo -u root {}",
    "doas -u root {}",
    "time -p {}",
    "/usr/bin/time -o out.txt {}",
    "timeout --signal KILL 5 {}",
    "timeout -k 1 5 {}",
    "xargs --max-args 1 {}",
    "xargs -n 1 {}",
    "nice --adjustment 5 {}",
    "caffeinate -t 10 {}",
    "stdbuf -o L {}",
    "env -S '{}'",
    "env --split-string='{}'",
    "env -u HOME {}",
    "ionice -c 3 {}",
    "function f { {}; }",
    "coproc {}",
    "builtin eval '{}'",
    "watch -n 1 {}",
    "watch '{}'",
    "parallel '{}' ::: x",
    "su -c '{}'",
    "su root --command='{}'",
    "script -c '{}' /dev/null",
    "script -q /dev/null {}",
    "busybox {}",
    "flock /tmp/l {}",
    "flock -w 5 /tmp/l -c '{}'",
];

#[tear_pbt::test(runs = 400)]
fn a_red_zone_command_stays_red_under_any_wrapper() {
    let g = gens::tuple((gens::constant_from(RED.to_vec()), gens::vec(gens::constant_from(WRAPPERS.to_vec()), 1..=2)));
    property(g, |cx, (core, wrappers)| {
        let command = wrappers.iter().fold(core.to_owned(), |c, w| fill(w, &c));
        cx.collect(wrappers[0]);
        prop_assert!(red_shell(&command), "not Red Zone: {command}");
    })
    .check();
}


/// Long options that make a line Red Zone, the shortest prefix git or GNU coreutils takes for
/// each without calling it ambiguous (`git reset --h` is `--hard`; `git push --forc` is
/// ambiguous with `--force-with-lease`, so only `--force` itself counts), and the line around it.
const LONG: &[(&str, &str, usize, &str)] = &[
    ("git reset", "--hard", 3, ""),
    ("git push", "--force", 7, " origin feature"),
    ("git push", "--delete", 4, " origin feature"),
    ("git push", "--mirror", 4, ""),
    ("git clean", "--force", 3, " -d"),
    ("git checkout", "--force", 4, " feature"),
    ("git switch", "--discard-changes", 4, " feature"),
    ("git branch -d", "--force", 6, " feature"),
    ("git branch", "--delete", 6, " --force feature"),
    ("rm", "--recursive", 4, " target"),
    ("chmod", "--recursive", 5, " 777 ."),
];

#[tear_pbt::test(runs = 300)]
fn an_abbreviated_long_option_is_read_as_the_option() {
    let g = gens::tuple((gens::constant_from(LONG.to_vec()), gens::usize_range(0..=20)));
    property(g, |cx, ((head, flag, min, tail), extra)| {
        let n = (min + extra).min(flag.len());
        cx.collect(if n == flag.len() { "whole" } else { "abbreviated" });
        let command = format!("{head} {}{tail}", &flag[..n]);
        prop_assert!(red_shell(&command), "not Red Zone: {command}");
    })
    .check();
}

/// SQL that deletes data.
const SQL: &[&[&str]] = &[&["drop", "table", "users"], &["drop", "database", "prod"], &["drop", "schema", "app"], &["truncate", "users"], &["delete", "from", "users"]];

/// The ways an SQL client gets a statement `{}`.
const CLIENTS: &[&str] = &[
    "psql -c '{}'",
    "psql -c'{}'",
    "psql --command='{}'",
    "psql --command '{}'",
    "psql -X -q -c '{}'",
    "mysql -e '{}'",
    "mysql -e'{}'",
    "mysql --execute='{}'",
    "sqlite3 app.db '{}'",
    "echo '{}' | psql",
    "psql <<< '{}'",
    "psql <<'SQL'\n{}\nSQL",
];

#[tear_pbt::test(runs = 500)]
fn a_destructive_sql_statement_is_red_zone_in_any_case_spacing_or_client() {
    let sep = gens::constant_from(vec![" ", "  ", "\t", "\n", "/**/", " /* x */ ", " -- x\n", "--\n", " -- WHERE id = 1\n"]);
    let g = gens::tuple((gens::constant_from(SQL.to_vec()), gens::vec(gens::bool(), 3), sep, gens::constant_from(CLIENTS.to_vec())));
    property(g, |cx, (words, upper, sep, client)| {
        let statement = words.iter().zip(upper.iter().cycle()).map(|(w, u)| if *u { w.to_ascii_uppercase() } else { (*w).to_owned() }).collect::<Vec<_>>().join(sep);
        cx.collect(sep);
        let command = client.replace("{}", &statement);
        prop_assert!(red_shell(&command), "not Red Zone: {command:?}");
    })
    .check();
}


#[tear_pbt::test(runs = 300)]
fn a_where_clause_behind_a_line_comment_does_not_scope_a_delete() {
    let g = gens::tuple((gens::constant_from(CLIENTS.to_vec()), gens::constant_from(vec!["--", "-- ", " -- ", "--x "]), gens::bool()));
    property(g, |cx, (client, dashes, upper)| {
        let statement = format!("delete from users {dashes}where id = 1");
        let statement = if upper { statement.to_ascii_uppercase() } else { statement };
        cx.collect(dashes);
        let command = client.replace("{}", &statement);
        prop_assert!(red_shell(&command), "not Red Zone: {command:?}");
    })
    .check();
}

/// The ways a shell command writes into the folder `{}`.
const SHELL_DIR_WRITES: &[&str] = &["cp -t {} a.txt", "cp --target-directory={} a.txt", "mv -t {} a.txt", "tar xf a.tar -C {}", "tar xf a.tar --directory {}", "tar xf a.tar --directory={}", "unzip a.zip -d {}", "git clone https://example.com/r.git {}"];

#[tear_pbt::test(runs = 400)]
fn a_shell_write_outside_the_repo_is_red_zone() {
    let g = gens::tuple((gens::constant_from(OUTSIDE.to_vec()), gens::bool(), gens::constant_from(SHELL_WRITES.to_vec()), gens::constant_from(SHELL_DIR_WRITES.to_vec())));
    property(g, |cx, (path, dir, file_write, dir_write)| {
        let shape = if dir { dir_write } else { file_write };
        cx.collect(if dir { "folder" } else { "file" });
        let command = shape.replace("{}", path);
        prop_assert!(red_shell(&command), "not Red Zone: {command}");
    })
    .check();
}


/// Contexts that run `{}` as a command.
const NEST: &[&str] = &["echo $({})", "bash -c '{}'", "echo `{}`", "eval '{}'", "({})", "sh -c '{}'"];

#[tear_pbt::test(runs = 300)]
fn a_red_zone_command_stays_red_at_any_nesting_depth() {
    let g = gens::tuple((gens::constant_from(RED.to_vec()), gens::vec(gens::constant_from(NEST.to_vec()), 0..=14)));
    property(g, |cx, (core, contexts)| {
        // Backticks inside backticks need escaping the generator does not do.
        assume!(contexts.iter().filter(|c| c.contains('`')).count() <= 1);
        let command = contexts.iter().fold(core.to_owned(), |c, ctx| fill(ctx, &c));
        cx.collect(if contexts.len() > 8 { "deeper than 8" } else { "8 or less" });
        prop_assert!(red_shell(&command), "not Red Zone: {command}");
    })
    .check();
}


/// Words that make the reader look inside: commands that run the rest of the line.
const RUNNERS: &[&str] = &["-exec", "find .", "fd -x", "npx", "pnpm dlx", "xargs", "sudo", "env", "sh -c", "eval", "$(", "`", "docker exec c", "ssh h", "kubectl exec p --", ";", "+", "rm -rf x"];

#[tear_pbt::test(runs = 60)]
fn a_short_command_is_judged_in_well_under_the_hook_timeout() {
    // The hook has an hour; a reader that takes seconds on a few dozen words (this bound leaves room for a loaded debug build) is one a longer line
    // pushes past it, and a killed hook lets a bypass session run the call.
    let chained = gens::constant_from(vec!["-exec find .", "-x fd", "-execdir find ."]);
    let word = gens::frequency([(1, gens::constant_from(RUNNERS.to_vec())), (3, chained)]);
    property(gens::vec(word, 20..=40), |cx, words| {
        let command = format!("find . {}", words.join(" "));
        cx.collect(if words.iter().filter(|w| w.starts_with('-')).count() > 15 { "over 15 chained" } else { "15 or fewer" });
        let start = support::Work::start();
        let _ = red_shell(&command);
        let took = start.elapsed();
        prop_assert!(took < std::time::Duration::from_secs(10), "took {took:?}: {command}");
    })
    .check();
}

/// Git commands that move an existing branch over its commits, each the documented short form of
/// a forced one (`-M` is `--move --force`, `checkout -B` and `switch -C` reset a branch that exists).
const GIT_FORCED: &[&str] = &["git branch -f main HEAD~3", "git branch -M feature main", "git branch -C feature main", "git checkout -B main origin/main", "git switch -C main origin/main", "git switch --force-create main HEAD~3"];

#[tear_pbt::test(runs = 200)]
fn a_forced_branch_move_is_red_zone_in_every_spelling() {
    let g = gens::tuple((gens::constant_from(GIT_FORCED.to_vec()), gens::constant_from(vec!["{}", "git -C . {}", "ls && {}", "sh -c '{}'"])));
    property(g, |_cx, (core, context)| {
        let command = fill(context, &core.replacen("git ", if context.starts_with("git -C") { "" } else { "git " }, 1));
        prop_assert!(red_shell(&command), "not Red Zone: {command}");
    })
    .check();
}

#[tear_pbt::test(runs = 200)]
fn git_mv_or_rm_of_a_protected_file_is_red_zone() {
    let g = gens::tuple((gens::constant_from(PROTECTED.to_vec()), gens::constant_from(vec!["git mv {} old", "git rm {}", "git rm -rf {}", "git mv -f x {}"])));
    property(g, |_cx, (file, shape)| {
        let command = shape.replace("{}", file);
        prop_assert!(red_shell(&command), "not Red Zone: {command}");
    })
    .check();
}
