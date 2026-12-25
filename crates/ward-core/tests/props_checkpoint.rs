//! Property tests (tear-pbt) for shadow checkpoints and undo, against real repositories in temp
//! folders. Random file operations (files, folders, symlinks, exec bits, odd names, staged and
//! ignored files, a file that turns into a folder) run before and after a checkpoint; then:
//! a checkpoint leaves git exactly as it was, an undo puts the checkpointed files back and keeps
//! the index and the ignored files (or, where it would lose one, changes nothing and names it),
//! and undoing the undo gives back the tree it replaced.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use tear_pbt::prelude::*;
use ward_core::checkpoint;

/// Paths the operations write; `a` and `a/inner` make a file turn into a folder and back.
const PATHS: [&str; 10] = ["a", "a/inner", "b.txt", "d/x", "d/e/z", "sp ace.txt", "ünï.txt", "-dash", "new\nline", "d"];
/// Paths `.gitignore` excludes (`*.log`, `ign/`), some inside folders that may become files.
const IGNORED: [&str; 4] = ["x.log", "d/q.log", "a/k.log", "ign/f"];
const CONTENTS: [&[u8]; 5] = [b"", b"one\n", b"two\r\nlines\r\n", b"\x00\x01\xffbin", b"three\n"];

#[derive(Clone, Debug)]
enum Op {
    Write { path: usize, content: usize, exec: bool },
    WriteIgnored { path: usize, content: usize },
    Symlink { path: usize, target: usize },
    Delete { path: usize },
    DeleteIgnored { path: usize },
    Stage { path: usize },
    StageAll,
    Commit,
    Detach,
    EmptyDir,
    /// `.gitignore` also excludes `b.txt` (or stops excluding it).
    IgnoreB(bool),
    /// `.gitattributes` with `* text=auto` (or none).
    TextAuto(bool),
}

/// Where a symlink points: in the repo, a missing file, or the folder outside the repo.
const TARGETS: [&str; 4] = ["b.txt", "missing", "d", "@outside"];

fn op() -> Gen<Op> {
    let path = || gens::usize_range(0..=PATHS.len() - 1);
    let ign = || gens::usize_range(0..=IGNORED.len() - 1);
    let content = || gens::usize_range(0..=CONTENTS.len() - 1);
    gens::frequency([
        (6, gens::tuple((path(), content(), gens::bool_with_prob(0.2))).map(|(path, content, exec)| Op::Write { path, content, exec })),
        (2, gens::tuple((ign(), content())).map(|(path, content)| Op::WriteIgnored { path, content })),
        (1, gens::tuple((path(), gens::usize_range(0..=TARGETS.len() - 1))).map(|(path, target)| Op::Symlink { path, target })),
        (3, path().map(|path| Op::Delete { path })),
        (1, ign().map(|path| Op::DeleteIgnored { path })),
        (2, path().map(|path| Op::Stage { path })),
        (1, gens::constant(Op::StageAll)),
        (1, gens::constant(Op::Commit)),
        (1, gens::constant(Op::Detach)),
        (1, gens::constant(Op::EmptyDir)),
        (1, gens::bool().map(Op::IgnoreB)),
        (1, gens::bool().map(Op::TextAuto)),
    ])
}

static NEXT: AtomicU64 = AtomicU64::new(0);

