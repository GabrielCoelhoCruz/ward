//! OpenCode feed: lines from the background service's `GET /api/event` stream (OpenCode v2.4.4),
//! plus a resync from `/api/session/active` and per-session routes after each (re)connect,
//! because the stream drops events while disconnected.

use serde_json::{Value, json};

use crate::{Answer, Ask, AskKind, Base, Board, Choice, Jump, Key, Millis, Outgoing, PromptTo, Reply, Route, Session, Shape, Tool, folder_name};

/// The event types the rail reads. Pass them as `?types=` to keep the stream small.
pub const EVENT_TYPES: &[&str] = &[
    "session.created",
    "session.renamed",
    "session.archived",
    "session.unarchived",
    "session.deleted",
    "session.status",
    "session.execution.started",
    "session.execution.succeeded",
    "session.execution.failed",
    "session.execution.interrupted",
    "permission.asked",
    "permission.replied",
    "form.created",
    "form.replied",
    "form.cancelled",
];

/// Applies one line of the SSE stream. Comments, blank lines and broken JSON are skipped.
pub fn apply_line(board: &mut Board, line: &str, now: Millis) {
    let Some(payload) = line.strip_prefix("data:") else { return };
    let Ok(event) = serde_json::from_str::<Value>(payload.trim()) else { return };
    apply_event(board, &event, now);
}

pub fn apply_event(board: &mut Board, event: &Value, now: Millis) {
    let Some(kind) = event.get("type").and_then(Value::as_str) else { return };
    let data = event.get("data").unwrap_or(&Value::Null);
    let str_at = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    // Each event names the folder it happened in. A session the rail first sees through an ask
    // (it existed before the rail started) gets its folder from there.
    let at = event.pointer("/location/directory").and_then(Value::as_str);

    #[allow(clippy::single_match)] // one arm today; new event kinds go here
    match kind {
        "form.created" => {
            let form = data.get("form").unwrap_or(&Value::Null);
            let (Some(sid), Some(id)) = (str_at(form, "sessionID"), str_at(form, "id")) else { return };
            let summary = form_summary(form);
            let reply = form_reply(form, &sid, &id);
            if let Some(s) = session_at(board, &sid, at, now) {
                add_ask(s, Ask { id, kind: AskKind::Input, summary, since: now, live: true, reply });
            }
            return;
        }
        _ => {}
    }

    let Some(sid) = str_at(data, "sessionID") else { return };
    let key = Key::new(Tool::OpenCode, sid.clone());
    match kind {
        "session.archived" | "session.deleted" => board.forget(key),
        "session.unarchived" => board.restore(&key),
        "session.created" => {
            let dir = data.pointer("/location/directory").and_then(Value::as_str).or(at);
            if let Some(s) = session(board, &sid, dir, now)
                && let Some(slug) = str_at(data, "slug").filter(|_| s.title.is_empty() || s.title == folder_name(&s.dir))
            {
                s.title = slug;
            }
        }
        "session.renamed" => {
            if let (Some(s), Some(title)) = (session_at(board, &sid, at, now), str_at(data, "title")) {
                s.title = title;
            }
        }
        "session.status" => {
            let Some(s) = session_at(board, &sid, at, now) else { return };
            let status = data.get("status").unwrap_or(&Value::Null);
            match status.get("type").and_then(Value::as_str) {
                Some("retry") => {
                    let attempt = status.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                    let message = str_at(status, "message").unwrap_or_default();
                    s.set_base(Base::Running, now);
                    s.detail = Some(format!("retry {attempt}: {message}"));
                }
                Some("busy") => s.set_base(Base::Running, now),
                _ => {}
            }
        }
        "session.execution.started" => {
            if let Some(s) = session_at(board, &sid, at, now) {
                s.set_base(Base::Running, now);
                s.detail = None;
            }
        }
        "session.execution.succeeded" => {
            if let Some(s) = session_at(board, &sid, at, now) {
                s.set_base(Base::Done, now);
                s.detail = None;
            }
        }
        "session.execution.failed" => {
            if let Some(s) = session_at(board, &sid, at, now) {
                s.set_base(Base::Error, now);
                s.detail = data.pointer("/error/message").and_then(Value::as_str).map(str::to_owned).or_else(|| Some("failed".into()));
            }
        }
        "session.execution.interrupted" => {
            if let Some(s) = session_at(board, &sid, at, now) {
                s.set_base(Base::Idle, now);
                s.detail = None;
            }
        }
        "permission.asked" => {
            let Some(id) = str_at(data, "id") else { return };
            if let Some(s) = session_at(board, &sid, at, now) {
                let reply = Some(permission_reply(data, &sid, &id));
                add_ask(s, Ask { id, kind: AskKind::Approval, summary: permission_summary(data), since: now, live: true, reply });
            }
        }
        "permission.replied" => {
            if let Some(id) = str_at(data, "requestID") {
                let rejected = ["reply", "decision"].iter().any(|k| str_at(data, k).as_deref() == Some("reject"));
                board.answer_ask(&key, &id, rejected, now);
            }
        }
        "form.replied" => {
            if let Some(id) = str_at(data, "id") {
                board.answer_ask(&key, &id, false, now);
            }
        }
        "form.cancelled" => {
            if let (Some(s), Some(id)) = (board.get_mut(&key), str_at(data, "id")) {
                s.asks.retain(|a| a.id != id);
            }
        }
        _ => {}
    }
}

