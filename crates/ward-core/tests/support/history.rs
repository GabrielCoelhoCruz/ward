//! A long checkpoint history at once. Each real `checkpoint::create` starts about a dozen git
//! processes, so a test that only needs the history to be near its cap does not make it that way.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use ward_core::checkpoint;

/// Git in `dir`, whatever repository the environment names.
fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY"] {
        cmd.env_remove(var);
    }
    cmd.current_dir(dir);
    cmd
}

/// Saves one checkpoint for each `(created_ms, session, summary)`, as `create` would in the worktree
/// at `root`, which has a commit. Each holds a tree of its own.
pub fn seed(root: &Path, steps: impl IntoIterator<Item = (u64, String, String)>) {
    let before = checkpoint::list(root, usize::MAX).unwrap().len();
    let head = git(root).args(["rev-parse", "HEAD"]).output().unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    let (mut stream, mut n) = (String::new(), 0);
    for (ms, session, summary) in steps {
        let meta = serde_json::json!({ "created_ms": ms, "session": session, "tool": "Edit", "summary": summary, "worktree": root.to_str().unwrap() });
        let message = format!("ward checkpoint: {summary}\n\n{meta}\n");
        let content = format!("{session} {ms}\n");
        stream += &format!("commit refs/ward/checkpoints/{ms}-0\ncommitter ward <ward@local> 1 +0000\ndata {}\n{message}\nfrom {}\nM 100644 inline seed.txt\ndata {}\n{content}\n", message.len(), head.trim(), content.len());
        n += 1;
    }
    let mut import = git(root).args(["fast-import", "--quiet"]).stdin(Stdio::piped()).spawn().unwrap();
    import.stdin.take().unwrap().write_all(stream.as_bytes()).unwrap();
    assert!(import.wait().unwrap().success());
    // Loud if the format `create` writes moves away from this one.
    assert_eq!(checkpoint::list(root, usize::MAX).unwrap().len(), before + n, "ward reads every seeded checkpoint");
}
