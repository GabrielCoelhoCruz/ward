//! Snapshots of a repository's working tree that `git status`, `git log` and `git stash` never see,
//! and the undo that puts one back.
//!
//! A checkpoint is a commit under `refs/ward/checkpoints/<id>` whose tree is the working tree:
//! tracked edits, staged edits and untracked files that `.gitignore` does not exclude. It is built
//! in a throwaway index (`GIT_INDEX_FILE` in the temp folder), so the real index, `HEAD` and the
//! branch never move. The commit message carries the metadata as one JSON line.
//!
//! Linked worktrees share `refs/ward/checkpoints/*` through git's common dir, so each checkpoint
//! names the worktree that took it ([`Checkpoint::worktree`], its top folder). Everything that
//! picks a checkpoint without an id ([`list`], [`first_for_session`], [`restore`] with `None`),
//! the dedup and the retention see only the current worktree's; a checkpoint from before this
//! field belongs to no worktree and restores only by its id.

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::policy::{ToolKind, shell_command};

/// Where checkpoint refs live.
pub const REF_PREFIX: &str = "refs/ward/checkpoints/";

/// How many checkpoints [`create`] keeps for each worktree; older ones are pruned, except each
/// live session's starting checkpoints ([`prune`]). Removed worktrees keep this many between them.
pub const DEFAULT_KEEP: usize = 50;

/// The `tool` of the snapshot [`restore`] takes before it changes anything.
pub const UNDO_TOOL: &str = "ward-undo";

const UNDO_SUMMARY: &str = "pre-undo safety snapshot";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// `<created_ms>-<seq>`, the leaf of [`Checkpoint::ref_name`].
    pub id: String,
    pub ref_name: String,
    pub commit_oid: String,
    pub tree_oid: String,
    pub created_ms: u64,
    pub session: String,
    pub tool: String,
    /// A short label: the tool and its file paths or program name, never a command's arguments
    /// ([`label`]).
    pub summary: String,
    /// The top folder of the worktree that took it. `None` for a checkpoint written before ward
    /// recorded it: never picked without its id.
    pub worktree: Option<String>,
}

/// How the working tree differs from `HEAD`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffStats {
    /// `None` on a detached `HEAD`.
    pub branch: Option<String>,
    /// Tracked files that differ from `HEAD`, staged or not.
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    /// Files git does not track and `.gitignore` does not exclude.
    pub untracked: usize,
}