/// Applies `GET /api/session/{id}`: the session's title and folder. `session.created` carries
/// only a slug, so the live feed fetches this for each new session.
pub fn apply_info<'a>(board: &'a mut Board, info: &Value, now: Millis) -> Option<&'a mut Session> {
    let info = info.get("data").unwrap_or(info);
    let sid = info.get("id").and_then(Value::as_str)?;
    let dir = info.pointer("/location/directory").and_then(Value::as_str);
    let s = session(board, sid, dir, now)?;
    if let Some(title) = info.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()) {
        s.title = title.to_owned();
    }
    Some(s)
}

/// One session's state, fetched after a reconnect.
pub struct Detail {
    /// `GET /api/session/{id}`.
    pub info: Value,
    /// `GET /api/session/{id}/permission`.
    pub permissions: Value,
    /// `GET /api/session/{id}/form`.
    pub forms: Value,
}

/// Rebuilds OpenCode state after a (re)connect. `active` is `GET /api/session/active`; `details`
/// covers each active session. Sessions the rail thought were running but are no longer active
/// finished while the stream was down.
pub fn reconcile(board: &mut Board, active: &Value, details: &[Detail], now: Millis) {
    let running: Vec<String> = active.get("data").and_then(Value::as_object).map(|m| m.keys().cloned().collect()).unwrap_or_default();

    for key in board.keys(Tool::OpenCode) {
        if running.contains(&key.id) {
            continue;
        }
        if let Some(s) = board.get_mut(&key) {
            s.asks.clear();
            if s.base == Base::Running {
                s.set_base(Base::Done, now);
            }
        }
    }

    for detail in details {
        let Some(s) = apply_info(board, &detail.info, now) else { continue };
        let sid = s.key.id.clone();
        let sid = sid.as_str();
        if running.iter().any(|r| r == sid) {
            s.set_base(Base::Running, now);
        }

        let mut asks = Vec::new();
        for p in list(&detail.permissions) {
            if let Some(id) = p.get("id").and_then(Value::as_str) {
                let reply = Some(permission_reply(p, sid, id));
                asks.push(Ask { id: id.to_owned(), kind: AskKind::Approval, summary: permission_summary(p), since: now, live: false, reply });
            }
        }
        for f in list(&detail.forms) {
            if let Some(id) = f.get("id").and_then(Value::as_str) {
                let summary = form_summary(f);
                let reply = form_reply(f, sid, id);
                asks.push(Ask { id: id.to_owned(), kind: AskKind::Input, summary, since: now, live: false, reply });
            }
        }
        // Keep the original wait start for asks the rail already knew.
        for ask in &mut asks {
            if let Some(old) = s.asks.iter().find(|a| a.id == ask.id) {
                ask.since = old.since;
                ask.live = old.live;
            }
        }
        s.asks = asks;
    }
}

