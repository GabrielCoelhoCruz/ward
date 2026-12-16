//! Why an agent asks: the last turn of its session, read from the tool's own record. OpenCode
//! gives it over its HTTP API (`/api/session/{id}/message`, newest first); Claude Code writes it
//! to the session's transcript (`projects/<cwd>/<session>.jsonl`, oldest first); Codex to its
//! rollout file, which its hook names. Each comes out as one [`Context`]: what the user asked, what the agent said before the call, and the change a
//! file edit makes.

use serde_json::Value;

/// The last turn behind an ask.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    /// The user's last prompt, cut to [`ASKED_CHARS`].
    pub asked: Option<String>,
    /// What the agent wrote in its turn before the call, newest paragraph last, cut to
    /// [`SAID_CHARS`] from the end, so the words right before the call stay.
    pub said: Option<String>,
    /// The change a file edit or write makes.
    pub change: Option<Change>,
}

impl Context {
    pub fn is_empty(&self) -> bool {
        self.asked.is_none() && self.said.is_none() && self.change.is_none()
    }
}

/// A file change, as diff lines with a little context around each edit.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Change {
    pub path: String,
    pub lines: Vec<DiffLine>,
    pub added: usize,
    pub removed: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DiffLine {
    Same(String),
    Add(String),
    Del(String),
    /// Unchanged lines left out between two edits.
    Gap,
    /// A hunk's header (`fn alpha` from a Codex patch's `@@ fn alpha`): where the next lines go.
    Hunk(String),
}

pub const ASKED_CHARS: usize = 160;
pub const SAID_CHARS: usize = 420;
/// Unchanged lines kept on each side of an edit.
const AROUND: usize = 2;
/// Lines past this are left out of a diff (the counts stay true).
pub const DIFF_LINES: usize = 40;
/// Larger files are not diffed line by line (quadratic); they show as counts.
const DIFF_INPUT_LINES: usize = 2_000;
/// A write over a larger file is not diffed: the rail cannot show what it replaces.
pub const BEFORE_BYTES: u64 = 256 * 1024;

