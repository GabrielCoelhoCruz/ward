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
//!
//! What a checkpoint cannot hold byte for byte it leaves out and names in
//! [`Checkpoint::uncovered`]: a nested git repository, for one, would be saved as a bare commit
//! pointer with none of its files. An undo leaves such paths alone, and refuses to run where it
//! would have to change one.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, Scope, ScopedJoinHandle};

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

/// The `tool` of a checkpoint the user asks for (`ward checkpoint`).
pub const MANUAL_TOOL: &str = "manual";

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
    /// Paths the checkpoint does not hold, so an undo leaves them as they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncovered: Vec<Uncovered>,
    /// `false` for a checkpoint by an older ward, which may hold a file as git had stored it, with
    /// other line endings than on disk.
    #[serde(default)]
    pub exact: bool,
}

/// A path a checkpoint cannot hold byte for byte, and why.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Uncovered {
    pub path: String,
    /// Plain words, e.g. `nested git repository`.
    pub why: String,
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
    /// Paths neither checkpoint holds (nested repositories, for one); the undo left them alone.
    pub uncovered: Vec<Uncovered>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckpointError {
    NotAGitRepo,
    NotFound(String),
    GitFailed(String),
    Io(String),
    /// The undo would lose or misstate what is at `paths`, so it changed nothing.
    Unsafe { why: String, paths: Vec<String> },
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckpointError::NotAGitRepo => f.write_str("not inside a git repository"),
            CheckpointError::NotFound(id) => write!(f, "no checkpoint {id}"),
            CheckpointError::GitFailed(why) => write!(f, "git failed: {why}"),
            CheckpointError::Io(why) => write!(f, "{why}"),
            CheckpointError::Unsafe { why, paths } => write!(f, "Undo unavailable until safe: {why}: {}. Nothing was changed.", paths.join(", ")),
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
    let top = line(&out);
    if top.is_empty() {
        return Err(CheckpointError::NotAGitRepo);
    }
    Ok(plain(PathBuf::from(top).canonicalize()?))
}

/// Snapshots the working tree. `Ok(None)` when it is the same as the newest checkpoint.
pub fn create(cwd: &Path, session: &str, tool: &str, summary: &str, now_ms: u64) -> Result<Option<Checkpoint>> {
    let root = repo_root(cwd)?;
    let snap = snapshot(&root)?;
    record(&root, &snap, session, tool, summary, now_ms)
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
    let now = snapshot(&root)?.tree;
    let out = run(raw(&root)?.args(["diff", "--no-color", "--no-ext-diff", "--no-textconv", &cp.tree_oid, &now]))?;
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
    let now = snapshot(&root)?.tree;
    let mut stats = DiffStats { branch: branch(&root)?, ..DiffStats::default() };
    add_numstat(&mut stats, &run(raw(&root)?.args(["diff", "--numstat", "--no-color", "--no-ext-diff", "--no-textconv", &cp.tree_oid, &now]))?);
    Ok(stats)
}

/// Puts checkpoint `id` (any worktree's) or else this worktree's newest one not taken by an undo
/// back into the working tree:
/// its files are written, and files it did not have are removed, but ignored files stay. `HEAD`,
/// the branch and the index do not move, so what the user staged stays staged. The state it
/// replaces is checkpointed first. Paths neither checkpoint holds stay as they are; where the undo
/// would have to change one, it changes nothing and says which ([`CheckpointError::Unsafe`]).
pub fn restore(cwd: &Path, id: Option<&str>, now_ms: u64) -> Result<RestoreResult> {
    let root = repo_root(cwd)?;
    let target = match id {
        Some(id) => find(&root, id)?,
        None => {
            let mine = mine(&root)?;
            mine.iter().find(|c| c.tool != UNDO_TOOL).or(mine.first()).cloned().ok_or_else(|| CheckpointError::NotFound("in this worktree".into()))?
        }
    };
    let current = snapshot(&root)?;
    let mut changes = changed_paths(&root, &current.tree, &target.tree_oid)?;
    if !target.exact {
        // An untouched file differs only because the checkpoint holds the form git had stored.
        let as_stored = untouched(&root)?;
        changes.retain(|c| as_stored.get(&c.path) != Some(&(c.mode.clone(), c.oid.clone())));
    }
    preflight(&root, &target, &current, &changes)?;
    let safety_checkpoint = record(&root, &current, "ward", UNDO_TOOL, UNDO_SUMMARY, now_ms)?;
    let (removed, written): (Vec<&Change>, Vec<&Change>) = changes.iter().partition(|c| c.removed);
    if !written.is_empty() {
        let index = TempIndex::new();
        run(git(&root).env("GIT_INDEX_FILE", &index.0).args(["read-tree", &target.tree_oid]))?;
        let paths: Vec<u8> = written.iter().flat_map(|c| c.path.bytes().chain([0])).collect();
        run_with_input(raw(&root)?.env("GIT_INDEX_FILE", &index.0).args(["checkout-index", "-f", "-z", "--stdin"]), &paths)?;
    }
    // Writing a path may have replaced a folder or link on the way to a removed path; such a
    // path is gone already, and following the link could reach outside the repo.
    let removed: Vec<&Change> = removed.into_iter().filter(|c| in_real_folders(&root, &c.path)).collect();
    // A file the checkpoint's ignore rules match may have been there, unseen, when it was taken: it
    // stays, like every other ignored file. An ignore file new since then goes first, outer folders
    // before inner ones, so its rules keep nothing.
    let depth = |c: &Change| c.path.matches('/').count();
    let (mut rules, rest): (Vec<&Change>, Vec<&Change>) = removed.into_iter().partition(|c| Path::new(&c.path).file_name().is_some_and(|n| n == ".gitignore"));
    rules.sort_by_key(|c| depth(c));
    let mut removed = 0;
    for changes in rules.chunk_by(|a, b| depth(a) == depth(b)).chain([rest.as_slice()]) {
        removed += remove_unless_ignored(&root, changes)?;
    }
    let uncovered = merged(&target.uncovered, &current.uncovered);
    Ok(RestoreResult { restored: target, safety_checkpoint, files_restored: written.len() + removed, uncovered })
}