fn list(v: &Value) -> &[Value] {
    v.get("data").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// A row's title before the session's own title or folder is known.
const UNNAMED: &str = "OpenCode session";

/// The session for `sid`, created on first sight. `dir` fills in the folder when known.
fn session<'a>(board: &'a mut Board, sid: &str, dir: Option<&str>, now: Millis) -> Option<&'a mut Session> {
    let key = Key::new(Tool::OpenCode, sid);
    let s = board.entry(key, |k| Session::new(k.clone(), "", "", Base::Idle, now, Jump::None))?;
    if let Some(dir) = dir.filter(|d| !d.is_empty()) {
        s.dir = dir.to_owned();
        if s.title.is_empty() || s.title == UNNAMED {
            s.title = folder_name(dir).to_owned();
        }
    }
    if s.title.is_empty() {
        s.title = UNNAMED.into();
    }
    s.jump = Jump::OpenCode { session: sid.to_owned(), dir: s.dir.clone() };
    s.prompt = Some(PromptTo::OpenCode { session: sid.to_owned() });
    Some(s)
}

/// [`session`] for an event whose only folder is its `location`: it fills a folder the row does
/// not have yet, and never replaces one.
fn session_at<'a>(board: &'a mut Board, sid: &str, at: Option<&str>, now: Millis) -> Option<&'a mut Session> {
    let unknown = board.get(&Key::new(Tool::OpenCode, sid)).is_none_or(|s| s.dir.is_empty());
    session(board, sid, at.filter(|_| unknown), now)
}

fn add_ask(s: &mut Session, ask: Ask) {
    if !s.asks.iter().any(|a| a.id == ask.id) {
        s.asks.push(ask);
        s.denied = None;
    }
}

/// What a form asks: the description of the first field the user sees (the question tool puts the
/// question there), else that field's title, else the form's title. The question tool titles every
/// form "Questions".
fn form_summary(form: &Value) -> String {
    let field = first_seen(form);
    text_of(field, "description").or_else(|| text_of(field, "title")).or_else(|| text_of(Some(form), "title")).unwrap_or("question").to_owned()
}

/// The first field OpenCode (2.4.4) shows. It never asks a `hidden` field and answers it with its
/// default; it shows a field with `when` only if the earlier answers meet every condition. Both rules
/// spare an `external` field, a link to open.
fn first_seen(form: &Value) -> Option<&Value> {
    let mut answers: Vec<(&Value, &Value)> = Vec::new();
    for field in form.get("fields").and_then(Value::as_array)? {
        let met = |w: &Value| {
            let answer = answers.iter().find(|(key, _)| Some(*key) == w.get("key")).map(|(_, answer)| *answer);
            let (Some(answer), Some(value)) = (answer, w.get("value")) else { return false };
            let same = answer.as_array().map_or(answer == value, |all| all.contains(value));
            same == (w.get("op").and_then(Value::as_str) == Some("eq"))
        };
        let external = field.get("type").and_then(Value::as_str) == Some("external");
        if !external && !field.get("when").and_then(Value::as_array).is_none_or(|all| all.iter().all(met)) {
            continue;
        }
        if external || field.get("hidden").and_then(Value::as_bool) != Some(true) {
            return Some(field);
        }
        answers.extend(field.get("key").zip(field.get("default")));
    }
    None
}

/// Where an answer to permission request `p` goes, with the patterns its `save` names: what an
/// "always" answer would allow from then on.
fn permission_reply(p: &Value, session: &str, id: &str) -> Reply {
    let always = p
        .get("save")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .filter(|pattern| !pattern.trim().is_empty())
        .map(str::to_owned)
        .collect();
    Reply::opencode_permission(session, id, always)
}