fn scratch(prefix: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn git_out(dir: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new("git");
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY"] {
        cmd.env_remove(var);
    }
    cmd.current_dir(dir).args(args).output().unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_out(dir, args);
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A repository and a folder beside it that nothing may write into; both removed on drop.
struct Sandbox {
    root: PathBuf,
    repo: PathBuf,
    outside: PathBuf,
}

impl Sandbox {
    fn new(commit: bool) -> Self {
        let root = scratch("ward-ckpt-prop");
        let (repo, outside) = (root.join("repo"), root.join("outside"));
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "outside\n").unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        for (key, value) in [("user.name", "Test"), ("user.email", "t@example.com"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")] {
            git(&repo, &["config", key, value]);
        }
        let sb = Self { root, repo, outside };
        sb.set_gitignore(false);
        if commit {
            fs::write(sb.repo.join("b.txt"), "base\n").unwrap();
            git(&sb.repo, &["add", "-A"]);
            git(&sb.repo, &["commit", "-q", "-m", "init"]);
        }
        sb
    }

    fn set_gitignore(&self, ignore_b: bool) {
        let extra = if ignore_b { "b.txt\n" } else { "" };
        fs::write(self.repo.join(".gitignore"), format!("*.log\nign/\n{extra}")).unwrap();
    }

    /// Removes whatever sits at `rel` or at a parent of it that is not a folder, so `rel` can be
    /// written. Never follows a symlink.
    fn clear_for(&self, rel: &str) {
        let mut cur = self.repo.clone();
        let parts: Vec<&str> = rel.split('/').collect();
        for (i, part) in parts.iter().enumerate() {
            cur.push(part);
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.is_dir() && i + 1 == parts.len() => fs::remove_dir_all(&cur).unwrap(),
                Ok(m) if !m.is_dir() => fs::remove_file(&cur).unwrap(),
                _ => {}
            }
        }
        fs::create_dir_all(self.repo.join(rel).parent().unwrap()).unwrap();
    }

    fn remove(&self, rel: &str) {
        let p = self.repo.join(rel);
        // A parent that is a symlink would make `p` reach outside; leave it.
        if Path::new(rel).ancestors().skip(1).any(|a| !a.as_os_str().is_empty() && fs::symlink_metadata(self.repo.join(a)).is_ok_and(|m| !m.is_dir())) {
            return;
        }
        match fs::symlink_metadata(&p) {
            Ok(m) if m.is_dir() => fs::remove_dir_all(&p).unwrap(),
            Ok(_) => fs::remove_file(&p).unwrap(),
            Err(_) => {}
        }
    }

    fn write(&self, rel: &str, content: &[u8], exec: bool) {
        self.clear_for(rel);
        let p = self.repo.join(rel);
        fs::write(&p, content).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 })).unwrap();
    }

    fn apply(&self, op: &Op) {
        match *op {
            Op::Write { path, content, exec } => self.write(PATHS[path], CONTENTS[content], exec),
            Op::WriteIgnored { path, content } => self.write(IGNORED[path], CONTENTS[content], false),
            Op::Symlink { path, target } => {
                self.clear_for(PATHS[path]);
                let target = if TARGETS[target] == "@outside" { self.outside.clone() } else { PathBuf::from(TARGETS[target]) };
                std::os::unix::fs::symlink(target, self.repo.join(PATHS[path])).unwrap();
            }
            Op::Delete { path } => self.remove(PATHS[path]),
            Op::DeleteIgnored { path } => self.remove(IGNORED[path]),
            Op::Stage { path } => {
                let _ = git_out(&self.repo, &["add", "-A", "--", PATHS[path]]);
            }
            Op::StageAll => {
                git(&self.repo, &["add", "-A"]);
            }
            Op::Commit => {
                git(&self.repo, &["commit", "-q", "--allow-empty", "--no-verify", "-m", "c"]);
            }
            Op::Detach => {
                let _ = git_out(&self.repo, &["checkout", "-q", "--detach"]);
            }
            Op::EmptyDir => {
                self.clear_for("empty/dir");
                fs::create_dir_all(self.repo.join("empty/dir")).unwrap();
            }
            Op::IgnoreB(on) => self.set_gitignore(on),
            Op::TextAuto(on) => {
                if on {
                    self.write(".gitattributes", b"* text=auto\n", false);
                } else {
                    self.remove(".gitattributes");
                }
            }
        }
    }

    /// Every file and symlink under the repo (not `.git`), with its bytes, exec bit or target.
    fn tree(&self) -> BTreeMap<String, Entry> {
        walk(&self.repo)
    }

    /// The tree split into what git sees (not ignored, or tracked) and the ignored rest.
    fn split(&self) -> (BTreeMap<String, Entry>, BTreeMap<String, Entry>) {
        self.split_by(&["check-ignore", "-z", "--stdin"])
    }

    /// The files the ignore rules match, tracked or not.
    fn matched_by_ignore_rules(&self) -> BTreeMap<String, Entry> {
        self.split_by(&["check-ignore", "--no-index", "-z", "--stdin"]).1
    }

    fn split_by(&self, check_ignore: &[&str]) -> (BTreeMap<String, Entry>, BTreeMap<String, Entry>) {
        let tree = self.tree();
        let input: Vec<u8> = tree.keys().flat_map(|k| k.bytes().chain([0])).collect();
        let ignored = {
            let mut child = Command::new("git")
                .current_dir(&self.repo)
                .args(check_ignore)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            child.stdin.take().unwrap().write_all(&input).unwrap();
            let out = child.wait_with_output().unwrap();
            String::from_utf8_lossy(&out.stdout).split('\0').filter(|s| !s.is_empty()).map(str::to_owned).collect::<Vec<_>>()
        };
        tree.into_iter().partition(|(k, _)| !ignored.contains(k))
    }

    /// What a user would look at to see whether git moved.
    fn git_state(&self) -> Vec<String> {
        let r = &self.repo;
        vec![
            git(r, &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--ignored"]),
            git(r, &["ls-files", "-s", "-z"]),
            git(r, &["log", "--exclude=refs/ward/*", "--all", "--format=%H %P %s"]),
            git(r, &["stash", "list"]),
            git(r, &["for-each-ref", "--exclude=refs/ward/", "--format=%(refname) %(objectname)"]),
            String::from_utf8_lossy(&git_out(r, &["symbolic-ref", "-q", "HEAD"]).stdout).into_owned(),
            String::from_utf8_lossy(&git_out(r, &["rev-parse", "-q", "--verify", "HEAD"]).stdout).into_owned(),
        ]
    }

    fn outside_untouched(&self) -> bool {
        walk(&self.outside).len() == 1 && fs::read(self.outside.join("keep.txt")).unwrap() == b"outside\n"
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    File { bytes: Vec<u8>, exec: bool },
    Link(PathBuf),
}

fn walk(dir: &Path) -> BTreeMap<String, Entry> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((path, rel)) = stack.pop() {
        for e in fs::read_dir(&path).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            if rel.is_empty() && name == ".git" {
                continue;
            }
            let rel = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            let m = fs::symlink_metadata(e.path()).unwrap();
            if m.file_type().is_symlink() {
                out.insert(rel, Entry::Link(fs::read_link(e.path()).unwrap()));
            } else if m.is_dir() {
                stack.push((e.path(), rel));
            } else {
                out.insert(rel, Entry::File { bytes: fs::read(e.path()).unwrap(), exec: m.permissions().mode() & 0o111 != 0 });
            }
        }
    }
    out
}