/// Checks the whole undo before it changes anything. Refuses one that would put an empty folder
/// where a nested repository was, change files inside one, or overwrite or delete (as a file in
/// the way, or inside a folder in the way) anything the safety checkpoint does not hold.
fn preflight(root: &Path, target: &Checkpoint, current: &Snapshot, changes: &[Change]) -> Result<()> {
    let pointers: Vec<String> = changes.iter().filter(|c| c.gitlink).map(|c| c.path.clone()).collect();
    if !pointers.is_empty() {
        let why = format!("checkpoint {} saved each nested git repository here only as a commit pointer, not its files, so undo cannot put them back", target.id);
        return Err(CheckpointError::Unsafe { why, paths: pointers });
    }
    let nested: Vec<String> = current
        .uncovered
        .iter()
        .filter(|u| u.why == NESTED_REPO && changes.iter().any(|c| !c.removed && under(&c.path, &u.path)))
        .map(|u| u.path.clone())
        .collect();
    if !nested.is_empty() {
        let why = "undo would write into these nested git repositories, which no checkpoint can hold, so the undo could not itself be undone";
        return Err(CheckpointError::Unsafe { why: why.to_owned(), paths: nested });
    }
    let info = git_path(root, "info/attributes")?;
    if sets_attributes(&root.join(&info)) {
        let written: Vec<String> = changes.iter().filter(|c| !c.removed).map(|c| c.path.clone()).collect();
        let changed = transformed(root, &written)?;
        if !changed.is_empty() {
            let mut attrs: Vec<&str> = changed.iter().map(|(_, a)| a.as_str()).collect();
            attrs.sort_unstable();
            attrs.dedup();
            let why = format!("{info} sets {} for these files, which would change their bytes on the way out (and run any filter), so undo cannot put back what the checkpoint saved; remove those lines to undo", attrs.join(", "));
            return Err(CheckpointError::Unsafe { why, paths: changed.into_iter().map(|(p, _)| p).collect() });
        }
    }
    let listed = run(git(root).args(["ls-tree", "-r", "-z", "--name-only", &current.tree]))?;
    let saved: HashSet<&[u8]> = listed.stdout.split(|&b| b == 0).filter(|p| !p.is_empty()).collect();
    let mut lost = BTreeSet::new();
    for change in changes.iter().filter(|c| !c.removed) {
        for p in in_the_way(root, &change.path).into_iter().filter(|p| !saved.contains(p.as_bytes())) {
            // Writing a file over the same bytes and mode loses nothing.
            if p != change.path || !already_there(root, change)? {
                lost.insert(p);
            }
        }
    }
    if !lost.is_empty() {
        let why = "undo would overwrite or delete these, and no checkpoint holds them (ignored files, or files inside a folder in the way); move them out of the way first";
        return Err(CheckpointError::Unsafe { why: why.to_owned(), paths: lost.into_iter().collect() });
    }
    Ok(())
}

/// What writing the file `rel` would replace: a file or link at a parent (where git puts a
/// folder), or what is at `rel` itself, every file and link inside it when it is a folder.
/// Never follows a link.
fn in_the_way(root: &Path, rel: &str) -> Vec<String> {
    let mut at = String::new();
    for part in rel.split('/') {
        if !at.is_empty() {
            at.push('/');
        }
        at.push_str(part);
        match fs::symlink_metadata(root.join(&at)) {
            Err(_) => return Vec::new(),
            Ok(m) if m.is_dir() && at != rel => continue,
            Ok(m) if m.is_dir() => break,
            Ok(_) => return vec![at],
        }
    }
    let mut found = Vec::new();
    let mut stack = vec![at];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(root.join(&dir)).into_iter().flatten().flatten() {
            let path = format!("{dir}/{}", entry.file_name().to_string_lossy());
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(path),
                _ => found.push(path),
            }
        }
    }
    found
}

/// Whether the file or link at `change.path` already is what the undo would write there.
fn already_there(root: &Path, change: &Change) -> Result<bool> {
    let path = root.join(&change.path);
    let Ok(meta) = fs::symlink_metadata(&path) else { return Ok(false) };
    let (mode, bytes) = if meta.file_type().is_symlink() {
        ("120000", fs::read_link(&path)?.into_os_string().into_encoded_bytes())
    } else if meta.is_file() {
        (if executable(&meta) { "100755" } else { "100644" }, fs::read(&path)?)
    } else {
        return Ok(false);
    };
    if mode != change.mode {
        return Ok(false);
    }
    Ok(text(run_with_input(git(root).args(["hash-object", "--no-filters", "--stdin"]), &bytes)?) == change.oid)
}

#[cfg(unix)]
fn executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn executable(_: &fs::Metadata) -> bool {
    false
}

/// Whether `path` is `top` or inside it.
fn under(path: &str, top: &str) -> bool {
    path == top || path.strip_prefix(top).is_some_and(|rest| rest.starts_with('/'))
}

/// `a` and `b` by path, each path once, sorted.
fn merged(a: &[Uncovered], b: &[Uncovered]) -> Vec<Uncovered> {
    let mut all: Vec<Uncovered> = a.iter().chain(b).cloned().collect();
    all.sort_by(|x, y| x.path.cmp(&y.path));
    all.dedup_by(|x, y| x.path == y.path);
    all
}

/// Deletes all but this worktree's newest `keep` checkpoints, and says how many it deleted. A
/// live session (one with a checkpoint among those `keep`) also keeps its oldest checkpoint and
/// the first of each of its latest runs, the starts an Undo puts back. Other worktrees' checkpoints, and those
/// that name none, stay.
pub fn prune(cwd: &Path, keep: usize) -> Result<usize> {
    let root = repo_root(cwd)?;
    prune_mine(&root, &mine(&root)?, keep)
}