/// The context of a Claude Code ask from the session's transcript: the assistant text after the
/// last user prompt, and that prompt. No change: the last call in the transcript can be another
/// of the turn's parallel calls, so an ask's diff comes from its own hook input
/// (`claude_hook::change`). `None` for a transcript with no text.
pub fn from_claude_transcript(jsonl: &str) -> Option<Context> {
    let mut asked = None;
    let mut said: Vec<String> = Vec::new();
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("isMeta").and_then(Value::as_bool) == Some(true) || v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let content = v.pointer("/message/content");
        match v.get("type").and_then(Value::as_str) {
            Some("user") => {
                let text = match content {
                    Some(Value::String(t)) => Some(t.as_str()),
                    Some(Value::Array(parts)) => parts.iter().find(|p| p.get("type").and_then(Value::as_str) == Some("text")).and_then(|p| p.get("text")).and_then(Value::as_str),
                    _ => None,
                };
                // A tool result is not a prompt; a command's own output (`<local-command…>`) neither.
                if let Some(t) = text.map(str::trim).filter(|t| !t.is_empty() && !t.starts_with('<')) {
                    asked = Some(t.to_owned());
                    said.clear();
                }
            }
            Some("assistant") => {
                for part in content.and_then(Value::as_array).into_iter().flatten() {
                    if part.get("type").and_then(Value::as_str) == Some("text")
                        && let Some(t) = part.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty())
                    {
                        said.push(t.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    finish(asked, said, None)
}

/// The context of a Codex ask from the session's rollout file (`transcript_path`, oldest first):
/// the agent's messages after the user's last prompt, and that prompt. It reads the completed
/// `UserMessage` and `AgentMessage` items, which leave out the instructions and environment
/// context Codex adds as messages. No change: an ask's diff comes from its own patch
/// (`codex_hook::patch_change`). `None` for a rollout with no text.
pub fn from_codex_rollout(jsonl: &str) -> Option<Context> {
    let mut asked = None;
    let mut said: Vec<String> = Vec::new();
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.pointer("/payload/type").and_then(Value::as_str) != Some("item_completed") {
            continue;
        }
        let Some(item) = v.pointer("/payload/item") else { continue };
        let text: Vec<&str> = item
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|p| matches!(p.get("type").and_then(Value::as_str), Some("text" | "Text")))
            .filter_map(|p| p.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()))
            .collect();
        match item.get("type").and_then(Value::as_str) {
            Some("UserMessage") if !text.is_empty() => {
                asked = Some(text.join(" "));
                said.clear();
            }
            Some("AgentMessage") => said.extend(text.into_iter().map(str::to_owned)),
            _ => {}
        }
    }
    finish(asked, said, None)
}

/// The change of Claude Code's `Edit`, `MultiEdit` or `Write` call in the session at `cwd`. An
/// `Edit` with `replace_all` diffs the file on disk against every replacement made.
pub fn claude_change(name: &str, input: &Value, cwd: &str) -> Option<Change> {
    let s = |k: &str| input.get(k).and_then(Value::as_str);
    let path = s("file_path")?.to_owned();
    match name {
        // Every replacement shows: the whole file before and after, read from disk. A file the
        // rail cannot read has no diff, so the ask opens the session.
        "Edit" if input.get("replace_all").and_then(Value::as_bool) == Some(true) => {
            let (old, new) = (s("old_string")?, s("new_string")?);
            match before(&path, cwd) {
                Before::Text(text) if !old.is_empty() && text.contains(old) => {
                    let after = text.replace(old, new);
                    Some(change(path, &[(&text, &after)]))
                }
                _ => None,
            }
        }
        "Edit" => Some(change(path, &[(s("old_string")?, s("new_string")?)])),
        "MultiEdit" => {
            let edits: Vec<(&str, &str)> = input.get("edits")?.as_array()?.iter().filter_map(|e| Some((e.get("old_string")?.as_str()?, e.get("new_string")?.as_str()?))).collect();
            Some(change(path, &edits))
        }
        "Write" => write_change(path, s("content")?, cwd),
        _ => None,
    }
}

/// The context of an OpenCode ask from `/api/session/{id}/message` (newest first): the newest
/// assistant turn's text, the user's prompt before it, and the change of the tool call `source`
/// names. `source` is the permission request's own `source` (`{ messageID, id }`): a turn can
/// edit one file in several parallel calls, so only that exact call's diff is the request's. With
/// no source, or no call that matches it, there is no change.
pub fn from_opencode(messages: &Value, source: Option<&Value>, dir: &str) -> Option<Context> {
    let list = messages.get("data").and_then(Value::as_array).or_else(|| messages.as_array())?;
    let mut said: Vec<String> = Vec::new();
    let mut asked = None;
    for m in list {
        match m.get("type").and_then(Value::as_str) {
            Some("user") => {
                asked = m.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
                break;
            }
            Some("assistant") => {
                let parts = m.get("content").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
                // Newest first: this message's text goes before what was collected from later ones.
                let mut text: Vec<String> = parts
                    .iter()
                    .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|p| p.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned))
                    .collect();
                text.append(&mut said);
                said = text;
            }
            _ => {}
        }
    }
    let call = source.and_then(|src| {
        let (message, part) = (id_at(src, "messageID")?, id_at(src, "id")?);
        let m = list.iter().find(|m| id_at(m, "id") == Some(message))?;
        m.get("content")?.as_array()?.iter().find(|p| p.get("type").and_then(Value::as_str) == Some("tool") && id_at(p, "id") == Some(part))
    });
    let change = call.and_then(|p| opencode_change(p.get("name").and_then(Value::as_str).unwrap_or_default(), p.pointer("/state/input")?, dir));
    finish(asked, said, change)
}

/// `v`'s field `k`, a non-empty string.
fn id_at<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|i| !i.is_empty())
}

/// The change of OpenCode's `edit` or `write` call in the session at `dir`.
fn opencode_change(name: &str, input: &Value, dir: &str) -> Option<Change> {
    let s = |k: &str| input.get(k).and_then(Value::as_str);
    let path = s("path").or_else(|| s("filePath")).or_else(|| s("file_path"))?.to_owned();
    match name {
        "edit" => Some(change(path, &[(s("oldString")?, s("newString")?)])),
        "write" => write_change(path, s("content")?, dir),
        _ => None,
    }
}

/// The change a write of `content` to `path` makes: from the file's text on disk, so an
/// overwrite shows what it deletes. `None` when the rail cannot read what the write replaces,
/// so the ask opens the session instead of offering Allow.
fn write_change(path: String, content: &str, dir: &str) -> Option<Change> {
    match before(&path, dir) {
        Before::New => Some(change(path, &[("", content)])),
        Before::Text(old) => Some(change(path, &[(&old, content)])),
        Before::Unknown => None,
    }
}

