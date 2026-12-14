//! Reads why a session asks, off the UI thread: OpenCode's messages over its HTTP API, Claude
//! Code's transcript and Codex's rollout from disk, T3 Code's thread projection over its WebSocket. Each read happens once per ask (`ui::Rail::want_contexts`).

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use ward_core::context::{self, Context};
use ward_core::{Jump, PromptTo, Session, Tool};

/// The newest messages that hold the turn behind an ask.
const MESSAGES: usize = 12;
/// The transcript's tail that is read: the last turns, not a long session's whole history.
const TAIL_BYTES: u64 = 1 << 20;

/// `s`'s last turn, or `None` when its tool keeps none the rail can read.
pub fn load(s: &Session) -> Option<Context> {
    match s.key.tool {
        Tool::OpenCode => {
            // The request names its tool call; a form, or a request that is gone, names none.
            let request = s.top_ask().and_then(|a| crate::feeds::session_permission(&s.key.id, &a.id).ok());
            let source = request.as_ref().and_then(|r| r.pointer("/data/source"));
            context::from_opencode(&crate::feeds::session_messages(&s.key.id, MESSAGES).ok()?, source, &s.dir)
        }
        Tool::Claude => context::from_claude_transcript(&tail(&transcript(s)?)?),
        Tool::T3 => crate::t3_feed::context(&s.key.id, &s.top_ask()?.id),
        Tool::Codex => context::from_codex_rollout(&tail(Path::new(s.transcript.as_deref().filter(|p| is_rollout(p))?))?),
        // Rex reports no turns; a Capy row's ask is its last reply already.
        Tool::Rex | Tool::Capy => None,
        Tool::Demo => Some(ward_core::demo::context()),
    }
}

/// The session's `CLAUDE_CONFIG_DIR`, when the rail knows it.
fn config_of(s: &Session) -> Option<&str> {
    match (&s.prompt, &s.jump) {
        (Some(PromptTo::Claude { config: Some(c), .. }), _) => Some(c),
        (_, Jump::ClaudeSession { config: Some(c), .. } | Jump::ClaudeAttach { config: Some(c), .. }) => Some(c),
        _ => None,
    }
}

/// Claude Code's folder name for the project at `cwd`: each character other than a letter or a
/// digit becomes `-`.
pub fn project_dir(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The transcript of Claude session `s`: under its config dir when known, else under each
/// `~/.claude*` dir; in its project's folder, else in any project folder.
fn transcript(s: &Session) -> Option<PathBuf> {
    let id = &s.key.id;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let configs: Vec<PathBuf> = match config_of(s) {
        Some(c) => vec![PathBuf::from(c)],
        None => {
            let mut dirs: Vec<PathBuf> = std::fs::read_dir(&home)
                .ok()?
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(".claude"))
                .map(|e| e.path())
                .filter(|p| p.join("projects").is_dir())
                .collect();
            dirs.sort();
            dirs
        }
    };
    let file = format!("{id}.jsonl");
    for config in &configs {
        let direct = config.join("projects").join(project_dir(&s.dir)).join(&file);
        if direct.is_file() {
            return Some(direct);
        }
    }
    configs.iter().find_map(|c| std::fs::read_dir(c.join("projects")).ok()?.flatten().map(|e| e.path().join(&file)).find(|p| p.is_file()))
}

/// `path` names a Codex rollout file (`…/rollout-<time>-<session>.jsonl`), the only file a
/// Codex row's transcript may be.
fn is_rollout(path: &str) -> bool {
    Path::new(path).file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
}

/// The last [`TAIL_BYTES`] of `path`, from its first whole line.
fn tail(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(if start > 0 { text.split_once('\n').map_or(String::new(), |(_, rest)| rest.to_owned()) } else { text })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ward_core::{Base, Key};

    #[test]
    fn a_project_folder_is_named_as_claude_code_names_it() {
        assert_eq!(project_dir("/Users/me/.t3/scratch/a_b"), "-Users-me--t3-scratch-a-b");
    }

    #[test]
    fn a_claude_session_s_context_comes_from_its_transcript_and_only_its_tail_is_read() {
        let config = std::env::temp_dir().join(format!("rail-ctx-{}", std::process::id()));
        let project = config.join("projects").join(project_dir("/w/app"));
        std::fs::create_dir_all(&project).unwrap();
        let filler = format!("{{\"type\":\"user\",\"message\":{{\"content\":\"{}\"}}}}\n", "x".repeat(1000));
        let mut body = filler.repeat((TAIL_BYTES as usize / filler.len()) + 2);
        body.push_str(r#"{"type":"user","message":{"content":"ship it"}}"#);
        body.push('\n');
        body.push_str(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Cleaning first."}]}}"#);
        std::fs::write(project.join("cc-1.jsonl"), &body).unwrap();
        let mut s = Session::new(Key::new(Tool::Claude, "cc-1"), "t", "/w/app", Base::Running, 0, Jump::None);
        s.prompt = Some(PromptTo::Claude { session: "cc-1".into(), pid: None, config: Some(config.to_string_lossy().into()) });
        let c = load(&s).expect("context");
        assert_eq!((c.asked.as_deref(), c.said.as_deref()), (Some("ship it"), Some("Cleaning first.")));
        s.key.id = "../../etc/passwd".into();
        assert_eq!(load(&s), None, "an odd id never becomes a path");
        std::fs::remove_dir_all(&config).unwrap();
    }

    /// Reads real sessions on this Mac: the newest Claude Code transcript under `~/.claude-t3` and
    /// `~/.claude`, and OpenCode session `WARD_OC_SESSION`. Prints what the row would show.
    #[test]
    #[ignore = "reads this Mac's sessions"]
    fn live_contexts() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
        for config in [".claude-t3", ".claude"] {
            for project in std::fs::read_dir(home.join(config).join("projects")).into_iter().flatten().flatten() {
                for f in std::fs::read_dir(project.path()).into_iter().flatten().flatten() {
                    let t = f.metadata().and_then(|m| m.modified()).unwrap();
                    if f.path().extension().is_some_and(|e| e == "jsonl") && newest.as_ref().is_none_or(|(n, _)| t > *n) {
                        newest = Some((t, f.path()));
                    }
                }
            }
        }
        let (_, path) = newest.expect("a transcript");
        let id = path.file_stem().unwrap().to_string_lossy().into_owned();
        let s = Session::new(Key::new(Tool::Claude, id.clone()), "t", "/nowhere", Base::Running, 0, Jump::None);
        let c = load(&s).expect("the newest transcript has a turn");
        println!("claude {id}\n  asked: {:?}\n  said: {:?}\n  change: {:?}", c.asked, c.said, c.change.map(|c| (c.path, c.added, c.removed, c.lines.len())));
        if let Ok(sid) = std::env::var("WARD_OC_SESSION") {
            let s = Session::new(Key::new(Tool::OpenCode, sid.clone()), "t", "", Base::Running, 0, Jump::None);
            let c = load(&s).expect("the OpenCode session has a turn");
            println!("opencode {sid}\n  asked: {:?}\n  said: {:?}\n  change: {:?}", c.asked, c.said, c.change.map(|c| (c.path, c.added, c.removed)));
        }
    }
}