/// A session that takes no checkpoint for this long may have ended a run; its next checkpoint may
/// start another. It may also have waited for a build, so every such start is kept.
const RUN_GAP_MS: u64 = 60 * 1000;

/// How many such starts a session keeps, newest first.
const STARTS_KEPT: usize = 200;

/// [`prune`] over `mine`, this worktree's checkpoints newest first. Each live session keeps its
/// oldest checkpoint and its first after each [`RUN_GAP_MS`] pause, up to [`STARTS_KEPT`], so both a
/// whole-session and a this-run Undo still reach their start.
fn prune_mine(root: &Path, mine: &[Checkpoint], keep: usize) -> Result<usize> {
    let (kept, older) = mine.split_at(keep.min(mine.len()));
    let live: std::collections::BTreeSet<&str> = kept.iter().filter(|c| c.tool != UNDO_TOOL).map(|c| c.session.as_str()).collect();
    let mut stays = std::collections::BTreeSet::new();
    for session in live {
        // Oldest first.
        let theirs: Vec<&Checkpoint> = mine.iter().rev().filter(|c| c.session == session && c.tool != UNDO_TOOL).collect();
        let starts = theirs.windows(2).rev().filter(|w| w[1].created_ms.saturating_sub(w[0].created_ms) >= RUN_GAP_MS).map(|w| w[1]).take(STARTS_KEPT);
        stays.extend(theirs.first().copied().into_iter().chain(starts).map(|c| c.id.as_str()));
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
        None => empty_tree(&root)?,
    };
    let mut stats = DiffStats { branch: branch(&root)?, ..DiffStats::default() };
    add_numstat(&mut stats, &run(raw(&root)?.args(["diff", "--numstat", "--no-color", "--no-ext-diff", "--no-textconv", &base]))?);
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    uncovered: Vec<Uncovered>,
    #[serde(default)]
    exact: bool,
}

/// The working tree as a tree object, and what it leaves out.
struct Snapshot {
    tree: String,
    uncovered: Vec<Uncovered>,
    /// What [`record`] needs of the repository, read while the snapshot was taken: every worktree's
    /// checkpoints and `HEAD`'s commit.
    checkpoints: Vec<Checkpoint>,
    head: Option<String>,
}

const NESTED_REPO: &str = "nested git repository: its files are not saved";
const SUBMODULE: &str = "submodule: only its commit is saved, not its files";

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
/// is never touched and unchanged files are not hashed again. Files are stored byte for byte
/// ([`raw`]); where the settings say the real index may hold converted blobs, every file is hashed
/// again, and elsewhere each file whose length is not its blob's ([`resized`]). An
/// untracked nested repository is left out (git would store an empty pointer, or fail on one with
/// no commit); a submodule git tracks stays a pointer. Both are named in `uncovered`.
fn snapshot(root: &Path) -> Result<Snapshot> {
    let index = TempIndex::new();
    let Layout { index: real, info, empty_tree } = layout(root)?;
    copy_index(&root.join(real), &index.0)?;
    let info_file = root.join(&info);
    // Each of these only reads, and none reads what `git add` below writes.
    let (mut uncovered, attribute_files, converting_config, checkpoints, listed, head) = thread::scope(|s| {
        let nested = at_once(s, || nested_repos(root))?;
        let files = at_once(s, || attribute_files(root))?;
        let config = at_once(s, || converting_config(root))?;
        let checkpoints = at_once(s, || all(root))?;
        let listed = at_once(s, || run(git(root).env("GIT_INDEX_FILE", &index.0).args(["ls-files", "-s", "-v", "-z"])))?;
        let head = head(root)?;
        Ok::<_, CheckpointError>((done(nested)?, done(files)?, done(config)?, done(checkpoints)?, done(listed)?, head))
    })?;
    let mut left_out = Vec::new();
    if sets_attributes(&info_file) {
        let tracked = run(git(root).env("GIT_INDEX_FILE", &index.0).args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"]))?;
        let paths: Vec<String> = tracked.stdout.split(|&b| b == 0).filter(|p| !p.is_empty() && !p.ends_with(b"/")).map(|p| String::from_utf8_lossy(p).into_owned()).collect();
        for (path, attr) in transformed(root, &paths)? {
            left_out.extend(path.bytes().chain([0]));
            uncovered.push(Uncovered { path, why: format!("`{attr}` in {info} would change its bytes") });
        }
    }
    let excludes: Vec<u8> = uncovered.iter().flat_map(|u| format!(":(exclude,literal){}", u.path).into_bytes().into_iter().chain([0])).collect();
    let add = |args: &[&str]| -> Result<()> {
        let mut cmd = raw_with(root, &empty_tree);
        cmd.env("GIT_INDEX_FILE", &index.0).args(args);
        if excludes.is_empty() {
            run(&mut cmd)?;
        } else {
            run_with_input(cmd.args(["--pathspec-from-file=-", "--pathspec-file-nul"]), &excludes)?;
        }
        Ok(())
    };
    let hash_all = attribute_files || converting_config || info_file.is_file();
    let resized = thread::scope(|s| {
        let resized = if hash_all { None } else { Some(at_once(s, || resized(root, &listed.stdout))?) };
        add(&["add", "-A"])?;
        resized.map_or_else(|| Ok(HashMap::new()), done)
    })?;
    if hash_all {
        // `--renormalize` sees only tracked files, which `add -A` skipped when unchanged.
        add(&["add", "-u", "--renormalize"])?;
    }
    if !left_out.is_empty() {
        // The copy of the real index still has their staged blobs; the checkpoint holds none.
        run_with_input(git(root).env("GIT_INDEX_FILE", &index.0).args(["update-index", "-z", "--force-remove", "--stdin"]), &left_out)?;
    }
    let write_tree = || run(git(root).env("GIT_INDEX_FILE", &index.0).arg("write-tree"));
    let (staged, mut tree) = thread::scope(|s| {
        let tree = at_once(s, write_tree)?;
        let staged = run(git(root).env("GIT_INDEX_FILE", &index.0).args(["ls-files", "-s", "-z"]))?;
        Ok::<_, CheckpointError>((staged, text(done(tree)?)))
    })?;
    for entry in staged.stdout.split(|&b| b == 0).filter_map(|e| e.strip_prefix(b"160000 ")) {
        if let Some(path) = String::from_utf8_lossy(entry).split_once('\t').map(|(_, p)| p.to_owned()) {
            uncovered.push(Uncovered { path, why: SUBMODULE.to_owned() });
        }
    }
    // `git add` stored the edited ones among them again. The same blob still there means it took the
    // file for unchanged, though the blob is what attributes or a `core.autocrlf` that are gone now made.
    let converted: Vec<u8> =
        index_entries(&staged.stdout).filter(|(_, id, path)| resized.get(path).is_some_and(|was| was == id)).flat_map(|(.., path)| format!(":(literal){path}\0").into_bytes()).collect();
    if !converted.is_empty() {
        let mut add = raw_with(root, &empty_tree);
        run_with_input(add.env("GIT_INDEX_FILE", &index.0).args(["add", "-u", "--renormalize", "--pathspec-from-file=-", "--pathspec-file-nul"]), &converted)?;
        tree = text(write_tree()?);
    }
    uncovered.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Snapshot { tree, uncovered, checkpoints, head })
}