/// Where an answer to `form` goes: only a form with exactly one visible field, of type string,
/// so one click or one line answers it. Any other form opens the session.
fn form_reply(form: &Value, session: &str, id: &str) -> Option<Reply> {
    let fields = form.get("fields").and_then(Value::as_array)?;
    let mut visible = fields.iter().filter(|f| f.get("hidden").and_then(Value::as_bool) != Some(true));
    let (Some(field), None) = (visible.next(), visible.next()) else { return None };
    (field.get("type").and_then(Value::as_str) == Some("string")).then_some(())?;
    let key = field.get("key").and_then(Value::as_str)?;
    let choices = field
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|o| {
            let value = o.get("value").and_then(Value::as_str)?;
            let label = o.get("label").and_then(Value::as_str).filter(|l| !l.trim().is_empty()).unwrap_or(value);
            Some(Choice { value: value.to_owned(), label: label.to_owned() })
        })
        .collect();
    let custom = field.get("custom").and_then(Value::as_bool).unwrap_or(false);
    let shape = Shape::Question { question: form_summary(form), field: key.to_owned(), choices, custom };
    Some(Reply { route: Route::OpenCode { session: session.to_owned(), request: id.to_owned() }, shape })
}

fn text_of<'a>(v: Option<&'a Value>, k: &str) -> Option<&'a str> {
    v.and_then(|v| v.get(k)).and_then(Value::as_str).filter(|t| !t.trim().is_empty())
}

/// `shell: rm -rf target && git reset --hard`, from a permission request's `action` and every
/// resource. OpenCode (2.4.4) splits a shell line into one resource per command and keeps no
/// separators, so they are chained with `&&` as the line most often reads; the rail shows, and its
/// risk check reads, each command. Other resources (an edit's files) are listed.
fn permission_summary(p: &Value) -> String {
    let action = p.get("action").and_then(Value::as_str).unwrap_or("permission");
    let resources: Vec<&str> = p.get("resources").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).filter(|r| !r.trim().is_empty()).collect();
    let joint = if matches!(action, "shell" | "bash") { " && " } else { ", " };
    match resources.as_slice() {
        [] => p.get("message").and_then(Value::as_str).map(|m| format!("{action}: {m}")).unwrap_or_else(|| action.to_owned()),
        parts => format!("{action}: {}", parts.join(joint)),
    }
}

/// The longest summary, in characters, with its `…`.
pub const BRIEF_CHARS: usize = 110;

/// One line for a finished session's row: the first sentence of `text`, an agent's answer in
/// markdown. Markdown marks go and their text stays; a heading counts only when no text follows
/// it, since "## Result" is a label. The sentence ends at ". ", "! ", "? " or the line's end.
pub fn brief(text: &str) -> Option<String> {
    let lines: Vec<(bool, String)> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("```"))
        .map(plain_line)
        .map(|(heading, line)| (heading, line.split_whitespace().collect::<Vec<_>>().join(" ")))
        .filter(|(_, line)| !line.is_empty())
        .collect();
    let line = &lines.iter().find(|(heading, _)| !heading).or(lines.first())?.1;
    let end = [". ", "! ", "? "].iter().filter_map(|stop| line.find(stop)).min().map_or(line.len(), |i| i + 1);
    let sentence = &line[..end];
    if sentence.chars().count() <= BRIEF_CHARS {
        return Some(sentence.to_owned());
    }
    let head: String = sentence.chars().take(BRIEF_CHARS - 1).collect();
    Some(format!("{}…", head.trim_end()))
}

/// A markdown line as plain text, and whether it was a heading.
fn plain_line(line: &str) -> (bool, String) {
    let mut line = line.trim();
    let hashes = line.len() - line.trim_start_matches('#').len();
    let heading = hashes > 0 && line[hashes..].chars().next().is_none_or(char::is_whitespace);
    if heading {
        line = &line[hashes..];
    }
    line = line.trim_start().trim_start_matches('>').trim_start();
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(marker) {
            line = rest;
        }
    }
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits > 0 && let Some(rest) = line[digits..].strip_prefix(". ").or_else(|| line[digits..].strip_prefix(") ")) {
        line = rest;
    }
    (heading, unlink(line).replace("**", "").replace("__", "").replace('`', ""))
}

/// `[text](url)` as `text`.
fn unlink(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let Some(mid) = rest[open..].find("](").map(|i| open + i) else { break };
        let Some(close) = rest[mid..].find(')').map(|i| mid + i) else { break };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..mid]);
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// The brief of the newest finished answer in `GET /api/session/{id}/message` (newest first).
/// Tool-call turns and reasoning do not count.
pub fn last_brief(messages: &Value) -> Option<String> {
    let answer = list(messages)
        .iter()
        .find(|m| m.get("type").and_then(Value::as_str) == Some("assistant") && m.get("finish").and_then(Value::as_str) == Some("stop"))?;
    answer
        .get("content")
        .and_then(Value::as_array)?
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .find_map(|part| brief(part.get("text").and_then(Value::as_str)?))
}