fn ops(max: usize) -> Gen<Vec<Op>> {
    gens::vec(op(), 0..=max)
}

#[tear_pbt::test(runs = 50)]
fn a_checkpoint_leaves_git_and_the_files_exactly_as_they_were() {
    property((gens::bool(), ops(10)), |cx, (commit, before)| {
        let sb = Sandbox::new(commit);
        before.iter().for_each(|op| sb.apply(op));
        cx.collect(if commit { "born" } else { "unborn" });
        let (state, tree) = (sb.git_state(), sb.tree());
        let cp = checkpoint::create(&sb.repo, "s", "Bash", "prop", 1_000);
        prop_assert!(cp.is_ok(), "create failed: {cp:?}");
        prop_assert_eq!(sb.git_state(), state);
        prop_assert_eq!(sb.tree(), tree);
        prop_assert!(sb.outside_untouched());
    })
    .total_generation_timeout_ms(Some(600_000))
    .slow_case_ms(None)
    .check();
}

#[tear_pbt::test(runs = 50)]
fn undo_restores_the_checkpoint_keeps_the_index_and_ignored_files_and_can_be_undone() {
    property((gens::bool(), ops(8), ops(8)), |cx, (commit, before, after)| {
        let sb = Sandbox::new(commit);
        before.iter().for_each(|op| sb.apply(op));
        let (seen_at_cp, ignored_at_cp) = sb.split();
        let cp = checkpoint::create(&sb.repo, "s", "Bash", "prop", 1_000).expect("create").expect("first checkpoint is new");

        after.iter().for_each(|op| sb.apply(op));
        let pre_undo_tree = sb.tree();
        let (_, ignored_pre) = sb.split();
        let index_pre = git(&sb.repo, &["ls-files", "-s", "-z"]);
        let state_pre = sb.git_state()[1..].to_vec();
        cx.collect(if pre_undo_tree == sb.tree() && seen_at_cp == sb.split().0 { "no change" } else { "changed" });

        let refs_pre = git(&sb.repo, &["for-each-ref", "refs/ward/"]);
        let res = checkpoint::restore(&sb.repo, Some(&cp.id), 2_000);
        // An undo that would lose content no checkpoint holds changes nothing and names it.
        if let Err(checkpoint::CheckpointError::Unsafe { paths, .. }) = &res {
            cx.collect("refused");
            prop_assert!(!paths.is_empty());
            for path in paths {
                let holds_ignored = ignored_pre.keys().any(|p| p == path || p.starts_with(&format!("{path}/")));
                prop_assert!(holds_ignored, "{path:?} is named, but holds nothing ignored: {res:?}");
            }
            prop_assert_eq!(sb.tree(), pre_undo_tree, "a refused undo changes no file");
            prop_assert_eq!(git(&sb.repo, &["ls-files", "-s", "-z"]), index_pre);
            prop_assert_eq!(sb.git_state()[1..].to_vec(), state_pre);
            prop_assert_eq!(git(&sb.repo, &["for-each-ref", "refs/ward/"]), refs_pre, "and saves nothing");
            return;
        }
        prop_assert!(res.is_ok(), "restore failed: {res:?}");
        let res = res.unwrap();
        let ignored_now = sb.matched_by_ignore_rules();
        let now = sb.tree();
        for (path, entry) in &seen_at_cp {
            prop_assert_eq!(now.get(path), Some(entry), "{path:?} is back as the checkpoint saved it");
        }
        // A file ignored before the undo, or under the rules the undo puts back, stays as it was.
        for (path, entry) in pre_undo_tree.iter().filter(|(p, _)| !seen_at_cp.contains_key(*p)) {
            let ignored = ignored_pre.contains_key(path) || ignored_now.contains_key(path) || ignored_at_cp.contains_key(path);
            if ignored {
                prop_assert_eq!(now.get(path), Some(entry), "ignored {path:?} stays");
            }
        }
        // Anything else the checkpoint did not have is gone.
        for path in now.keys().filter(|p| !seen_at_cp.contains_key(*p)) {
            prop_assert!(ignored_pre.contains_key(path) || ignored_now.contains_key(path), "{path:?} is new since the checkpoint but stays");
        }
        prop_assert_eq!(git(&sb.repo, &["ls-files", "-s", "-z"]), index_pre, "the index is untouched");
        prop_assert_eq!(sb.git_state()[1..].to_vec(), state_pre, "log, stash, refs and HEAD are untouched");
        prop_assert!(sb.outside_untouched());

        // Undoing the undo gives back the whole tree it replaced, ignored files too. A file the first
        // undo brought back stays when the rules before or after this undo ignore it: an undo deletes
        // no ignored file.
        if let Some(safety) = res.safety_checkpoint {
            let (between, (_, ignored_between)) = (sb.tree(), sb.split());
            let back = checkpoint::restore(&sb.repo, Some(&safety.id), 3_000);
            // It refuses to write over a file the first undo brought back that is ignored now.
            if let Err(checkpoint::CheckpointError::Unsafe { paths, .. }) = &back {
                cx.collect("undo of undo refused");
                prop_assert!(!paths.is_empty() && paths.iter().all(|p| ignored_between.contains_key(p) && seen_at_cp.contains_key(p)), "{back:?}");
                prop_assert_eq!(sb.tree(), between, "a refused undo changes no file");
                return;
            }
            prop_assert!(back.is_ok(), "undo of undo failed: {back:?}");
            let ignored_back = sb.matched_by_ignore_rules();
            let mut tree = sb.tree();
            tree.retain(|path, entry| pre_undo_tree.contains_key(path) || !(ignored_now.contains_key(path) || ignored_back.contains_key(path)) || seen_at_cp.get(path) != Some(entry));
            prop_assert_eq!(tree, pre_undo_tree, "undoing the undo");
            prop_assert!(sb.outside_untouched());
        }
    })
    .total_generation_timeout_ms(Some(600_000))
    .slow_case_ms(None)
    .check();
}