/// `ls-files -s -z` output, entry by entry: what stands before the blob's id (its mode, and with `-v`
/// a letter before that), the id and the path.
fn index_entries(listed: &[u8]) -> impl Iterator<Item = (&str, &str, Cow<'_, str>)> {
    listed.split(|&b| b == 0).filter_map(|entry| {
        let tab = entry.iter().position(|&b| b == b'\t')?;
        let mut words = std::str::from_utf8(&entry[..tab]).ok()?.rsplitn(3, ' ');
        let (_stage, id, kind) = (words.next()?, words.next()?, words.next()?);
        Some((kind, id, String::from_utf8_lossy(&entry[tab + 1..])))
    })
}

/// The files `listed` (`ls-files -s -v -z`) whose length on disk is not that of their blob, each with
/// the blob's id: edited since, or converted on the way in. Another line ending always changes the
/// length; only a filter that keeps it goes unseen. Files git was told not to look at
/// (assume-unchanged, skip-worktree) are not among them, as `git add` passes over them too.
fn resized<'l>(root: &Path, listed: &'l [u8]) -> Result<HashMap<Cow<'l, str>, &'l str>> {
    let files: Vec<(Cow<'_, str>, &str, u64)> = index_entries(listed)
        .filter(|(kind, ..)| matches!(*kind, "H 100644" | "H 100755"))
        .filter_map(|(_, id, path)| {
            let on_disk = fs::symlink_metadata(root.join(path.as_ref())).ok().filter(fs::Metadata::is_file)?;
            Some((path, id, on_disk.len()))
        })
        .collect();
    let ids: Vec<u8> = files.iter().flat_map(|(_, id, _)| id.bytes().chain(*b"\n")).collect();
    // A partial clone may lack a blob: that one is not fetched, and counts as another length.
    let sizes = run_with_input(git(root).env("GIT_NO_LAZY_FETCH", "1").args(["cat-file", "--buffer", "--batch-check=%(objectsize)"]), &ids)?;
    let sizes = String::from_utf8_lossy(&sizes.stdout);
    Ok(files.into_iter().zip(sizes.lines()).filter(|((.., len), size)| size.parse() != Ok(*len)).map(|((path, id, _), _)| (path, id)).collect())
}

/// The mode and blob the user's index has for each file git sees no change in.
fn untouched(root: &Path) -> Result<HashMap<String, (String, String)>> {
    let listed = run(git(root).args(["ls-files", "-s", "-z"]))?;
    let mut files: HashMap<String, (String, String)> = index_entries(&listed.stdout).map(|(mode, id, path)| (path.into_owned(), (mode.to_owned(), id.to_owned()))).collect();
    let touched = run(git(root).args(["diff-files", "--name-only", "-z"]))?;
    for path in String::from_utf8_lossy(&touched.stdout).split('\0') {
        files.remove(path);
    }
    Ok(files)
}

/// Runs `read` on a thread of its own in `s`, so independent git calls overlap; [`done`] waits for it.
fn at_once<'s, T: Send + 's>(s: &'s Scope<'s, '_>, read: impl FnOnce() -> Result<T> + Send + 's) -> Result<ScopedJoinHandle<'s, Result<T>>> {
    Ok(thread::Builder::new().spawn_scoped(s, read)?)
}

fn done<T>(read: ScopedJoinHandle<'_, Result<T>>) -> Result<T> {
    read.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// Copies the real index, if there is one, with its time: git reads a file again only when the index
/// is no newer than the file, so a copy with a fresh time would hide an edit made in the same tick.
fn copy_index(real: &Path, to: &Path) -> Result<()> {
    if real.is_file() {
        let written = fs::metadata(real)?.modified()?;
        fs::copy(real, to)?;
        // Its mode comes along too, so it may be read-only; only Windows needs more than that here.
        fs::File::options().read(true).append(cfg!(windows)).open(to)?.set_modified(written)?;
    }
    Ok(())
}

/// Where git keeps this worktree's `index` and `info/attributes`, from the root or absolute, and the
/// id of the tree with nothing in it.
struct Layout {
    index: String,
    info: String,
    empty_tree: String,
}

fn layout(root: &Path) -> Result<Layout> {
    let out = git(root).args(["rev-parse", "--git-path", "index", "--git-path", "info/attributes", "--show-object-format"]).output()?;
    let answers = line(&out);
    if out.status.success()
        && let [index, info, format] = answers.split('\n').collect::<Vec<_>>()[..]
        && let Some(empty) = empty_tree_in(format)
    {
        return Ok(Layout { index: index.to_owned(), info: info.to_owned(), empty_tree: empty.to_owned() });
    }
    // A git too old for the last question, or a folder with a line break in its name.
    Ok(Layout { index: git_path(root, "index")?, info: git_path(root, "info/attributes")?, empty_tree: empty_tree(root)? })
}

/// Where git keeps `name` for this worktree, from `root` or absolute.
fn git_path(root: &Path, name: &str) -> Result<String> {
    Ok(line(&run(git(root).args(["rev-parse", "--git-path", name]))?))
}

/// The empty tree's id: the hash of nothing, the same in every repository of one object format.
fn empty_tree_in(format: &str) -> Option<&'static str> {
    match format {
        "sha1" => Some("4b825dc642cb6eb9a060e54bf8d69288fbee4904"),
        "sha256" => Some("6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"),
        _ => None,
    }
}