/// Puts the summary from `messages` on session `sid`, if it is still done.
pub fn apply_summary(board: &mut Board, sid: &str, messages: &Value) {
    if let Some(s) = board.get_mut(&Key::new(Tool::OpenCode, sid))
        && s.base == Base::Done
    {
        s.summary = last_brief(messages);
    }
}

/// Done OpenCode sessions with no summary yet, such as those that finished while the feed was
/// away: the feed fetches one for each.
pub fn done_without_summary(board: &Board) -> Vec<String> {
    board
        .keys(Tool::OpenCode)
        .into_iter()
        .filter(|k| board.get(k).is_some_and(|s| s.base == Base::Done && s.summary.is_none()))
        .map(|k| k.id)
        .collect()
}

/// One HTTP call to the OpenCode service: `POST {path}` with `body` as JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub path: String,
    pub body: Value,
}

/// Why the rail will not send an [`Outgoing`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// An id would change the path: it is empty or has a character other than a letter, a
    /// digit, `_` or `-`.
    BadId,
    /// The answer is for another kind of ask: Allow on a question, a choice on a permission.
    DoesNotFit,
    /// The value is not one of the question's options, and the question takes no typed answer.
    NotAChoice,
    /// Nothing to send.
    Empty,
    /// The answer or message is for another tool's session.
    OtherTool,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refused::BadId => "bad request id",
            Refused::DoesNotFit => "that answer does not fit this request",
            Refused::NotAChoice => "not one of the options",
            Refused::Empty => "nothing to send",
            Refused::OtherTool => "for another tool's session",
        })
    }
}

/// The call that sends `out`, or why it must not go out. Text is sent trimmed.
pub fn request(out: &Outgoing) -> Result<Request, Refused> {
    let plain = |id: &str| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let text = |t: &str| Some(t.trim().to_owned()).filter(|t| !t.is_empty());
    match out {
        Outgoing::Prompt { to: PromptTo::OpenCode { session }, text: t, .. } => {
            plain(session).then_some(()).ok_or(Refused::BadId)?;
            let t = text(t).ok_or(Refused::Empty)?;
            Ok(Request { path: format!("/api/session/{session}/prompt"), body: json!({ "text": t }) })
        }
        Outgoing::Answer { to: Reply { route: Route::OpenCode { session, request }, shape }, answer } => {
            (plain(session) && plain(request)).then_some(()).ok_or(Refused::BadId)?;
            match shape {
                Shape::Permission { always } => {
                    let body = match answer {
                        Answer::Allow => json!({ "decision": "once" }),
                        Answer::AllowAlways if !always.is_empty() => json!({ "decision": "always" }),
                        Answer::Deny { reason } => match reason.as_deref().and_then(text) {
                            Some(message) => json!({ "decision": "reject", "message": message }),
                            None => json!({ "decision": "reject" }),
                        },
                        Answer::AllowAlways | Answer::Choose(_) | Answer::Text(_) => return Err(Refused::DoesNotFit),
                    };
                    Ok(Request { path: format!("/api/session/{session}/permission/{request}/reply"), body })
                }
                Shape::Question { field, choices, custom, .. } => {
                    let value = match answer {
                        Answer::Choose(v) | Answer::Text(v) => text(v).ok_or(Refused::Empty)?,
                        Answer::Allow | Answer::AllowAlways | Answer::Deny { .. } => return Err(Refused::DoesNotFit),
                    };
                    // A field with no options takes any text; one with options only those, unless custom.
                    let open = *custom || choices.is_empty();
                    if !open && !choices.iter().any(|c| c.value == value) {
                        return Err(Refused::NotAChoice);
                    }
                    Ok(Request { path: format!("/api/session/{session}/form/{request}/reply"), body: json!({ "answer": { field.as_str(): value } }) })
                }
            }
        }
        Outgoing::Prompt { .. } | Outgoing::Answer { .. } => Err(Refused::OtherTool),
    }
}