/// What a write replaces at its path.
#[derive(Debug, PartialEq, Eq)]
enum Before {
    /// No file there: the write makes one.
    New,
    /// The file's text now.
    Text(String),
    /// The rail cannot tell: a `~` or relative path with no session folder to resolve it, not a
    /// plain file, unreadable, larger than [`BEFORE_BYTES`], or not UTF-8 text.
    Unknown,
}

/// What `path` holds now, a relative `path` resolved against the session's folder `dir`. The
/// file can change between this read and the agent's write; the rail accepts that race.
fn before(path: &str, dir: &str) -> Before {
    let path = std::path::Path::new(path);
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else if !path.as_os_str().is_empty() && !path.starts_with("~") && std::path::Path::new(dir).is_absolute() {
        std::path::Path::new(dir).join(path)
    } else {
        return Before::Unknown;
    };
    match std::fs::metadata(&full) {
        Ok(m) if m.is_file() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Before::New,
        _ => return Before::Unknown,
    }
    // One byte past the bound tells a file that grew since the check from one that fits.
    let mut bytes = Vec::new();
    let read = std::fs::File::open(&full).and_then(|f| std::io::Read::read_to_end(&mut std::io::Read::take(f, BEFORE_BYTES + 1), &mut bytes));
    match read.ok().filter(|n| *n as u64 <= BEFORE_BYTES).and_then(|_| String::from_utf8(bytes).ok()) {
        Some(text) if !text.contains('\0') => Before::Text(text),
        _ => Before::Unknown,
    }
}

/// The context from a turn's prompt, the agent's paragraphs (oldest first) and its change, cut to
/// size; `None` when all are empty.
pub fn finish(asked: Option<String>, said: Vec<String>, change: Option<Change>) -> Option<Context> {
    let said = Some(said.join("\n\n")).filter(|t| !t.is_empty()).map(|t| tail_chars(&t, SAID_CHARS));
    let asked = asked.map(|t| head_chars(&t.split_whitespace().collect::<Vec<_>>().join(" "), ASKED_CHARS));
    let c = Context { asked, said, change };
    (!c.is_empty()).then_some(c)
}

/// `text` cut to its first `n` characters, with `…` when cut.
fn head_chars(text: &str, n: usize) -> String {
    match text.char_indices().nth(n) {
        Some((i, _)) => format!("{}…", text[..i].trim_end()),
        None => text.to_owned(),
    }
}

/// `text` cut to its last `n` characters, from a word start, with `…` when cut.
fn tail_chars(text: &str, n: usize) -> String {
    let count = text.chars().count();
    if count <= n {
        return text.to_owned();
    }
    let start = text.char_indices().nth(count - n).map_or(0, |(i, _)| i);
    let rest = &text[start..];
    let rest = rest.find(char::is_whitespace).map_or(rest, |i| &rest[i..]);
    format!("…{}", rest.trim_start())
}

/// The change at `path` that replaces each `old` with its `new`.
pub fn change(path: String, edits: &[(&str, &str)]) -> Change {
    let mut lines = Vec::new();
    let (mut added, mut removed) = (0, 0);
    for (i, (old, new)) in edits.iter().enumerate() {
        if i > 0 {
            lines.push(DiffLine::Gap);
        }
        let hunk = diff(old, new);
        added += hunk.iter().filter(|l| matches!(l, DiffLine::Add(_))).count();
        removed += hunk.iter().filter(|l| matches!(l, DiffLine::Del(_))).count();
        lines.extend(hunk);
    }
    lines.truncate(DIFF_LINES);
    Change { path, lines, added, removed }
}