fn empty_tree(root: &Path) -> Result<String> {
    Ok(text(run_with_input(git(root).args(["hash-object", "-t", "tree", "--stdin"]), b"")?))
}

/// The attributes file at `path` has a line that could set one. No flag turns `info/attributes` off,
/// so [`raw`] still reads it.
fn sets_attributes(path: &Path) -> bool {
    let lines = fs::read(path).unwrap_or_default();
    String::from_utf8_lossy(&lines).lines().map(str::trim).any(|l| !l.is_empty() && !l.starts_with('#'))
}

/// Which of `paths` an attribute would convert on the way into or out of git (with
/// `.gitattributes` and `core.attributesFile` off, as [`raw`] runs it), each with the first such
/// attribute as `name=value`.
fn transformed(root: &Path, paths: &[String]) -> Result<Vec<(String, String)>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let input: Vec<u8> = paths.iter().flat_map(|p| p.bytes().chain([0])).collect();
    let out = run_with_input(raw(root)?.args(["check-attr", "-z", "--stdin", "text", "eol", "crlf", "filter", "ident", "working-tree-encoding"]), &input)?;
    let out = String::from_utf8_lossy(&out.stdout);
    let fields: Vec<&str> = out.split('\0').collect();
    let mut found: Vec<(String, String)> = Vec::new();
    for [path, attr, value] in fields.as_chunks::<3>().0 {
        // A filter, eol or encoding with no value names nothing to convert with.
        let converts = !matches!((*attr, *value), (_, "unspecified" | "unset") | ("filter" | "working-tree-encoding" | "eol", "set"));
        if converts && found.last().is_none_or(|(p, _)| p != path) {
            let shown = if *value == "set" { (*attr).to_owned() } else { format!("{attr}={value}") };
            found.push(((*path).to_owned(), shown));
        }
    }
    Ok(found)
}

/// Untracked git repositories inside the working tree that `.gitignore` does not exclude; git
/// lists each as one entry ending in `/`.
fn nested_repos(root: &Path) -> Result<Vec<Uncovered>> {
    let out = run(git(root).args(["ls-files", "-z", "--others", "--exclude-standard"]))?;
    Ok(out
        .stdout
        .split(|&b| b == 0)
        .filter_map(|p| p.strip_suffix(b"/"))
        .map(|p| Uncovered { path: String::from_utf8_lossy(p).into_owned(), why: NESTED_REPO.to_owned() })
        .collect())
}

/// `summary`, then the paths the checkpoint does not hold.
fn noted(summary: &str, uncovered: &[Uncovered]) -> String {
    const SHOWN: usize = 5;
    if uncovered.is_empty() {
        return summary.to_owned();
    }
    let mut parts: Vec<String> = uncovered.iter().take(SHOWN).map(|u| format!("{} ({})", u.path, u.why.split(':').next().unwrap_or_default())).collect();
    if uncovered.len() > SHOWN {
        parts.push(format!("{} more", uncovered.len() - SHOWN));
    }
    format!("{summary} [not covered: {}]", parts.join(", "))
}

/// `git` in `root` with no `.gitattributes` and no `core.autocrlf`, so a file goes into a
/// checkpoint and back out with the same bytes: no line-ending conversion and no clean or smudge
/// filter. `$GIT_DIR/info/attributes` still applies: [`snapshot`] leaves out the files it would
/// convert, and [`restore`] refuses to write them.
fn raw(root: &Path) -> Result<Command> {
    Ok(raw_with(root, &empty_tree(root)?))
}

/// [`raw`], where `empty_tree` is the empty tree's id.
fn raw_with(root: &Path, empty_tree: &str) -> Command {
    let mut cmd = git(root);
    cmd.args(["-c", &format!("attr.tree={empty_tree}"), "-c", "core.attributesFile=/dev/null", "-c", "core.autocrlf=false", "-c", "core.safecrlf=false"]);
    cmd
}

/// A `.gitattributes` in the work tree, tracked or not: git reads both when it stages, so it may have
/// converted files on their way into the real index. So may [`converting_config`] and
/// `$GIT_DIR/info/attributes`.
fn attribute_files(root: &Path) -> Result<bool> {
    let found = run(git(root).args(["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", ":(glob)**/.gitattributes"]))?;
    Ok(!found.stdout.is_empty() || root.join(".gitattributes").exists())
}

/// `core.autocrlf`, or an attributes file of the user's.
fn converting_config(root: &Path) -> Result<bool> {
    let out = git(root).args(["config", "-z", "--type=bool-or-str", "--get-regexp", r"^core\.(autocrlf|attributesfile)$"]).output()?;
    let out = String::from_utf8_lossy(&out.stdout);
    // `<key>`, a line end, `<value>`; the last one of a key wins.
    let last = |key: &str| out.split('\0').filter_map(|e| e.split_once('\n')).rfind(|(k, _)| *k == key).map_or("", |(_, value)| value);
    let user_file = !last("core.attributesfile").trim().is_empty()
        || std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| std::env::home_dir().map(|h| h.join(".config")), |x| Some(x.into())).is_some_and(|c| c.join("git/attributes").is_file());
    Ok(matches!(last("core.autocrlf"), "true" | "input") || user_file)
}