/// Hooks for parallel tool calls run at once: every one of them gets its own checkpoint, and
/// `list` shows them all, newest first, with no id twice.
#[tear_pbt::test(runs = 12)]
fn checkpoints_taken_at_once_all_survive_with_unique_ids() {
    property((gens::usize_range(2..=6), gens::bool(), gens::bool()), |cx, (threads, same_ms, many)| {
        let sb = Sandbox::new(true);
        // With `many`, the history is near the cap, so each create also prunes.
        let existing = if many { checkpoint::DEFAULT_KEEP - 2 } else { 0 };
        for i in 0..existing {
            fs::write(sb.repo.join("b.txt"), format!("{i}\n")).unwrap();
            checkpoint::create(&sb.repo, "s", "Bash", "seed", i as u64).unwrap().unwrap();
        }
        fs::write(sb.repo.join("b.txt"), "concurrent\n").unwrap();
        cx.collect(if same_ms { "same ms" } else { "distinct ms" });
        let results: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..threads)
                .map(|t| {
                    let repo = sb.repo.clone();
                    s.spawn(move || checkpoint::create(&repo, &format!("s{t}"), "Edit", "parallel", if same_ms { 10_000 } else { 10_000 + t as u64 }))
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for r in &results {
            prop_assert!(r.is_ok(), "a parallel create failed: {r:?}");
        }
        let made: Vec<_> = results.into_iter().filter_map(|r| r.ok().flatten()).collect();
        prop_assert!(!made.is_empty());
        let list = checkpoint::list(&sb.repo, 1_000).unwrap();
        let mut ids: Vec<&str> = list.iter().map(|c| c.id.as_str()).collect();
        let n = ids.len();
        ids.dedup();
        prop_assert_eq!(ids.len(), n, "no id twice");
        prop_assert!(list.windows(2).all(|w| w[0].created_ms >= w[1].created_ms), "newest first");
        // Each create prunes by what it saw, so parallel ones may leave a few over the cap.
        prop_assert!(n <= checkpoint::DEFAULT_KEEP + threads);
        prop_assert!(made.iter().all(|c| list.contains(c)), "every checkpoint a create returned is listed");
    })
    .total_generation_timeout_ms(Some(600_000))
    .slow_case_ms(None)
    .check();
}

/// Commands that carry a credential where `{}` stands, as an agent would run them.
const CREDENTIAL_TEMPLATES: [&str; 21] = [
    "shell: curl -u {}: https://api.stripe.example",
    "shell: curl -H 'token: {}' https://x.example",
    "shell: curl -H \"PRIVATE-TOKEN: {}\" https://gitlab.example",
    "shell: curl -u deploy:{} https://api.example.com",
    "shell: curl --user=deploy:{} https://api.example.com",
    "shell: git remote add o https://deploy:{}@git.example.com/r.git",
    "shell: git clone https://{}@github.com/o/r.git",
    "shell: curl -H \"Authorization: Bearer {}\" https://x.example",
    "shell: curl -H 'authorization:token {}' https://x.example",
    "shell: curl -H \"X-API-Key:{}\" https://x.example",
    "shell: curl -H 'X-Auth-Token: {}' https://x.example",
    "shell: mysql -h db -uadmin -p{} shop",
    "shell: mysqladmin -p\"{}\" status",
    "shell: pg_dump --password={} shop",
    "shell: PGPASSWORD={} psql -h db",
    "shell: cd app && NPM_TOKEN={} npm publish",
    "shell: export DB_PASSWORD='{}'; ./run",
    "shell: env SLACK_SECRET={} STRIPE_API_KEY={} node x.js",
    "shell: curl -d '{\"username\":\"u\",\"password\":\"{}\"}' https://x.example",
    "shell: http POST x.example access_token:={} '{\"api_key\": \"{}\"}'",
    "shell: terraform apply -var token={} --token {}",
];

/// The summary a checkpoint persists never holds a credential the command carried.
#[tear_pbt::test(runs = 2000)]
fn a_persisted_summary_never_holds_the_credential_its_command_carried() {
    // Letters and digits, and the `+,-.=_` of base64 and token formats (a `/` in a URL's
    // password would end it, so a real one is percent-encoded).
    let char = gens::frequency([(8, gens::char_from(Charset::Alphanumeric)), (1, gens::char_range('+'..='.')), (1, gens::char_range('='..='=')), (1, gens::char_range('_'..='_'))]);
    let secret = gens::string_of(char, 6..=24).filter(|s| s.chars().any(|c| c.is_ascii_alphanumeric()));
    property((gens::usize_range(0..=CREDENTIAL_TEMPLATES.len() - 1), secret), |cx, (t, secret)| {
        let template = CREDENTIAL_TEMPLATES[t];
        cx.collect(template.split_whitespace().nth(1).unwrap_or_default());
        if template.contains(secret.as_str()) {
            return;
        }
        let command = template.replace("{}", &secret);
        let shown = checkpoint::redact(&command);
        prop_assert!(!shown.contains(secret.as_str()), "{command:?} persisted as {shown:?}");
    })
    .check();
}