impl DiffStats {
    /// `+142 -38 · 4f`, then `· 2 new` for untracked files; `clean` when nothing differs.
    pub fn compact(&self) -> String {
        let mut parts = Vec::new();
        if self.files_changed > 0 {
            parts.push(format!("+{} -{} · {}f", self.insertions, self.deletions, self.files_changed));
        }
        if self.untracked > 0 {
            parts.push(format!("{} new", self.untracked));
        }
        if parts.is_empty() { "clean".to_owned() } else { parts.join(" · ") }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct RestoreResult {
    pub restored: Checkpoint,
    /// The working tree as it was just before the restore, so the restore can be undone too.
    /// `None` when that state already was the newest checkpoint.
    pub safety_checkpoint: Option<Checkpoint>,
    /// Files written or removed.
    pub files_restored: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckpointError {
    NotAGitRepo,
    NotFound(String),
    GitFailed(String),
    Io(String),
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckpointError::NotAGitRepo => f.write_str("not inside a git repository"),
            CheckpointError::NotFound(id) => write!(f, "no checkpoint {id}"),
            CheckpointError::GitFailed(why) => write!(f, "git failed: {why}"),
            CheckpointError::Io(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for CheckpointError {}

impl From<std::io::Error> for CheckpointError {
    fn from(e: std::io::Error) -> Self {
        CheckpointError::Io(e.to_string())
    }
}

type Result<T> = std::result::Result<T, CheckpointError>;

/// The top folder of the working tree that holds `cwd`.
pub fn repo_root(cwd: &Path) -> Result<PathBuf> {
    let out = git(cwd).args(["rev-parse", "--show-toplevel"]).output()?;
    if !out.status.success() {
        return Err(CheckpointError::NotAGitRepo);
    }
    let top = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if top.is_empty() {
        return Err(CheckpointError::NotAGitRepo);
    }
    Ok(plain(PathBuf::from(top).canonicalize()?))
}

/// Snapshots the working tree. `Ok(None)` when it is the same as the newest checkpoint.
pub fn create(cwd: &Path, session: &str, tool: &str, summary: &str, now_ms: u64) -> Result<Option<Checkpoint>> {
    let root = repo_root(cwd)?;
    let tree = snapshot_tree(&root)?;
    record(&root, &tree, session, tool, summary, now_ms)
}

/// What a checkpoint taken before `tool_name` runs says about the call: the tool, then the file
/// paths an edit names, or a shell command's program name alone (`Bash: curl`), so no argument,
/// token or file content lands in git. Just the tool when neither can be told safely.
pub fn label(tool_name: &str, tool_input: &Value) -> String {
    let what = match ToolKind::of(tool_name) {
        ToolKind::Shell => shell_command(tool_input).and_then(|c| program(&c)),
        ToolKind::Edit => {
            let arg = |k: &str| tool_input.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
            ["file_path", "notebook_path", "path"].into_iter().find_map(arg).or_else(|| {
                let patch = ["command", "input", "patch"].into_iter().find_map(|k| tool_input.get(k).and_then(Value::as_str))?;
                Some(crate::pre_tool::patch_files(patch).join(", ")).filter(|f| !f.is_empty())
            })
        }
        ToolKind::Read | ToolKind::Web | ToolKind::Todo | ToolKind::Other => None,
    };
    match what {
        Some(what) => format!("{tool_name}: {what}"),
        None => tool_name.to_owned(),
    }
}

/// The program a shell command runs first, past `VAR=value` prefixes and without its folder.
/// `None` when that word is anything but a plain name.
fn program(command: &str) -> Option<String> {
    let word = command.split_whitespace().find(|w| !w.contains('='))?;
    let name = word.rsplit('/').next()?;
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))).then(|| name.to_owned())
}

/// Up to `limit` of this worktree's checkpoints, newest first.
pub fn list(cwd: &Path, limit: usize) -> Result<Vec<Checkpoint>> {
    let mut mine = mine(&repo_root(cwd)?)?;
    mine.truncate(limit);
    Ok(mine)
}

/// A unified diff from checkpoint `id` to the working tree as it is now, untracked files included.
pub fn diff_against_worktree(cwd: &Path, id: &str) -> Result<String> {
    let root = repo_root(cwd)?;
    let cp = find(&root, id)?;
    let now = snapshot_tree(&root)?;
    let out = run(git(&root).args(["diff", "--no-color", "--no-ext-diff", &cp.tree_oid, &now]))?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The first checkpoint ward took for `session` in this worktree at or after `since_ms`: the work
/// tree before that session's first change in the span, which a row's Undo puts back. An undo's
/// safety snapshot belongs to no session. `None` when the session has none.
pub fn first_for_session(cwd: &Path, session: &str, since_ms: u64) -> Result<Option<Checkpoint>> {
    let mine = mine(&repo_root(cwd)?)?;
    Ok(mine.into_iter().rev().find(|c| c.session == session && c.tool != UNDO_TOOL && c.created_ms >= since_ms))
}

/// How the working tree differs from checkpoint `id`: what restoring it would roll back. New
/// files count as changed files. Reads only.
pub fn stats_since(cwd: &Path, id: &str) -> Result<DiffStats> {
    let root = repo_root(cwd)?;
    let cp = find(&root, id)?;
    let now = snapshot_tree(&root)?;
    let mut stats = DiffStats { branch: branch(&root)?, ..DiffStats::default() };
    add_numstat(&mut stats, &run(git(&root).args(["diff", "--numstat", "--no-color", "--no-ext-diff", &cp.tree_oid, &now]))?);
    Ok(stats)
}

/// Puts checkpoint `id` (any worktree's) or else this worktree's newest one not taken by an undo
/// back into the working tree:
/// its files are written, and files it did not have are removed, but ignored files stay. `HEAD`,
/// the branch and the index do not move, so what the user staged stays staged. The state it
/// replaces is checkpointed first.
pub fn restore(cwd: &Path, id: Option<&str>, now_ms: u64) -> Result<RestoreResult> {
    let root = repo_root(cwd)?;
    let target = match id {
        Some(id) => find(&root, id)?,
        None => {
            let mine = mine(&root)?;
            mine.iter().find(|c| c.tool != UNDO_TOOL).or(mine.first()).cloned().ok_or_else(|| CheckpointError::NotFound("in this worktree".into()))?
        }
    };
    let current = snapshot_tree(&root)?;
    let safety_checkpoint = record(&root, &current, "ward", UNDO_TOOL, UNDO_SUMMARY, now_ms)?;

    let changes = changed_paths(&root, &current, &target.tree_oid)?;
    for path in changes.iter().filter(|c| c.removed).map(|c| &c.path) {
        remove_with_empty_parents(&root, path)?;
    }
    let written: Vec<&str> = changes.iter().filter(|c| !c.removed).map(|c| c.path.as_str()).collect();
    if !written.is_empty() {
        let index = TempIndex::new();
        run(git(&root).env("GIT_INDEX_FILE", &index.0).args(["read-tree", &target.tree_oid]))?;
        let paths: Vec<u8> = written.iter().flat_map(|p| p.bytes().chain([0])).collect();
        run_with_input(git(&root).env("GIT_INDEX_FILE", &index.0).args(["checkout-index", "-f", "-z", "--stdin"]), &paths)?;
    }
    Ok(RestoreResult { restored: target, safety_checkpoint, files_restored: changes.len() })
}

/// Deletes all but this worktree's newest `keep` checkpoints, and says how many it deleted. A
/// live session (one with a checkpoint among those `keep`) also keeps its oldest checkpoint and
/// its latest run's first, the starts an Undo puts back. Other worktrees' checkpoints, and those
/// that name none, stay.
pub fn prune(cwd: &Path, keep: usize) -> Result<usize> {
    let root = repo_root(cwd)?;
    prune_mine(&root, &mine(&root)?, keep)
}

/// A session that takes no checkpoint for this long has ended a run; its next checkpoint starts
/// another.
const RUN_GAP_MS: u64 = 60 * 1000;

/// [`prune`] over `mine`, this worktree's checkpoints newest first. Each live session keeps its
/// oldest checkpoint and the start of its latest run (its first after a [`RUN_GAP_MS`] pause), so
/// both a whole-session and a this-run Undo still reach their start.
fn prune_mine(root: &Path, mine: &[Checkpoint], keep: usize) -> Result<usize> {
    let (kept, older) = mine.split_at(keep.min(mine.len()));
    let live: std::collections::BTreeSet<&str> = kept.iter().filter(|c| c.tool != UNDO_TOOL).map(|c| c.session.as_str()).collect();
    let mut stays = std::collections::BTreeSet::new();
    for session in live {
        // Oldest first.
        let theirs: Vec<&Checkpoint> = mine.iter().rev().filter(|c| c.session == session && c.tool != UNDO_TOOL).collect();
        let latest_run = theirs.windows(2).filter(|w| w[1].created_ms.saturating_sub(w[0].created_ms) >= RUN_GAP_MS).map(|w| w[1]).next_back();
        stays.extend(theirs.first().copied().into_iter().chain(latest_run).map(|c| c.id.as_str()));
    }
    let gone: Vec<Checkpoint> = older.iter().filter(|c| !stays.contains(c.id.as_str())).cloned().collect();
    delete(root, &gone)
}

/// Deletes all but the newest `keep` checkpoints of worktrees whose folder is gone, which no
/// worktree's own retention sees.
fn prune_orphans(root: &Path, all: &[Checkpoint], keep: usize) -> Result<usize> {
    let orphans: Vec<Checkpoint> = all.iter().filter(|c| c.worktree.as_deref().is_some_and(|w| !Path::new(w).is_dir())).cloned().collect();
    delete(root, orphans.get(keep..).unwrap_or_default())
}

/// How the working tree differs from `HEAD` (from nothing, before the first commit). Reads only.
pub fn diff_stats(cwd: &Path) -> Result<DiffStats> {
    let root = repo_root(cwd)?;
    let base = match head(&root)? {
        Some(head) => head,
        None => text(run_with_input(git(&root).args(["hash-object", "-t", "tree", "--stdin"]), b"")?),
    };
    let mut stats = DiffStats { branch: branch(&root)?, ..DiffStats::default() };
    add_numstat(&mut stats, &run(git(&root).args(["diff", "--numstat", "--no-color", "--no-ext-diff", &base]))?);
    let untracked = run(git(&root).args(["ls-files", "-z", "--others", "--exclude-standard"]))?;
    stats.untracked = untracked.stdout.split(|&b| b == 0).filter(|p| !p.is_empty()).count();
    Ok(stats)
}

/// `HEAD`'s branch, `None` on a detached `HEAD`.
fn branch(root: &Path) -> Result<Option<String>> {
    let out = git(root).args(["symbolic-ref", "-q", "--short", "HEAD"]).output()?;
    Ok(out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned()))
}

/// Adds `git diff --numstat`'s lines to `stats`.
fn add_numstat(stats: &mut DiffStats, numstat: &Output) {
    for line in String::from_utf8_lossy(&numstat.stdout).lines() {
        let mut fields = line.split('\t');
        // Binary files show `-` for both counts.
        stats.insertions += fields.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
        stats.deletions += fields.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
        stats.files_changed += 1;
    }
}

/// What a checkpoint commit's message stores; the rest comes from git.
#[derive(Serialize, Deserialize)]
struct Meta {
    created_ms: u64,
    session: String,
    tool: String,
    summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree: Option<String>,
}

/// A temp index file, removed with its lock file when dropped.
struct TempIndex(PathBuf);

impl TempIndex {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let name = format!("ward-index-{}-{nanos}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        Self(std::env::temp_dir().join(name))
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let mut lock = self.0.clone().into_os_string();
        lock.push(".lock");
        let _ = fs::remove_file(lock);
    }
}

/// The working tree as a tree object, written through a copy of the real index so the real one
/// is never touched and unchanged files are not hashed again.
fn snapshot_tree(root: &Path) -> Result<String> {
    let index = TempIndex::new();
    let real = root.join(text(run(git(root).args(["rev-parse", "--git-path", "index"]))?));
    if real.is_file() {
        fs::copy(&real, &index.0)?;
    }
    run(git(root).env("GIT_INDEX_FILE", &index.0).args(["add", "-A"]))?;
    Ok(text(run(git(root).env("GIT_INDEX_FILE", &index.0).arg("write-tree"))?))
}

/// Commits `tree` as a checkpoint on top of `HEAD`, unless this worktree's newest checkpoint has
/// that tree and was taken for the same session (an undo's safety snapshot: for any session), so
/// each session's run keeps its own starting point.
fn record(root: &Path, tree: &str, session: &str, tool: &str, summary: &str, now_ms: u64) -> Result<Option<Checkpoint>> {
    let existing = all(root)?;
    let worktree = worktree_name(root);
    let mine: Vec<Checkpoint> = existing.iter().filter(|c| c.worktree.as_deref() == Some(worktree.as_str())).cloned().collect();
    if mine.first().is_some_and(|c| c.tree_oid == tree && (tool == UNDO_TOOL || c.session == session)) {
        return Ok(None);
    }
    let id = (0u64..).map(|seq| format!("{now_ms}-{seq}")).find(|id| existing.iter().all(|c| &c.id != id)).unwrap_or_default();
    let meta = Meta { created_ms: now_ms, session: session.to_owned(), tool: tool.to_owned(), summary: summary.to_owned(), worktree: Some(worktree) };
    let json = serde_json::to_string(&meta).map_err(|e| CheckpointError::Io(e.to_string()))?;
    let subject = summary.lines().next().unwrap_or_default();
    let message = format!("ward checkpoint: {subject}\n\n{json}\n");

    let mut commit = git(root);
    commit.args(["commit-tree", "--no-gpg-sign", tree]);
    if let Some(head) = head(root)? {
        commit.args(["-p", &head]);
    }
    for (var, value) in [("GIT_AUTHOR_NAME", "ward"), ("GIT_AUTHOR_EMAIL", "ward@local"), ("GIT_COMMITTER_NAME", "ward"), ("GIT_COMMITTER_EMAIL", "ward@local")] {
        commit.env(var, value);
    }
    let commit_oid = text(run_with_input(&mut commit, message.as_bytes())?);
    let ref_name = format!("{REF_PREFIX}{id}");
    // The empty old value makes git refuse to overwrite a checkpoint another process just wrote.
    run(git(root).args(["update-ref", &ref_name, &commit_oid, ""]))?;

    let cp = Checkpoint { id, ref_name, commit_oid, tree_oid: tree.to_owned(), created_ms: now_ms, session: meta.session, tool: meta.tool, summary: meta.summary, worktree: meta.worktree };
    let mine: Vec<Checkpoint> = std::iter::once(cp.clone()).chain(mine).collect();
    prune_mine(root, &mine, DEFAULT_KEEP)?;
    prune_orphans(root, &existing, DEFAULT_KEEP)?;
    Ok(Some(cp))
}

/// How a checkpoint names the worktree at `root`.
fn worktree_name(root: &Path) -> String {
    root.to_string_lossy().into_owned()
}

/// This worktree's checkpoints, newest first.
fn mine(root: &Path) -> Result<Vec<Checkpoint>> {
    let worktree = worktree_name(root);
    Ok(all(root)?.into_iter().filter(|c| c.worktree.as_deref() == Some(worktree.as_str())).collect())
}

/// Every worktree's checkpoints, newest first. Refs whose message is not checkpoint metadata are
/// skipped.
fn all(root: &Path) -> Result<Vec<Checkpoint>> {
    let format = "--format=%(objectname)%00%(tree)%00%(refname)%00%(contents:body)%00";
    let out = run(git(root).args(["for-each-ref", format, REF_PREFIX]))?;
    let out = String::from_utf8_lossy(&out.stdout);
    let fields: Vec<&str> = out.split('\0').map(str::trim).collect();
    let mut all: Vec<Checkpoint> = fields
        .as_chunks::<4>()
        .0
        .iter()
        .filter_map(|[commit, tree, ref_name, body]| {
            let id = ref_name.strip_prefix(REF_PREFIX)?;
            let meta: Meta = serde_json::from_str(body).ok()?;
            Some(Checkpoint {
                id: id.to_owned(),
                ref_name: (*ref_name).to_owned(),
                commit_oid: (*commit).to_owned(),
                tree_oid: (*tree).to_owned(),
                created_ms: meta.created_ms,
                session: meta.session,
                tool: meta.tool,
                summary: meta.summary,
                worktree: meta.worktree,
            })
        })
        .collect();
    let seq = |c: &Checkpoint| c.id.rsplit_once('-').and_then(|(_, s)| s.parse::<u64>().ok()).unwrap_or(0);
    all.sort_by_key(|c| std::cmp::Reverse((c.created_ms, seq(c))));
    Ok(all)
}

fn find(root: &Path, id: &str) -> Result<Checkpoint> {
    all(root)?.into_iter().find(|c| c.id == id).ok_or_else(|| CheckpointError::NotFound(id.to_owned()))
}

fn delete(root: &Path, gone: &[Checkpoint]) -> Result<usize> {
    if gone.is_empty() {
        return Ok(0);
    }
    let script: String = gone.iter().map(|c| format!("delete {} {}\n", c.ref_name, c.commit_oid)).collect();
    run_with_input(git(root).args(["update-ref", "--stdin"]), script.as_bytes())?;
    Ok(gone.len())
}

/// A path that differs between two trees: `removed` when the second tree lacks it.
struct Change {
    path: String,
    removed: bool,
}

fn changed_paths(root: &Path, from: &str, to: &str) -> Result<Vec<Change>> {
    let out = run(git(root).args(["diff-tree", "-r", "-z", "--no-renames", "--name-status", from, to]))?;
    let out = String::from_utf8_lossy(&out.stdout);
    let fields: Vec<&str> = out.split('\0').collect();
    Ok(fields.as_chunks::<2>().0.iter().map(|[status, path]| Change { path: (*path).to_owned(), removed: *status == "D" }).collect())
}

/// Removes `rel` and then each parent folder left empty, up to `root`. A folder that still holds
/// an ignored file stays.
fn remove_with_empty_parents(root: &Path, rel: &str) -> Result<()> {
    let path = root.join(rel);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut dir = path.parent();
    while let Some(d) = dir.filter(|d| *d != root && d.starts_with(root)) {
        if fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
    Ok(())
}

/// `HEAD`'s commit, `None` before the first commit.
fn head(root: &Path) -> Result<Option<String>> {
    let out = git(root).args(["rev-parse", "-q", "--verify", "HEAD^{commit}"]).output()?;
    Ok(out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned()))
}

/// `git` in `dir`, deaf to any repository the calling process was pointed at, and without the
/// optional index lock so a poll never blocks the user's own git.
fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_PREFIX"] {
        cmd.env_remove(var);
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0").current_dir(dir).stdin(Stdio::null());
    cmd
}

fn run(cmd: &mut Command) -> Result<Output> {
    let out = cmd.output()?;
    checked(cmd, out)
}

fn run_with_input(cmd: &mut Command, input: &[u8]) -> Result<Output> {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // A write error means git exited early; its status and stderr say why.
    let _ = child.stdin.take().map(|mut stdin| stdin.write_all(input));
    let out = child.wait_with_output()?;
    checked(cmd, out)
}

fn checked(cmd: &Command, out: Output) -> Result<Output> {
    if out.status.success() {
        return Ok(out);
    }
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    Err(CheckpointError::GitFailed(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())))
}

fn text(out: Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// `path` without Windows' `\\?\` prefix, which `canonicalize` adds and git does not accept.
fn plain(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    if let Some(rest) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && !rest.starts_with("UNC")
    {
        return PathBuf::from(rest);
    }
    path
}