/// Commits the snapshot's tree as a checkpoint on top of `HEAD`. A run may start on the tree the
/// last one left, and ward cannot tell from here, so an unchanged tree gets a checkpoint too; of
/// those a session takes in a row on one tree, the first and the latest stay. An undo's safety
/// snapshot, or one the user asks for again, is skipped when this worktree's newest checkpoint has
/// its tree. One an older ward took does not count as a repeat: it is not marked as exact.
fn record(root: &Path, snap: &Snapshot, session: &str, tool: &str, summary: &str, now_ms: u64) -> Result<Option<Checkpoint>> {
    let tree = snap.tree.as_str();
    let existing = &snap.checkpoints;
    let worktree = worktree_name(root);
    let mine: Vec<Checkpoint> = existing.iter().filter(|c| c.worktree.as_deref() == Some(worktree.as_str())).cloned().collect();
    if mine.first().is_some_and(|c| c.exact && c.tree_oid == tree && (tool == UNDO_TOOL || (tool == MANUAL_TOOL && c.session == session))) {
        return Ok(None);
    }
    let repeats = mine.iter().take_while(|c| c.exact && c.tree_oid == tree && c.session == session).count().saturating_sub(1);
    let summary = noted(&redact(summary), &snap.uncovered);
    let meta = Meta { created_ms: now_ms, session: session.to_owned(), tool: tool.to_owned(), summary: summary.clone(), worktree: Some(worktree), uncovered: snap.uncovered.clone(), exact: true };
    let json = serde_json::to_string(&meta).map_err(|e| CheckpointError::Io(e.to_string()))?;
    let subject = summary.lines().next().unwrap_or_default();
    let message = format!("ward checkpoint: {subject}\n\n{json}\n");

    let mut commit = git(root);
    commit.args(["commit-tree", "--no-gpg-sign", tree]);
    if let Some(head) = &snap.head {
        commit.args(["-p", head]);
    }
    for (var, value) in [("GIT_AUTHOR_NAME", "ward"), ("GIT_AUTHOR_EMAIL", "ward@local"), ("GIT_COMMITTER_NAME", "ward"), ("GIT_COMMITTER_EMAIL", "ward@local")] {
        commit.env(var, value);
    }
    let commit_oid = text(run_with_input(&mut commit, message.as_bytes())?);
    // The empty old value makes git refuse to overwrite a checkpoint another process just wrote;
    // then the next free id is tried, so parallel hooks in one millisecond all keep theirs.
    let mut ids = (0u64..).map(|seq| format!("{now_ms}-{seq}")).filter(|id| existing.iter().all(|c| &c.id != id));
    let (id, ref_name) = loop {
        let id = ids.next().unwrap_or_default();
        let ref_name = format!("{REF_PREFIX}{id}");
        match run(git(root).args(["update-ref", &ref_name, &commit_oid, ""])) {
            Ok(_) => break (id, ref_name),
            Err(_) if git(root).args(["rev-parse", "-q", "--verify", &ref_name]).output()?.status.success() => continue,
            Err(e) => return Err(e),
        }
    };

    let cp = Checkpoint { id, ref_name, commit_oid, tree_oid: tree.to_owned(), created_ms: now_ms, session: meta.session, tool: meta.tool, summary: meta.summary, worktree: meta.worktree, uncovered: meta.uncovered, exact: meta.exact };
    // A parallel create may prune the same old refs first; the new checkpoint is saved either way.
    let _ = delete(root, &mine[..repeats]);
    let mine: Vec<Checkpoint> = std::iter::once(cp.clone()).chain(mine.into_iter().skip(repeats)).collect();
    let _ = prune_mine(root, &mine, DEFAULT_KEEP);
    let _ = prune_orphans(root, existing, DEFAULT_KEEP);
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
                uncovered: meta.uncovered,
                exact: meta.exact,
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

/// A path that differs between two trees: `removed` when the second tree lacks it, `gitlink`
/// when either tree has a nested repository's commit pointer there, and the second tree's
/// `mode` and blob `oid` there.
struct Change {
    path: String,
    removed: bool,
    gitlink: bool,
    mode: String,
    oid: String,
}

fn changed_paths(root: &Path, from: &str, to: &str) -> Result<Vec<Change>> {
    let out = run(git(root).args(["diff-tree", "-r", "-z", "--no-renames", "--raw", from, to]))?;
    let out = String::from_utf8_lossy(&out.stdout);
    let fields: Vec<&str> = out.split('\0').collect();
    // `:<old mode> <new mode> <old oid> <new oid> <status>`, then the path.
    Ok(fields
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[head, path]| {
            let words: Vec<&str> = head.trim_start_matches(':').split(' ').collect();
            let gitlink = words.iter().take(2).any(|m| *m == "160000");
            let word = |i: usize| words.get(i).copied().unwrap_or_default().to_owned();
            Change { path: (*path).to_owned(), removed: words.get(4) == Some(&"D"), gitlink, mode: word(1), oid: word(3) }
        })
        .collect())
}

/// Whether `rel` is a file or link whose every parent up to `root` is a real folder, not a link.
fn in_real_folders(root: &Path, rel: &str) -> bool {
    let parents_ok = Path::new(rel).ancestors().skip(1).filter(|a| !a.as_os_str().is_empty()).all(|a| fs::symlink_metadata(root.join(a)).is_ok_and(|m| m.is_dir()));
    parents_ok && fs::symlink_metadata(root.join(rel)).is_ok_and(|m| !m.is_dir())
}