/// A line diff of `old` to `new`, with [`AROUND`] unchanged lines kept beside each change and a
/// [`DiffLine::Gap`] where more were left out. Line ends are part of the text: a `\r` stays in
/// its line, and a final newline that only one side has is an empty line, so a change of line
/// ends alone is never an empty diff.
pub fn diff(old: &str, new: &str) -> Vec<DiffLine> {
    // A final newline ends the last line, unless only one side of two texts has one: then it
    // shows as an empty line.
    let strip = old.ends_with('\n') == new.ends_with('\n') || old.is_empty() || new.is_empty();
    let lines = |s: &'_ str| -> Vec<String> {
        if s.is_empty() {
            return Vec::new();
        }
        let s = if strip { s.strip_suffix('\n').unwrap_or(s) } else { s };
        s.split('\n').map(str::to_owned).collect()
    };
    let (a, b) = (lines(old), lines(new));
    let (a, b): (Vec<&str>, Vec<&str>) = (a.iter().map(String::as_str).collect(), b.iter().map(String::as_str).collect());
    if a.len() > DIFF_INPUT_LINES || b.len() > DIFF_INPUT_LINES {
        let mut out: Vec<DiffLine> = a.iter().map(|l| DiffLine::Del((*l).to_owned())).collect();
        out.extend(b.iter().map(|l| DiffLine::Add((*l).to_owned())));
        return out;
    }
    // Longest common subsequence, table from the end.
    let (n, m) = (a.len(), b.len());
    let mut t = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i][j] = if a[i] == b[j] { t[i + 1][j + 1] + 1 } else { t[i + 1][j].max(t[i][j + 1]) };
        }
    }
    let mut full = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            full.push(DiffLine::Same(a[i].to_owned()));
            i += 1;
            j += 1;
        } else if i < n && (j == m || t[i + 1][j] >= t[i][j + 1]) {
            // A removed line goes before the line that replaces it.
            full.push(DiffLine::Del(a[i].to_owned()));
            i += 1;
        } else {
            full.push(DiffLine::Add(b[j].to_owned()));
            j += 1;
        }
    }
    // Keep the changes and AROUND lines beside each; fold the rest into gaps.
    let near: Vec<bool> = (0..full.len())
        .map(|k| full[k.saturating_sub(AROUND)..(k + AROUND + 1).min(full.len())].iter().any(|l| !matches!(l, DiffLine::Same(_))))
        .collect();
    let mut out = Vec::new();
    for (k, line) in full.into_iter().enumerate() {
        if near[k] {
            out.push(line);
        } else if out.last().is_some_and(|l| *l != DiffLine::Gap) && near[k..].iter().any(|n| *n) {
            out.push(DiffLine::Gap);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn jsonl(lines: &[Value]) -> String {
        lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")
    }

    fn user(text: &str) -> Value {
        json!({ "type": "user", "message": { "role": "user", "content": text } })
    }

    fn assistant(parts: Value) -> Value {
        json!({ "type": "assistant", "message": { "role": "assistant", "content": parts } })
    }

    #[test]
    fn a_claude_ask_shows_the_prompt_and_the_words_before_the_call_but_never_a_transcript_s_diff() {
        let t = jsonl(&[
            user("old prompt"),
            assistant(json!([{ "type": "text", "text": "old words" }])),
            user("Rename the flag to --hard-reset"),
            assistant(json!([{ "type": "text", "text": "The flag lives in cli.rs." }])),
            assistant(json!([{ "type": "tool_use", "name": "Edit", "input": { "file_path": "/w/cli.rs", "old_string": "a\nb\n--hard\nc", "new_string": "a\nb\n--hard-reset\nc" } }])),
        ]);
        let c = from_claude_transcript(&t).unwrap();
        assert_eq!(c.asked.as_deref(), Some("Rename the flag to --hard-reset"));
        assert_eq!(c.said.as_deref(), Some("The flag lives in cli.rs."));
        // The last call in the transcript may be another of the turn's parallel calls: an ask's
        // diff comes from its own hook input (`claude_hook::change`), never from here.
        assert_eq!(c.change, None);
    }

    #[test]
    fn a_tool_result_or_a_command_s_output_is_not_a_prompt() {
        let t = jsonl(&[
            user("Run the tests"),
            assistant(json!([{ "type": "text", "text": "Running them." }, { "type": "tool_use", "name": "Bash", "input": { "command": "cargo test" } }])),
            json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "content": "ok" }] } }),
            user("<local-command-stdout>x</local-command-stdout>"),
            assistant(json!([{ "type": "text", "text": "Two failed; cleaning first." }])),
        ]);
        let c = from_claude_transcript(&t).unwrap();
        assert_eq!(c.asked.as_deref(), Some("Run the tests"));
        assert_eq!(c.said.as_deref(), Some("Running them.\n\nTwo failed; cleaning first."));
        assert_eq!(c.change, None, "a shell call has no file change");
    }

    #[test]
    fn broken_lines_meta_lines_and_an_empty_transcript_are_skipped() {
        assert_eq!(from_claude_transcript(""), None);
        assert_eq!(from_claude_transcript("not json\n{\"type\":\"summary\"}"), None);
        let t = format!("{}\n{{broken\n{}", json!({ "type": "user", "isMeta": true, "message": { "content": "meta" } }), user("real"));
        assert_eq!(from_claude_transcript(&t).unwrap().asked.as_deref(), Some("real"));
    }

    #[test]
    fn a_write_is_all_added_lines_and_a_multi_edit_keeps_each_hunk() {
        let w = claude_change("Write", &json!({ "file_path": "/w/new.rs", "content": "fn a() {}\nfn b() {}" }), "/w").unwrap();
        assert_eq!((w.added, w.removed), (2, 0));
        assert!(w.lines.iter().all(|l| matches!(l, DiffLine::Add(_))));
        let m = claude_change("MultiEdit", &json!({ "file_path": "/w/x", "edits": [{ "old_string": "a", "new_string": "b" }, { "old_string": "c", "new_string": "d" }] }), "/w").unwrap();
        assert_eq!((m.added, m.removed), (2, 2));
        assert!(m.lines.contains(&DiffLine::Gap));
        assert_eq!(claude_change("Bash", &json!({ "command": "ls" }), "/w"), None);
    }

    #[test]
    fn long_words_keep_their_end_and_a_long_prompt_keeps_its_start() {
        let long = format!("{} the last words before the call", "word ".repeat(200));
        let c = from_claude_transcript(&jsonl(&[user(&"p ".repeat(300)), assistant(json!([{ "type": "text", "text": long }]))])).unwrap();
        let said = c.said.unwrap();
        assert!(said.starts_with('…') && said.ends_with("before the call"), "{said}");
        assert!(said.chars().count() <= SAID_CHARS + 1);
        let asked = c.asked.unwrap();
        assert!(asked.ends_with('…') && asked.chars().count() <= ASKED_CHARS + 1);
    }

    #[test]
    fn a_far_apart_edit_folds_the_unchanged_middle_into_a_gap() {
        let old: Vec<String> = (0..30).map(|i| format!("l{i}")).collect();
        let mut new = old.clone();
        new[1] = "first".into();
        new[28] = "last".into();
        let d = diff(&old.join("\n"), &new.join("\n"));
        assert_eq!(d.iter().filter(|l| **l == DiffLine::Gap).count(), 1);
        assert!(d.len() < 16, "{d:?}");
        assert_eq!(diff("same\nlines", "same\nlines"), vec![]);
    }

    #[test]
    fn a_huge_diff_stops_at_its_cap_and_keeps_true_counts() {
        let new: String = (0..500).map(|i| format!("line {i}\n")).collect();
        let c = change("/w/big".into(), &[("", &new)]);
        assert_eq!(c.lines.len(), DIFF_LINES);
        assert_eq!(c.added, 500);
    }

    #[test]
    fn an_opencode_ask_reads_the_newest_turn_and_the_edit_its_request_names() {
        let messages = json!({ "data": [
            { "id": "msg_b", "type": "assistant", "content": [
                { "type": "text", "text": "Now the README." },
                { "type": "tool", "id": "prt_readme", "name": "edit", "state": { "status": "running", "input": { "filePath": "/w/README.md", "oldString": "# Old", "newString": "# New" } } }
            ] },
            { "type": "assistant", "content": [
                { "type": "text", "text": "Renaming the crate." },
                { "type": "tool", "name": "edit", "state": { "status": "completed", "input": { "filePath": "/w/a.rs", "oldString": "x", "newString": "y" } } }
            ] },
            { "type": "user", "text": "rename it everywhere" },
            { "type": "assistant", "content": [{ "type": "text", "text": "older turn" }] }
        ] });
        let c = from_opencode(&messages, Some(&json!({ "type": "tool", "messageID": "msg_b", "id": "prt_readme" })), "/w").unwrap();
        assert_eq!(c.asked.as_deref(), Some("rename it everywhere"));
        assert_eq!(c.said.as_deref(), Some("Renaming the crate.\n\nNow the README."));
        let change = c.change.unwrap();
        assert_eq!(change.path, "/w/README.md");
        assert_eq!(change.lines, vec![DiffLine::Del("# Old".into()), DiffLine::Add("# New".into())]);
    }

    /// Two parallel edits to one file in one message, as OpenCode v2.4.4 stored them
    /// (proof/w13/opencode/live_edit.json): the input names the file `path`, and each part's id is
    /// the id its permission request's `source` names.
    fn two_edits_of_one_file() -> Value {
        json!({ "data": [
            { "id": "msg_2", "type": "assistant", "content": [
                { "type": "text", "text": "Both lines now." },
                { "type": "tool", "id": "call_c309", "name": "edit", "state": { "status": "running", "input": { "path": "a.txt", "oldString": "line 3", "newString": "LINE THREE" } } },
                { "type": "tool", "id": "call_a6a2", "name": "edit", "state": { "status": "running", "input": { "path": "a.txt", "oldString": "line 27", "newString": "LINE TWENTY-SEVEN" } } }
            ] },
            { "id": "msg_1", "type": "user", "text": "fix both lines" }
        ] })
    }

    #[test]
    fn an_opencode_ask_shows_the_diff_of_the_call_its_request_names_and_never_a_sibling_s() {
        let messages = two_edits_of_one_file();
        for (part, old, new) in [("call_c309", "line 3", "LINE THREE"), ("call_a6a2", "line 27", "LINE TWENTY-SEVEN")] {
            let source = json!({ "type": "tool", "messageID": "msg_2", "id": part });
            let c = from_opencode(&messages, Some(&source), "/w").unwrap();
            let change = c.change.expect("the named call's diff");
            assert_eq!(change.path, "a.txt");
            assert_eq!(change.lines, vec![DiffLine::Del(old.into()), DiffLine::Add(new.into())], "{part}");
            assert_eq!(c.asked.as_deref(), Some("fix both lines"));
        }
    }

    #[test]
    fn an_opencode_ask_with_no_exact_call_has_no_diff() {
        let messages = two_edits_of_one_file();
        // No source (an older service, a form), a part that is not there, a part of another message.
        for source in [None, Some(json!({ "type": "tool", "messageID": "msg_2", "id": "call_gone" })), Some(json!({ "type": "tool", "messageID": "msg_9", "id": "call_c309" }))] {
            let c = from_opencode(&messages, source.as_ref(), "/w").unwrap();
            assert_eq!(c.change, None, "{source:?}");
            assert_eq!(c.said.as_deref(), Some("Both lines now."), "the words still show");
        }
    }

    #[test]
    fn an_opencode_shell_ask_has_words_and_no_change_and_nothing_reads_as_none() {
        let messages = json!({ "data": [
            { "type": "assistant", "content": [{ "type": "text", "text": "Cleaning the tree." }, { "type": "tool", "name": "shell", "state": { "status": "pending", "input": { "command": "rm -rf target" } } }] },
            { "type": "user", "text": "ship it" }
        ] });
        let c = from_opencode(&messages, None, "/w").unwrap();
        assert_eq!((c.said.as_deref(), c.change), (Some("Cleaning the tree."), None));
        assert_eq!(from_opencode(&json!({ "data": [] }), None, "/w"), None);
        assert_eq!(from_opencode(&json!({ "error": "x" }), None, "/w"), None);
    }

    /// A fresh folder for one test's files, removed when the test ends.
    struct Folder(std::path::PathBuf);
    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("rail-write-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }
        fn put(&self, name: &str, bytes: impl AsRef<[u8]>) -> String {
            let path = self.0.join(name);
            std::fs::write(&path, bytes).unwrap();
            path.to_string_lossy().into_owned()
        }
        fn dir(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // Failure modes of a write's diff: an overwrite shows only the new text and hides what it
    // deletes; a relative path is read from the rail's own folder instead of the session's; a
    // file the rail cannot read whole (too big, binary, not text, not a plain file, unreadable,
    // a `~` path, a relative path with no session folder) still gets a diff, so Allow arms on a
    // guess; a new file shows deletions it does not make.

    #[test]
    fn a_write_over_an_existing_file_shows_the_lines_it_deletes() {
        let f = Folder::new("over");
        let path = f.put("notes.txt", "keep\nsecret one\nsecret two\n");
        let w = claude_change("Write", &json!({ "file_path": path, "content": "keep\n" }), "/elsewhere").expect("a diff");
        assert_eq!((w.added, w.removed), (0, 2));
        assert!(w.lines.contains(&DiffLine::Del("secret one".into())) && w.lines.contains(&DiffLine::Del("secret two".into())), "{:?}", w.lines);
    }

    #[test]
    fn a_relative_write_path_is_read_in_the_session_s_folder() {
        let f = Folder::new("rel");
        f.put("a.txt", "old line\n");
        let w = claude_change("Write", &json!({ "file_path": "a.txt", "content": "new line\n" }), &f.dir()).expect("a diff");
        assert_eq!(w.lines, vec![DiffLine::Del("old line".into()), DiffLine::Add("new line".into())]);
        let messages = json!({ "data": [
            { "id": "m1", "type": "assistant", "content": [
                { "type": "tool", "id": "p1", "name": "write", "state": { "status": "running", "input": { "path": "a.txt", "content": "new line\n" } } }
            ] },
            { "id": "m0", "type": "user", "text": "rewrite it" }
        ] });
        let c = from_opencode(&messages, Some(&json!({ "messageID": "m1", "id": "p1" })), &f.dir()).unwrap();
        assert_eq!(c.change.expect("the write's diff").lines, w.lines, "OpenCode reads the same old side");
    }

    #[test]
    fn a_write_to_a_new_file_is_all_added_lines() {
        let f = Folder::new("new");
        let path = format!("{}/fresh.rs", f.dir());
        let w = claude_change("Write", &json!({ "file_path": path, "content": "fn a() {}\nfn b() {}" }), "/").expect("a diff");
        assert_eq!((w.added, w.removed), (2, 0));
    }

    #[test]
    fn a_write_whose_old_text_the_rail_cannot_read_has_no_diff() {
        let f = Folder::new("unknown");
        let big = f.put("big.txt", "x\n".repeat(BEFORE_BYTES as usize));
        let binary = f.put("bin.dat", b"abc\0def");
        let latin1 = f.put("latin1.txt", b"caf\xe9\n");
        let locked = f.put("locked.txt", "secret\n");
        std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        std::fs::create_dir_all(f.0.join("sub")).unwrap();
        let folder = format!("{}/sub", f.dir());
        for (path, cwd) in [
            (big.as_str(), "/"),
            (binary.as_str(), "/"),
            (latin1.as_str(), "/"),
            (locked.as_str(), "/"),
            (folder.as_str(), "/"),
            ("~/notes.txt", "/"),
            ("notes.txt", ""),
            ("notes.txt", "relative/dir"),
            ("", "/"),
        ] {
            assert_eq!(claude_change("Write", &json!({ "file_path": path, "content": "short\n" }), cwd), None, "{path:?} in {cwd:?}");
        }
        std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    }

    #[test]
    fn an_edit_with_replace_all_shows_every_replacement_in_the_file() {
        let f = Folder::new("all");
        let path = f.put("a.rs", "let x = 1;\nkeep\nlet x = 2;\nkeep\nkeep\nkeep\nkeep\nlet x = 3;\n");
        let e = claude_change("Edit", &json!({ "file_path": path, "old_string": "let x", "new_string": "let y", "replace_all": true }), "/").expect("a diff");
        assert_eq!((e.added, e.removed), (3, 3), "{:?}", e.lines);
        for n in 1..=3 {
            assert!(e.lines.contains(&DiffLine::Del(format!("let x = {n};"))) && e.lines.contains(&DiffLine::Add(format!("let y = {n};"))), "{:?}", e.lines);
        }
        let once = claude_change("Edit", &json!({ "file_path": path, "old_string": "let x", "new_string": "let y", "replace_all": false }), "/").unwrap();
        assert_eq!((once.added, once.removed), (1, 1), "without replace_all, one replacement");
    }

    #[test]
    fn an_edit_with_replace_all_on_a_file_the_rail_cannot_read_has_no_diff() {
        let f = Folder::new("all-unknown");
        let binary = f.put("bin.dat", b"let x\0");
        let missing = format!("{}/gone.rs", f.dir());
        for path in [binary.as_str(), missing.as_str(), "~/a.rs"] {
            let input = json!({ "file_path": path, "old_string": "let x", "new_string": "let y", "replace_all": true });
            assert_eq!(claude_change("Edit", &input, "/"), None, "{path:?}");
        }
    }
}