/// Which of the NUL-separated `paths` `.gitignore` and the other exclude files ignore now, staged
/// or not: without `--no-index`, a file in the index never counts as ignored.
fn ignored(root: &Path, paths: &[u8]) -> Result<Vec<String>> {
    let out = feed(git(root).args(["check-ignore", "--no-index", "-z", "--stdin"]), paths)?;
    // 1 means none of them is ignored.
    if !out.status.success() && out.status.code() != Some(1) {
        return Err(CheckpointError::GitFailed(format!("git check-ignore: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect())
}

/// Removes each of `changes` that no ignore rule matches now, and says how many.
fn remove_unless_ignored(root: &Path, changes: &[&Change]) -> Result<usize> {
    if changes.is_empty() {
        return Ok(0);
    }
    let paths: Vec<u8> = changes.iter().flat_map(|c| c.path.bytes().chain([0])).collect();
    let ignored = ignored(root, &paths)?;
    let gone: Vec<&&Change> = changes.iter().filter(|c| !ignored.contains(&c.path)).collect();
    for change in &gone {
        remove_with_empty_parents(root, &change.path)?;
    }
    Ok(gone.len())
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
    // With a split index, writing ward's own index would replace the shared file the user's needs.
    cmd.args(["-c", "core.splitIndex=false"]).env("GIT_OPTIONAL_LOCKS", "0").current_dir(dir).stdin(Stdio::null());
    cmd
}

fn run(cmd: &mut Command) -> Result<Output> {
    let out = cmd.output()?;
    checked(cmd, out)
}

fn run_with_input(cmd: &mut Command, input: &[u8]) -> Result<Output> {
    let out = feed(cmd, input)?;
    checked(cmd, out)
}

/// Writes `input` on a thread of its own while git's answer is read: one after the other, each side
/// waits for the other for good once both pipes are full.
fn feed(cmd: &mut Command, input: &[u8]) -> std::io::Result<Output> {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stdin = child.stdin.take();
    thread::scope(|s| {
        // A write error means git exited early; its status and stderr say why.
        thread::Builder::new().spawn_scoped(s, move || stdin.map(|mut stdin| stdin.write_all(input)))?;
        child.wait_with_output()
    })
}

fn checked(cmd: &Command, out: Output) -> Result<Output> {
    if out.status.success() {
        return Ok(out);
    }
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    Err(CheckpointError::GitFailed(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())))
}

/// git's answer without its line end, so a path that ends in a blank stays whole.
fn line(out: &Output) -> String {
    let text = String::from_utf8_lossy(&out.stdout);
    text.strip_suffix('\n').unwrap_or(&text).to_owned()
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

/// `summary` with every credential it seems to carry replaced by `***`, before it goes into a
/// checkpoint's commit message: the password in `-u user:pass`, `--user user:pass` and
/// `scheme://user:pass@` (the whole user part when there is no password), the value of an
/// `Authorization:`, `Cookie:` or `*-key:`/`*-token:` header (to the end of the line when it is
/// not quoted), `mysql -pSECRET`, a `--password=`/`--token`-style flag's value, a
/// `*_TOKEN=`/`*_SECRET=`/`*_API_KEY=`/`*PASSWORD=` assignment, a JSON `"password"`/`"token"`/
/// `"secret"` field, and the word after `Bearer` or `Basic`. Where the end of a value is unclear it
/// masks more, never less.
pub fn redact(summary: &str) -> String {
    let b = summary.as_bytes();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    url_userinfo(b, &mut spans);
    headers(b, &mut spans);
    json_fields(b, &mut spans);
    flags_and_assignments(b, &mut spans);
    if spans.is_empty() {
        return summary.to_owned();
    }
    spans.sort_unstable();
    let mut out = String::with_capacity(summary.len());
    let mut at = 0;
    for (start, end) in spans {
        if end <= at {
            continue;
        }
        let start = start.max(at);
        out.push_str(&summary[at..start]);
        out.push_str("***");
        at = end;
    }
    out.push_str(&summary[at..]);
    out
}

/// Words in a name that mark its value as a credential.
fn sensitive(name: &str) -> bool {
    let name = name.to_ascii_lowercase().replace('-', "_");
    ["password", "passwd", "token", "secret", "api_key", "apikey", "private_key", "credential", "auth", "cookie", "session"].iter().any(|w| name.contains(w))
        || name == "pwd"
        || name.ends_with("_pwd")
        || name.ends_with("key")
}

/// Where a value that starts at `start` ends: inside its quotes when quoted (the span excludes
/// them), else at the next blank. A quoted value with no closing quote runs to the end.
fn value_span(b: &[u8], start: usize) -> (usize, usize) {
    match b.get(start) {
        Some(&q @ (b'"' | b'\'')) => {
            let end = (start + 1..b.len()).find(|&i| b[i] == q && (q == b'\'' || b[i - 1] != b'\\')).unwrap_or(b.len());
            (start + 1, end)
        }
        Some(b'\\') if b.get(start + 1) == Some(&b'"') => {
            let end = (start + 2..b.len()).find(|&i| b[i] == b'\\' && b.get(i + 1) == Some(&b'"')).unwrap_or(b.len());
            (start + 2, end)
        }
        _ => (start, (start..b.len()).find(|&i| b[i].is_ascii_whitespace()).unwrap_or(b.len())),
    }
}

fn push(spans: &mut Vec<(usize, usize)>, (start, end): (usize, usize)) {
    if end > start {
        spans.push((start, end));
    }
}

fn url_userinfo(b: &[u8], spans: &mut Vec<(usize, usize)>) {
    for i in (0..b.len().saturating_sub(2)).filter(|&i| &b[i..i + 3] == b"://") {
        let start = i + 3;
        let Some(len) = b[start..].iter().position(|c| matches!(c, b'@' | b'/' | b'?' | b'#' | b'"' | b'\'' | b' ' | b'\t' | b'\n')) else { continue };
        if b[start + len] != b'@' {
            continue;
        }
        let user = &b[start..start + len];
        match user.iter().position(|&c| c == b':') {
            Some(colon) => push(spans, (start + colon + 1, start + len)),
            None if user != b"git" => push(spans, (start, start + len)),
            None => {}
        }
    }
}

/// `Name: value` where `Name` reads as a credential header.
fn headers(b: &[u8], spans: &mut Vec<(usize, usize)>) {
    let name_char = |c: u8| c.is_ascii_alphanumeric() || c == b'-' || c == b'_';
    for colon in (0..b.len()).filter(|&i| b[i] == b':') {
        if b[colon + 1..].starts_with(b"//") {
            continue;
        }
        let start = (0..colon).rev().take_while(|&i| name_char(b[i])).last().unwrap_or(colon);
        let name = &summary_str(b)[start..colon];
        let before = start.checked_sub(1).map(|i| b[i]);
        if name.is_empty() || !before.is_none_or(|c| c.is_ascii_whitespace() || c == b'"' || c == b'\'') {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let header = matches!(lower.as_str(), "authorization" | "proxy-authorization" | "cookie" | "set-cookie")
            || (lower.contains('-') || lower.starts_with('x') || matches!(before, Some(b'"' | b'\''))) && sensitive(&lower);
        if !header {
            continue;
        }
        let value = (colon + 1..b.len()).find(|&i| b[i] != b' ').unwrap_or(b.len());
        let end = match before {
            Some(q @ (b'"' | b'\'')) => (value..b.len()).find(|&i| b[i] == q).unwrap_or(b.len()),
            _ => (value..b.len()).find(|&i| b[i] == b'\n').unwrap_or(b.len()),
        };
        push(spans, (value, end));
    }
}

fn summary_str(b: &[u8]) -> &str {
    std::str::from_utf8(b).unwrap_or_default()
}

/// `"name": value` (also with `\"` quotes) where `name` reads as a credential.
fn json_fields(b: &[u8], spans: &mut Vec<(usize, usize)>) {
    let s = summary_str(b);
    for open in (0..b.len()).filter(|&i| b[i] == b'"') {
        let Some(len) = b[open + 1..].iter().position(|&c| c == b'"') else { continue };
        let mut name_end = open + 1 + len;
        let mut after = name_end + 1;
        if b[name_end - 1] == b'\\' {
            name_end -= 1;
        }
        let name = &s[open + 1..name_end];
        if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == '\\') || !sensitive(name) {
            continue;
        }
        while b.get(after) == Some(&b' ') {
            after += 1;
        }
        if b.get(after) != Some(&b':') {
            continue;
        }
        let value = (after + 1..b.len()).find(|&i| b[i] != b' ').unwrap_or(b.len());
        let span = match b.get(value) {
            Some(b'"') | Some(b'\\') => value_span(b, value),
            _ => (value, (value..b.len()).find(|&i| matches!(b[i], b',' | b'}' | b' ' | b'\n')).unwrap_or(b.len())),
        };
        push(spans, span);
    }
}

/// `-u user:pass`, `-pSECRET` (for mysql tools), `--name=value` and `--name value` flags,
/// `NAME=value` assignments, and the word after `Bearer` or `Basic`.
fn flags_and_assignments(b: &[u8], spans: &mut Vec<(usize, usize)>) {
    let s = summary_str(b);
    let words: Vec<(usize, &str)> = s.split_ascii_whitespace().map(|w| (w.as_ptr() as usize - s.as_ptr() as usize, w)).collect();
    let mysql = words.iter().any(|(_, w)| w.trim_start_matches(['(', '"', '\'']).starts_with("mysql") || w.starts_with("mariadb"));
    // The password after the colon; the whole value when there is none (`-u sk_live_xxx:`).
    let colon_password = |start: usize| {
        let (from, end) = value_span(b, start);
        (from..end).find(|&i| b[i] == b':').map(|c| if c + 1 == end { (from, end) } else { (c + 1, end) })
    };
    for (n, &(at, word)) in words.iter().enumerate() {
        let next = words.get(n + 1).map(|&(a, _)| a);
        if word == "-u" || word == "--user" {
            if let Some(span) = next.and_then(colon_password) {
                push(spans, span);
            }
        } else if let Some(rest) = word.strip_prefix("--user=") {
            if let Some(span) = colon_password(at + word.len() - rest.len()) {
                push(spans, span);
            }
        } else if word.len() > 2 && word.starts_with("-u") && !word.starts_with("--") && word.contains(':') {
            if let Some(span) = colon_password(at + 2) {
                push(spans, span);
            }
        } else if mysql && word.len() > 2 && word.starts_with("-p") && !word.starts_with("--") {
            push(spans, value_span(b, at + 2));
        } else if let Some(flag) = word.strip_prefix("--") {
            match flag.split_once('=') {
                Some((name, _)) if sensitive(name) => push(spans, value_span(b, at + 2 + name.len() + 1)),
                // The next word, even one that looks like a flag; switches take none.
                None if sensitive(flag) && !flag.starts_with("with") && !flag.starts_with("no-") && !flag.ends_with("-stdin") => {
                    if let Some(next) = next {
                        push(spans, value_span(b, next));
                    }
                }
                _ => {}
            }
        } else if (word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic"))
            && let Some(next) = next
        {
            push(spans, value_span(b, next));
        }
        // `NAME=value` (and httpie's `name:=value`), also after `export` or `env`, or glued to
        // `;`, `&&` or `(`.
        let assign = word.trim_start_matches([';', '&', '|', '(']);
        if let Some((raw_name, _)) = assign.split_once('=')
            && let name = raw_name.strip_suffix(':').unwrap_or(raw_name)
            && !name.is_empty()
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            && !name.as_bytes()[0].is_ascii_digit()
            && sensitive(name)
        {
            push(spans, value_span(b, at + (word.len() - assign.len()) + raw_name.len() + 1));
        }
    }
}
